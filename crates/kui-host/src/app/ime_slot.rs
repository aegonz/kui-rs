//! The slot the text client answers from.
//!
//! The UI thread stores the latest [`ImeSnapshot`] ([`ImeSlotTx`]), and the
//! main thread copies it out ([`ImeSlot`]). Latest wins; a store never
//! waits and never allocates, and a load copies one whole store.
//!
//! **Protocol.** kui-core's `Shared` publish-and-recycle, in the other
//! direction and with no marks. Three slots each hold a value. The writer
//! fills a free slot, then publishes it by swapping its index into
//! `state`. A reader claims the current slot with one `fetch_add` on
//! `state`, whose high bits count the claims taken on the current slot,
//! so the claim and the index it names are read in one atomic step. It
//! copies the value out and releases the claim on the slot's own counter.
//! When the writer retires a slot, it moves that slot's count from
//! `state` into the slot's counter, which the releases bring to zero (a
//! release may come first, wrapping it below zero, while the slot is still
//! current). The writer fills only a slot that is not current and whose
//! counter reads zero (`Acquire`, so every released read happened before
//! the write).
//!
//! **No wait.** The one reader is the main thread's ([`ImeSlot`] is not
//! `Sync`, nor `Clone`, and a load calls nothing while it holds its claim),
//! so at most one claim is out at a time. A retired slot's counter is its
//! outstanding claims, so of the two slots that are not current, at most
//! one is claimed, and the other is free. The writer must also see that
//! free slot's last release: a claim is `AcqRel` and a swap is `AcqRel`, so
//! the swap that retired the slot a claim named saw every release before
//! that claim. With `Shared`'s orderings (`Acquire` claims, `Release`
//! swaps) the writer may read a released slot's counter stale and yield
//! until it sees the release; loom found that. [`writer_waits`] counts the
//! stores that found no free slot, which this rule keeps at zero.
//!
//! The claim count in `state` is a 56-bit count of loads between two
//! stores: 2 million years at 1,000 loads a second.
//!
//! loom models the protocol (`tests/loom_ime_slot.rs`), with this source
//! included by path; under `cfg(all(test, loom))` it takes loom's atomics,
//! `Arc` and `UnsafeCell`.

use std::marker::PhantomData;
use std::sync::atomic::AtomicU64 as StdAtomicU64;

use kui_types::ImeSnapshot;

#[cfg(all(test, loom))]
use loom::{
    cell::UnsafeCell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::yield_now,
};
#[cfg(not(all(test, loom)))]
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::yield_now,
};

#[cfg(not(all(test, loom)))]
use self::plain::UnsafeCell;

/// The slots.
const SLOTS: usize = 3;
/// `state`'s low bits: the current slot.
const SLOT_BITS: u32 = 8;
const SLOT_MASK: u64 = (1 << SLOT_BITS) - 1;
/// One claim in `state`'s high bits.
const CLAIM: u64 = 1 << SLOT_BITS;

/// Stores that found no free slot and waited, process-wide.
static WRITER_WAITS: StdAtomicU64 = StdAtomicU64::new(0);

/// How many [`ImeSlotTx`] stores in this process waited for a free slot:
/// zero while each slot's one reader keeps the module's rule.
pub fn writer_waits() -> u64 {
    WRITER_WAITS.load(std::sync::atomic::Ordering::Relaxed)
}

struct Inner<T> {
    /// The current slot, and the claims taken on it since it was published.
    state: AtomicU64,
    slots: [Slot<T>; SLOTS],
}

struct Slot<T> {
    /// Claims not yet released, once the slot is retired (wrapping).
    claims: AtomicU64,
    value: UnsafeCell<T>,
}

// SAFETY: the reader copies `T` out of a slot it has claimed, and the one
// writer writes only a slot that is neither current nor claimed (see the
// module's "Protocol"), so no read overlaps a write. `T: Send` moves the
// values between the threads.
unsafe impl<T: Copy + Send> Sync for Inner<T> {}

/// The main thread's side: copies out the latest store. It is neither
/// `Sync` nor `Clone`, so it has one reader, which the module's "No wait"
/// needs:
///
/// ```compile_fail
/// fn shared<T: Sync>() {}
/// shared::<kui_host::app::ime_slot::ImeSlot>();
/// ```
///
/// ```compile_fail
/// fn cloned<T: Clone>() {}
/// cloned::<kui_host::app::ime_slot::ImeSlot>();
/// ```
///
/// It moves to the reader's thread:
///
/// ```
/// fn moved<T: Send>() {}
/// moved::<kui_host::app::ime_slot::ImeSlot>();
/// ```
pub struct ImeSlot<T = ImeSnapshot> {
    inner: Arc<Inner<T>>,
    /// One reader, on one thread: not `Sync` (the module's "No wait").
    one_reader: PhantomData<std::cell::Cell<()>>,
}

/// The UI thread's side: stores the latest value.
pub struct ImeSlotTx<T = ImeSnapshot> {
    inner: Arc<Inner<T>>,
    current: usize,
}

