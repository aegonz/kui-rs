//! The atomics, `Arc` and `UnsafeCell` the outbox, the link's probe and
//! the latest table are built on: std's in every build, loom's when the loom
//! models compile their modules (`cfg(all(test, loom))`), as kui-core's
//! `cells/sync.rs` does.
//!
//! The models (`tests/loom_outbox.rs`, `tests/loom_probe.rs`) include
//! `src/sync.rs` and `src/outbox/*.rs`, or `src/link/probe.rs` and
//! `src/link/state.rs`, by path, so loom explores the shipped source. The
//! library's own build, the one the models' crate links against, gets
//! std's types even with `--cfg loom`.
//!
//! [`reach`] counts a race branch the models must see taken (the
//! reachability check beside the mutants): a no-op outside the models.
//!
//! [`wake`] is a producer's wake of a parked consumer: through the UI
//! thread's deferral (`kui_types::wake_defer`, F-497) unless the handle asked
//! for a direct wake, and a plain `wake()` in the models, which model the
//! outbox's protocol, not the host loop's scope.

#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

// Each model crate uses its own part of these: the outbox's, the probe's,
// the calls', or the latest table's.
#[cfg(all(test, loom))]
#[allow(unused_imports)]
pub(crate) use loom::{
    cell::UnsafeCell,
    hint::spin_loop,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
};

#[cfg(not(all(test, loom)))]
pub(crate) use self::plain::UnsafeCell;

/// A race branch the loom models count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Branch {
    /// A pause drain found a claimed slot below the watermark not yet
    /// published, and waited for it.
    DrainWaited,
    /// A sender that saw the close took its published item back.
    RetractWon,
    /// A sender that saw the close found its item already taken by the
    /// consumer's close.
    RetractLost,
    /// A drain after the close skipped a claimed slot not yet published.
    CloseSkippedUnpublished,
    /// A producer found the consumer parked and woke it.
    NotifyWoke,
    /// The consumer, about to arm, found a producer moving its stored waker
    /// out.
    ArmBusy,
    /// The consumer, taking the cell back for a new waker, found a producer
    /// had notified since its read, and woke the new waker itself.
    ArmStealBusy,
    /// A `Newest` set found the reader closed.
    SetRefusedClosed,
    /// A `Newest` reader's close found an unread value.
    CloseFoundUnread,
    /// A receive found every sender gone with the queue empty.
    SendersGone,
    /// The consumer, polled with a new waker while armed with another, took
    /// the cell back with a notice of its own.
    ArmStole,
    /// A keyed call's cancel, taken in a server round, found that call's
    /// own answer (a handler ran) held in its slot, not yet pushed, and
    /// kept it, to be pushed stale. (The server's drop keeps such an
    /// answer the same way, uncounted: no model reaches it there, and a
    /// unit test covers it.)
    CancelMetHeld,
}

/// Wake a parked consumer: at once when `direct`, else through this
/// thread's deferral, which holds it while the host's loop has a scope open
/// and wakes it at once otherwise.
///
/// With feature `readings` (the readings test only), the readings' hook
/// runs first: it counts the arrival and, when the thread's capture flag is
/// set, takes the waker and returns (`crate::readings`, F-497 bar 1).
///
/// Inlined at every call, as the waker cell's `notify` is: the release build
/// inlines both into the send anyway, and pinning it keeps the readings
/// build, whose hook grows this body, the same shape (S3).
#[cfg(not(all(test, loom)))]
#[inline(always)]
#[allow(clippy::inline_always)]
pub(crate) fn wake(waker: std::task::Waker, direct: bool) {
    #[cfg(all(feature = "readings", not(loom)))]
    let Some(waker) = crate::readings::capture(waker) else {
        return;
    };
    if direct {
        waker.wake();
    } else {
        kui_types::wake_defer::wake(waker);
    }
}

/// The models' wake: the outbox's protocol, with no host loop.
#[cfg(all(test, loom))]
pub(crate) fn wake(waker: std::task::Waker, _direct: bool) {
    waker.wake();
}

/// Count `branch` for the loom models (nothing outside them).
#[cfg(not(all(test, loom)))]
#[inline(always)]
#[allow(clippy::inline_always)]
pub(crate) const fn reach(_branch: Branch) {}

/// Count `branch` for the loom models, in a std atomic loom does not see.
#[cfg(all(test, loom))]
pub(crate) fn reach(branch: Branch) {
    crate::reached::count(branch);
}

#[cfg(not(all(test, loom)))]
mod plain {
    /// std's `UnsafeCell` with loom's closure shape: [`Self::with`] and
    /// [`Self::with_mut`] stand for one access each.
    #[derive(Debug)]
    pub(crate) struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

    impl<T> UnsafeCell<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self(std::cell::UnsafeCell::new(value))
        }

        /// A read through a pointer that stands for one access.
        pub(crate) fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            f(self.0.get())
        }

        /// A write through a pointer that stands for one access.
        pub(crate) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            f(self.0.get())
        }
    }
}
