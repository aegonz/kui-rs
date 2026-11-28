//! The consumer's waker word: one task's waker, the producers that wake
//! it, and the queue's `CLOSED` bit (k-design R2.3, R13.3).
//!
//! One `AtomicUsize` holds three bits:
//! - `REGISTERED`: the cell holds the consumer's waker, armed;
//! - `NOTIFIED`: a producer has notified since the consumer last armed;
//! - `CLOSED`: the consumer's end closed.
//!
//! **A producer**, after its publish, makes one unconditional `fetch_or(NOTIFIED)`
//! ([`WakeCell::notify`]). The old value decides the rest: `CLOSED` goes to the
//! queue's close path; `NOTIFIED`, or no `REGISTERED`, means there is nobody to
//! wake (the common path: one read-modify-write a send); `REGISTERED` without
//! `NOTIFIED` makes this producer the one that wakes. It alone may touch the
//! cell: it moves the waker out, clears `REGISTERED` (a second read-modify-write,
//! after which the cell is the consumer's again), then wakes. So a consumer
//! hears at most one wake per arm, however many sends a frame makes.
//!
//! **The consumer** writes the cell only while `REGISTERED` is clear. It arms
//! with `swap(REGISTERED)`, which also clears a stale `NOTIFIED`, then checks
//! its slots again ([`WakeCell::arm`]). The swap may overwrite the word whole
//! because only the consumer ever sets `CLOSED`, and it never arms after it
//! has closed.
//!
//! **No lost wake.** The producer's `fetch_or` comes after its publish, and the
//! consumer's arm comes before its re-check. Both are unconditional
//! read-modify-writes of this one word, so one of the two comes first in the
//! word's modification order, and the later one reads the earlier (or a value
//! after it: every write to this word is a read-modify-write, so release
//! sequences are never broken). If the producer's comes first, the arm
//! synchronizes with it and the re-check sees the publish; if the arm comes
//! first, the producer finds `REGISTERED` and wakes. Neither may be a load or a
//! `compare_exchange`: a failed compare is only a load, and a load on both
//! sides is store buffering (`kui-core/src/cells/marks.rs`). The source gate
//! (`tests/source_gate.rs`) holds this file to no `compare_exchange`, no
//! plain store, and no load but the `notify_by_load` mutant's.
//!
//! Under `cfg(loom_mutant = "...")` this file carries one deliberate bug, which
//! the loom models (`tests/loom_outbox.rs`) must catch; no other build sets it.

use std::task::Waker;

use crate::sync::{AtomicUsize, Branch, Ordering, UnsafeCell, reach, wake};

const REGISTERED: usize = 1;
const NOTIFIED: usize = 1 << 1;
const CLOSED: usize = 1 << 2;

/// What a producer's notice found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The consumer's end is open: it will see the publish, or was woken.
    Open,
    /// The consumer's end closed before this notice.
    Closed,
}

/// One consumer's waker, the producers' notices and the close.
pub(crate) struct WakeCell {
    state: AtomicUsize,
    /// The consumer's waker: the consumer's while `REGISTERED` is clear, the
    /// waking producer's from its `fetch_or` until it clears `REGISTERED`.
    waker: UnsafeCell<Option<Waker>>,
}

// SAFETY: the cell is reached by the consumer only while `REGISTERED` is
// clear (or, at its close, once `CLOSED` has locked every producer out), and
// by a producer only between a `fetch_or` that found `REGISTERED` without
// `NOTIFIED` (at most one producer an arm) and its `fetch_and`, which hands
// the cell back with a release the consumer's next read-modify-write
// acquires. A `Waker` is `Send + Sync`.
unsafe impl Send for WakeCell {}
// SAFETY: as above.
unsafe impl Sync for WakeCell {}