/// A slot holding `first`: its reader and its writer.
pub fn ime_slot<T: Copy + Send>(first: T) -> (ImeSlot<T>, ImeSlotTx<T>) {
    let inner = Arc::new(Inner {
        state: AtomicU64::new(0),
        slots: [(); SLOTS].map(|()| Slot {
            claims: AtomicU64::new(0),
            value: UnsafeCell::new(first),
        }),
    });
    let tx = ImeSlotTx {
        inner: Arc::clone(&inner),
        current: 0,
    };
    let rx = ImeSlot {
        inner,
        one_reader: PhantomData,
    };
    (rx, tx)
}

impl<T: Copy + Send> ImeSlot<T> {
    /// The latest store (the first value before any), copied out under
    /// one claim.
    pub fn load(&self) -> T {
        let slot = self.claim();
        let value = self.inner.slots[slot].value.with(|value| {
            // SAFETY: the claim keeps the writer off this slot until the
            // release below, which comes after the copy.
            unsafe { *value }
        });
        self.release(slot);
        value
    }

    /// Claim the current slot; the claim must be released.
    fn claim(&self) -> usize {
        (self.inner.state.fetch_add(CLAIM, Ordering::AcqRel) & SLOT_MASK) as usize
    }

    fn release(&self, slot: usize) {
        self.inner.slots[slot]
            .claims
            .fetch_sub(1, Ordering::Release);
    }
}

impl<T: Copy + Send> ImeSlotTx<T> {
    /// Publish `value`: the reader's next load copies it, or a later one.
    pub fn store(&mut self, value: T) {
        let mut waited = false;
        let slot = loop {
            if let Some(slot) = self.free() {
                break slot;
            }
            if !std::mem::replace(&mut waited, true) {
                WRITER_WAITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            yield_now();
        };
        self.inner.slots[slot].value.with_mut(|slot| {
            // SAFETY: `slot` is not current and no claim on it is out, and
            // readers claim only the current slot, so nothing reads it
            // until the swap below publishes it.
            unsafe { *slot = value };
        });
        let retired = self.inner.state.swap(slot as u64, Ordering::AcqRel);
        // No claim on the retired slot: no reader releases one, and its
        // counter is already zero.
        let claims = retired >> SLOT_BITS;
        if claims != 0 {
            self.inner.slots[(retired & SLOT_MASK) as usize]
                .claims
                .fetch_add(claims, Ordering::Relaxed);
        }
        self.current = slot;
    }

    /// A slot that is not current and has no claim out (`pub(crate)` for
    /// the loom model, which checks that every store finds one).
    pub(crate) fn free(&self) -> Option<usize> {
        (0..SLOTS).find(|&slot| {
            slot != self.current && self.inner.slots[slot].claims.load(Ordering::Acquire) == 0
        })
    }
}

impl<T> std::fmt::Debug for ImeSlot<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImeSlot").finish_non_exhaustive()
    }
}

impl<T> std::fmt::Debug for ImeSlotTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImeSlotTx")
            .field("current", &self.current)
            .finish()
    }
}

/// std's `UnsafeCell` with loom's shape.
#[cfg(not(all(test, loom)))]
mod plain {
    pub(super) struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

    impl<T> UnsafeCell<T> {
        pub(super) const fn new(value: T) -> Self {
            Self(std::cell::UnsafeCell::new(value))
        }

        pub(super) fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            f(self.0.get())
        }

        pub(super) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            f(self.0.get())
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::ime_slot;

    /// A load copies the latest store, the first value before any.
    #[test]
    fn a_load_copies_the_latest_store() {
        let (rx, mut tx) = ime_slot([0_u64; 4]);
        assert_eq!(rx.load(), [0; 4]);
        for k in 1..=7 {
            tx.store([k; 4]);
            assert_eq!(rx.load(), [k; 4]);
        }
        tx.store([8; 4]);
        tx.store([9; 4]);
        assert_eq!(rx.load(), [9; 4], "latest wins");
    }

    /// With the reader's one claim held on a retired slot, every store
    /// finds a free slot and leaves the claimed one alone.
    #[test]
    fn a_held_claim_never_makes_a_store_wait() {
        let (rx, mut tx) = ime_slot([0_u64; 4]);
        tx.store([1; 4]);
        let held = rx.claim();
        for k in 2..=10 {
            assert!(tx.free().is_some(), "store {k} would wait");
            tx.store([k; 4]);
            let kept = rx.inner.slots[held].value.with(|value| {
                // SAFETY: the test's claim keeps the writer off the slot.
                unsafe { *value }
            });
            assert_eq!(kept, [1; 4], "store {k} wrote the claimed slot");
        }
        rx.release(held);
        assert_eq!(rx.load(), [10; 4]);
    }

    /// A claim released before the writer retires its slot (the counter
    /// wraps below zero, then the move brings it back) leaves the slot
    /// free again.
    #[test]
    fn a_release_before_the_retire_frees_the_slot() {
        let (rx, mut tx) = ime_slot([0_u64; 4]);
        let slot = rx.claim();
        rx.release(slot);
        tx.store([1; 4]);
        assert_eq!(
            rx.inner.slots[slot]
                .claims
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the retire's move undid the early release's wrap"
        );
        tx.store([2; 4]);
        assert_eq!(tx.current, slot, "the slot is used again");
        assert_eq!(rx.load(), [2; 4]);
    }
}
