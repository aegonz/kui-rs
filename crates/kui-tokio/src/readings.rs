//! The readings' capture hook (F-497 bar 1), compiled only with feature
//! `readings`, which only the readings test enables (its required-features;
//! kui-core's `dependency_gate` holds every other manifest to it, S2).
//!
//! Bar 1 compares a send whose consumer is parked with its wake held
//! (`kui_types::wake_defer`) against the same send with the waker taken by
//! a minimal capture. The capture is made at the top of the producer's wake
//! (`crate::sync::wake`), after the send's last atomic: with this
//! thread's flag set ([`set_capture`]), the waker goes into a thread-local
//! cell ([`take_captured`]) and the wake returns; otherwise the wake goes on
//! exactly as without the feature. Both arms run the hook, and each arrival
//! is counted by arm ([`arrivals`]), so the reading can tell a send that
//! found its consumer awake (no arrival) from a hold that handed the waker
//! back (an arrival with nothing held).
//!
//! The cell is drop-free as the hold's slots are (`ManuallyDrop`): the
//! thread-local needs no destructor, so neither arm pays a destructor-state
//! check. A waker left in it when the thread exits is leaked, never woken;
//! the readings take it every time.
//!
//! [`Layout`] is where the send's words sit, from `Queue::layout`, read
//! outside any timed span.
//!
//! [`set_capture`]: crate::readings::set_capture
//! [`take_captured`]: crate::readings::take_captured
//! [`arrivals`]: crate::readings::arrivals
//! [`Layout`]: crate::readings::Layout

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::task::Waker;

/// One thread's hook.
struct Hook {
    /// Take the next waker in place of the hold.
    capture: Cell<bool>,
    /// Arrivals at the producer's wake with the flag clear (0) and set (1).
    arrivals: [Cell<u64>; 2],
    /// The waker the last capture took.
    captured: ManuallyDrop<Cell<Option<Waker>>>,
}

thread_local! {
    static HOOK: Hook = const {
        Hook {
            capture: Cell::new(false),
            arrivals: [Cell::new(0), Cell::new(0)],
            captured: ManuallyDrop::new(Cell::new(None)),
        }
    };
}

/// The hook, at the top of the producer's wake: count the arrival by arm,
/// then take `waker` when this thread's flag is set (`None`), or hand it
/// back to be held or woken as always.
#[inline(always)]
#[allow(clippy::inline_always)]
pub(crate) fn capture(waker: Waker) -> Option<Waker> {
    HOOK.with(|hook| {
        let capture = hook.capture.get();
        let arm = &hook.arrivals[usize::from(capture)];
        arm.set(arm.get() + 1);
        if capture {
            hook.captured.set(Some(waker));
            None
        } else {
            Some(waker)
        }
    })
}

/// Set this thread's flag: while it is set, a producer's wake on this
/// thread takes the waker into the cell instead of holding or waking it.
pub fn set_capture(on: bool) {
    HOOK.with(|hook| hook.capture.set(on));
}

/// The waker the last capture on this thread took, if any. The caller
/// wakes it (or drops it).
#[must_use]
pub fn take_captured() -> Option<Waker> {
    HOOK.with(|hook| hook.captured.take())
}

/// Arrivals at a producer's wake on this thread so far: `[flag clear, flag
/// set]`. A clear arrival went on to the hold (or a direct wake), a set one
/// was captured.
#[must_use]
pub fn arrivals() -> [u64; 2] {
    HOOK.with(|hook| [hook.arrivals[0].get(), hook.arrivals[1].get()])
}

/// Where a queue's words sit: the addresses a send touches, for the
/// readings' layout line (each mod 128 is its place on a cache line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The tail word, claimed by every send.
    pub tail: usize,
    /// The consumer's waker word, notified by every send.
    pub state: usize,
    /// The consumer's waker cell, taken by a send that wakes.
    pub waker: usize,
    /// The first slot (its sequence word).
    pub slot0: usize,
    /// The slots' stride in bytes.
    pub slot_size: usize,
}