impl WakeCell {
    pub(crate) fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            waker: UnsafeCell::new(None),
        }
    }

    /// The addresses of the word and of the cell, for the readings' layout
    /// line (feature `readings` only). Neither is read.
    #[cfg(all(feature = "readings", not(loom)))]
    pub(crate) fn addresses(&self) -> (usize, usize) {
        (
            std::ptr::from_ref(&self.state).addr(),
            self.waker.with(<*const Option<Waker>>::addr),
        )
    }

    /// A producer's notice, after its publish. One unconditional
    /// read-modify-write when nobody waits; two and a wake when the consumer
    /// is parked. The wake is made at once when `direct`, else through the
    /// thread's deferral ([`crate::sync::wake`]).
    ///
    /// Inlined at every call: it is on every send's path, and the release
    /// build inlines it into the queue's send anyway. Pinning that keeps a
    /// build with the readings' hook (feature `readings`, which grows the
    /// wake) the same shape as one without it, so bar 1 measures the code
    /// that ships (F-497, S3).
    #[inline(always)]
    #[allow(clippy::inline_always)]
    pub(crate) fn notify(&self, direct: bool) -> Notice {
        // A mutant decides there is nobody to wake from a plain load, which
        // can read a value from before the consumer's arm.
        if cfg!(loom_mutant = "notify_by_load") {
            let seen = self.state.load(Ordering::Acquire);
            if seen & CLOSED != 0 {
                return Notice::Closed;
            }
            if seen & (REGISTERED | NOTIFIED) != REGISTERED {
                return Notice::Open;
            }
        }
        // Release: the consumer's arm, reading this, sees the publish before
        // it. Acquire: a producer that finds `REGISTERED` sees the waker the
        // consumer stored, and one that finds `CLOSED` sees the close.
        let old = self.state.fetch_or(NOTIFIED, Ordering::AcqRel);
        // `CLOSED` is tested first: once the close is in the word, the cell
        // may be the closer's (it takes an armed waker), so a producer that
        // sees it never reaches the cell.
        if old & CLOSED != 0 {
            return Notice::Closed;
        }
        if old & (REGISTERED | NOTIFIED) == REGISTERED {
            // SAFETY: this producer's `fetch_or` set `NOTIFIED` over an armed
            // word, so it alone holds the cell until it clears `REGISTERED`.
            let waker = self.waker.with_mut(|cell| unsafe { (*cell).take() });
            self.release();
            reach(Branch::NotifyWoke);
            if let Some(waker) = waker {
                wake(waker, direct);
            }
        }
        Notice::Open
    }

    /// Hand the cell back to the consumer: `REGISTERED` cleared, the other
    /// bits kept. A mutant swaps the word to zero, which erases `CLOSED`.
    fn release(&self) {
        if cfg!(loom_mutant = "wake_erases_closed") {
            self.state.swap(0, Ordering::Release);
        } else {
            self.state.fetch_and(!REGISTERED, Ordering::Release);
        }
    }

    /// The consumer, about to park on empty slots: register `waker`, then
    /// the caller checks its slots again and returns `Pending` if they are
    /// still empty. `mine` is the consumer's own copy of the waker it last
    /// stored, so it can tell a changed waker without reading the cell.
    ///
    /// When a producer is moving the stored waker out, the cell is not the
    /// consumer's: that producer's wake reaches the stored waker, and a
    /// changed waker is woken here at once, so the task polls again.
    pub(crate) fn arm(&self, waker: &Waker, mine: &mut Option<Waker>) {
        // The latest value: a stale `NOTIFIED` here could mistake a finished
        // wake for one still coming.
        let seen = self.state.fetch_or(0, Ordering::Acquire);
        debug_assert_eq!(seen & CLOSED, 0, "a closed consumer never parks");
        let same = mine.as_ref().is_some_and(|stored| stored.will_wake(waker));
        if seen & REGISTERED != 0 {
            if seen & NOTIFIED != 0 {
                // A producer is moving the stored waker out, and wakes it
                // next. A changed waker is woken here: the caller's re-check
                // may miss that producer's item (a slot below it claimed and
                // not yet published), and no later send wakes a waker the
                // cell never held. A mutant skips the wake.
                reach(Branch::ArmBusy);
                if !same && !cfg!(loom_mutant = "arm_busy_skips_wake") {
                    waker.wake_by_ref();
                }
                return;
            }
            if same {
                // Still armed with this waker: any producer from here wakes it.
                return;
            }
            // Armed with another waker: take the cell back as a producer
            // would, with the same unconditional read-modify-write. A mutant
            // takes it on what the read above saw, so a producer that
            // notified since is in the cell too.
            let old = if cfg!(loom_mutant = "steal_by_load") {
                seen
            } else {
                self.state.fetch_or(NOTIFIED, Ordering::AcqRel)
            };
            if old & REGISTERED != 0 {
                if old & NOTIFIED != 0 {
                    // A producer came first and is moving the waker out: as
                    // above, the changed waker is woken here. A mutant skips
                    // the wake.
                    reach(Branch::ArmStealBusy);
                    if !cfg!(loom_mutant = "steal_busy_skips_wake") {
                        waker.wake_by_ref();
                    }
                    return;
                }
                // SAFETY: as a waking producer: this `fetch_or` set `NOTIFIED`
                // over an armed word.
                let stale = self.waker.with_mut(|cell| unsafe { (*cell).take() });
                // The cell is handed back before the stale waker's drop runs
                // its code.
                self.state.fetch_and(!REGISTERED, Ordering::Release);
                drop(stale);
                reach(Branch::ArmStole);
            }
        }
        // `REGISTERED` is clear: no producer reaches the cell.
        // SAFETY: the consumer's, until the swap below sets `REGISTERED`.
        self.waker
            .with_mut(|cell| unsafe { *cell = Some(waker.clone()) });
        if !same {
            *mine = Some(waker.clone());
        }
        // Release: a producer that reads `REGISTERED` sees the waker. Acquire:
        // the re-check after it sees every publish whose notice came first.
        let old = self.state.swap(REGISTERED, Ordering::AcqRel);
        debug_assert_eq!(
            old & (REGISTERED | CLOSED),
            0,
            "armed twice, or after a close"
        );
    }

    /// The consumer's end closes: every later notice reports
    /// [`Notice::Closed`]. A waker still armed drops here, on the closer's
    /// thread, not with the producers' last handle.
    pub(crate) fn close(&self) {
        let old = self.state.fetch_or(CLOSED, Ordering::AcqRel);
        if old & (REGISTERED | NOTIFIED) == REGISTERED {
            // SAFETY: armed, and no producer has notified since the arm, so
            // none is in the cell; every later notice finds `CLOSED` and
            // returns before the cell, and a closed consumer never arms.
            drop(self.waker.with_mut(|cell| unsafe { (*cell).take() }));
        }
    }
}

impl std::fmt::Debug for WakeCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeCell").finish_non_exhaustive()
    }
}
