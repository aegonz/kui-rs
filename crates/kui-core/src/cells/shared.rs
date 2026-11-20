//! `Shared<T>`: a rare, large value (a publication, settings) written off
//! the UI thread and read in place, with no copy and, in steady state, no
//! allocation (design.md §4; ADR-048 §2-§3).
//!
//! The value lives in one of the slots the cell owns. The writer
//! ([`SharedTx`]) fills a free slot, then publishes it by swapping its index
//! into `state`; the slot it retires keeps its value, which the next store
//! that recycles that slot hands back ([`SharedTx::store_with`]), so a
//! `Vec`-backed publication reuses its buffer. This is `ArcSwap` with `Arc`
//! recycling, written for one writer, with the slots as the pool.
//!
//! **Claims.** A reader claims the current slot with one `fetch_add` on
//! `state`, whose high bits count the claims taken on the current slot. The
//! claim and the index it names are read in one atomic step, so no reader
//! can name a slot the writer has already retired without the writer seeing
//! its claim. When the writer swaps a slot out, it moves that count into
//! the slot's own counter, which each release decrements (it may go below
//! zero, wrapping, before the move). The writer recycles only a slot that is
//! not current and whose counter reads zero (`Acquire`, so every released
//! read happened before the write). Readers claim only the current slot, so
//! a retired slot's counter can only fall.
//!
//! **Slots.** Each window's [`super::Rows`] holds one claim per cell, on
//! the publication its last drain captured, and moves it at the next
//! drain: it claims the new slot, then releases the old. So a cell read by
//! `windows` windows needs `windows + 2` slots (the current one, one free
//! to write, one held per window), and with that many a store finds a free
//! slot at once, with two exceptions. During a drain's capture, between
//! its claim and its release, the window holds two slots, so a second store
//! landing in that instant yields until the release. A short [`SharedRef`]
//! beyond those can make a store yield until it is dropped.
//! [`writer_waits`] counts such stores. A store allocates nothing.
//!
//! Each counter is a `u64`: a slot read 2^56 times without a store would
//! wrap its claim count, 2 million years at 1,000 reads a second.

use std::ops::Deref;
use std::sync::atomic::AtomicU64 as StdAtomicU64;

use super::changed::{CellId, Changes, Mark};
use super::sync::{Arc, AtomicU64, ConstPtr, Ordering, UnsafeCell, yield_now};

/// `state`'s low bits: the current slot.
const SLOT_BITS: u32 = 8;
const SLOT_MASK: u64 = (1 << SLOT_BITS) - 1;
/// One claim in `state`'s high bits.
const CLAIM: u64 = 1 << SLOT_BITS;

/// Stores that found no free slot and waited, process-wide.
static WRITER_WAITS: StdAtomicU64 = StdAtomicU64::new(0);

/// How many [`SharedTx`] stores in this process waited for a free slot.
///
/// With each cell's slots sized for the windows that read it, only a store
/// that lands twice within one drain's capture, or beside a [`SharedRef`],
/// waits for a reader to release one (see the module's "Slots").
pub fn writer_waits() -> u64 {
    WRITER_WAITS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Inner<T> {
    /// The current slot, and the claims taken on it since it was published.
    state: AtomicU64,
    slots: Box<[Slot<T>]>,
    pub(crate) mark: Mark,
}

struct Slot<T> {
    /// Claims not yet released, once the slot is retired (wrapping).
    claims: AtomicU64,
    /// `None` until the slot is first written.
    value: UnsafeCell<Option<T>>,
}

// SAFETY: readers on any thread share `&T` (T: Sync) through claims, and a
// value may be dropped by whichever side drops the cell last (T: Send). A
// slot is written only by the one writer, only while it is neither current
// nor claimed (see the module's "Claims").
unsafe impl<T: Send + Sync> Sync for Inner<T> {}

impl<T> Inner<T> {
    /// Claim the current slot; the claim must be [`Self::release`]d.
    pub(crate) fn claim(&self) -> usize {
        (self.state.fetch_add(CLAIM, Ordering::Acquire) & SLOT_MASK) as usize
    }

    pub(crate) fn release(&self, slot: usize) {
        self.slots[slot].claims.fetch_sub(1, Ordering::Release);
    }

    /// Move the claim `held` to the current slot: claim it first, then
    /// release the old one, so the reader always holds a publication.
    #[cfg_attr(
        all(test, loom),
        allow(
            dead_code,
            reason = "loom builds leave out its caller, `Rows`; the loom models call it"
        )
    )]
    pub(crate) fn capture(&self, held: &mut usize) {
        let current = self.claim();
        self.release(std::mem::replace(held, current));
    }

    /// A read of a claimed slot's value.
    pub(crate) fn read(&self, slot: usize) -> ConstPtr<Option<T>> {
        self.slots[slot].value.get()
    }

    /// A claimed slot's value, borrowed for as long as `self` is.
    ///
    /// # Safety
    ///
    /// The slot stays claimed while the reference lives: the writer then
    /// leaves it alone.
    #[cfg(not(all(test, loom)))]
    pub(crate) unsafe fn pinned(&self, slot: usize) -> &T {
        // SAFETY: the caller's claim. Without loom the read is a plain
        // pointer, so the reference may outlive it.
        unsafe { self.read(slot).into_ref() }
            .as_ref()
            .expect("a published slot holds a value")
    }
}

/// The read side of a shared value cell. Clones read the same cell.
pub struct Shared<T> {
    pub(crate) inner: Arc<Inner<T>>,
}

/// The one writer of a [`Shared`].
pub struct SharedTx<T> {
    inner: Arc<Inner<T>>,
    current: usize,
}

/// A claimed read of a [`Shared`]: the publication current when it was
/// taken, unchanged by later stores until it is dropped.
pub struct SharedRef<'a, T> {
    inner: &'a Inner<T>,
    slot: usize,
    /// `Some` until drop, which ends the read before releasing the claim.
    read: Option<ConstPtr<Option<T>>>,
}

impl<T: Send + Sync> Shared<T> {
    /// A cell holding `value`, read by one window, its bit in `changes`,
    /// and its writer: [`Self::with_windows`] for one window, three slots.
    pub fn new(changes: &Changes, value: T) -> (Self, SharedTx<T>) {
        Self::with_windows(changes, 1, value)
    }

    /// A cell holding `value`, read by up to `windows` windows, its bit in
    /// `changes`, and its writer. It owns `windows + 2` slots.
    ///
    /// # Panics
    ///
    /// If `windows` is 0 or above 254.
    pub fn with_windows(changes: &Changes, windows: usize, value: T) -> (Self, SharedTx<T>) {
        assert!(
            (1..=(1 << SLOT_BITS) - 2).contains(&windows),
            "a Shared is read by 1 to 254 windows"
        );
        let mut first = Some(value);
        let inner = Arc::new(Inner {
            state: AtomicU64::new(0),
            slots: (0..windows + 2)
                .map(|_| Slot {
                    claims: AtomicU64::new(0),
                    value: UnsafeCell::new(first.take()),
                })
                .collect(),
            mark: changes.register(),
        });
        let tx = SharedTx {
            inner: Arc::clone(&inner),
            current: 0,
        };
        (Self { inner }, tx)
    }

    /// Claim the current publication. A window's tracked reads go through
    /// its [`super::Rows`] instead.
    pub fn get(&self) -> SharedRef<'_, T> {
        let slot = self.inner.claim();
        SharedRef {
            inner: &self.inner,
            slot,
            read: Some(self.inner.read(slot)),
        }
    }

    /// The cell's bit in its window's [`Changes`].
    pub fn id(&self) -> CellId {
        self.inner.mark.id()
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Deref for SharedRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        let read = self.read.as_ref().expect("live until drop");
        // SAFETY: this guard holds the slot's claim until it drops.
        unsafe { read.deref() }
            .as_ref()
            .expect("a published slot holds a value")
    }
}

impl<T> Drop for SharedRef<'_, T> {
    fn drop(&mut self) {
        // End the read before releasing the claim.
        self.read = None;
        self.inner.release(self.slot);
    }
}

impl<T: Send + Sync> SharedTx<T> {
    /// Publish `value`. The value the recycled slot held before, if any,
    /// is dropped here, on the writer's thread.
    pub fn store(&mut self, value: T) {
        self.store_with(|_| value);
    }

    /// Publish `make(old)`, where `old` is the value the recycled slot held
    /// (a publication no reader holds any more), or `None` for a slot not
    /// yet written. Reusing its buffers makes a store allocate nothing.
    pub fn store_with(&mut self, make: impl FnOnce(Option<T>) -> T) {
        let slot = self.free_slot();
        {
            // The write ends with this block, before the slot is published.
            let write = self.inner.slots[slot].value.get_mut();
            // SAFETY: `slot` is not current and no claim on it is
            // outstanding, and readers claim only the current slot, so
            // nothing reads it until the swap below publishes it.
            let value = unsafe { write.deref() };
            *value = Some(make(value.take()));
        }
        let retired = self.inner.state.swap(slot as u64, Ordering::Release);
        let retired_slot = (retired & SLOT_MASK) as usize;
        self.inner.slots[retired_slot]
            .claims
            .fetch_add(retired >> SLOT_BITS, Ordering::Relaxed);
        self.current = slot;
        self.inner.mark.set();
    }

    /// A slot that is not current and has no claim outstanding.
    fn free_slot(&self) -> usize {
        let mut waited = false;
        loop {
            let free = (0..self.inner.slots.len()).find(|&slot| {
                slot != self.current && self.inner.slots[slot].claims.load(Ordering::Acquire) == 0
            });
            if let Some(slot) = free {
                return slot;
            }
            if !std::mem::replace(&mut waited, true) {
                WRITER_WAITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            yield_now();
        }
    }
}

impl<T> std::fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("id", &self.inner.mark.id())
            .finish()
    }
}

impl<T> std::fmt::Debug for SharedTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedTx")
            .field("id", &self.inner.mark.id())
            .field("current", &self.current)
            .finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    /// A cell for two windows: four slots.
    fn cell(value: Vec<u32>) -> (Changes, Shared<Vec<u32>>, SharedTx<Vec<u32>>) {
        let changes = Changes::new(8, || {});
        let (shared, tx) = Shared::with_windows(&changes, 2, value);
        (changes, shared, tx)
    }

    #[test]
    fn a_cell_for_254_windows_owns_256_slots() {
        let changes = Changes::new(8, || {});
        let (shared, _tx) = Shared::with_windows(&changes, 254, 0_u8);
        assert_eq!(shared.inner.slots.len(), 256);
    }

    #[test]
    #[should_panic(expected = "1 to 254 windows")]
    fn a_cell_for_no_window_is_refused() {
        Shared::with_windows(&Changes::new(8, || {}), 0, 0_u8);
    }

    #[test]
    #[should_panic(expected = "1 to 254 windows")]
    fn a_cell_for_255_windows_is_refused() {
        Shared::with_windows(&Changes::new(8, || {}), 255, 0_u8);
    }

    #[test]
    fn a_read_keeps_its_publication_through_later_stores() {
        let (changes, shared, mut tx) = cell(vec![1]);
        let held = shared.get();
        for k in 2..10 {
            tx.store(vec![k]);
        }
        assert_eq!(*held, [1], "the held publication is untouched");
        assert_eq!(*shared.get(), [9]);
        drop(held);
        assert!(changes.take(|id| assert_eq!(id, shared.id())));
    }

    #[test]
    fn a_store_recycles_a_retired_value_no_reader_holds() {
        let (_changes, shared, mut tx) = cell(vec![0]);
        let held = shared.get();
        let held_buffer = held.as_ptr();
        let mut fresh = 0;
        for k in 1..=20 {
            tx.store_with(|old| {
                let mut v = match old {
                    Some(v) => {
                        assert_ne!(v.as_ptr(), held_buffer, "a held value is never handed back");
                        v
                    }
                    None => {
                        fresh += 1;
                        Vec::with_capacity(4)
                    }
                };
                v.clear();
                v.push(k);
                v
            });
        }
        // Two slots besides the held one were enough: every later store
        // recycled a retired value.
        assert_eq!(fresh, 2);
        assert_eq!(*held, [0]);
        assert_eq!(*shared.get(), [20]);
    }

    #[test]
    fn a_store_waits_while_every_other_slot_is_held() {
        use std::time::{Duration, Instant};

        let (_changes, shared, mut tx) = cell(vec![0]);
        let waits = writer_waits();
        // Hold three publications; the fourth slot is current.
        let mut held: Vec<_> = (1..4)
            .map(|k| {
                let read = shared.get();
                tx.store(vec![k]);
                read
            })
            .collect();
        let writer = std::thread::spawn(move || {
            tx.store(vec![99]);
            tx
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(!writer.is_finished(), "no slot is free");
        drop(held.remove(1));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !writer.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            writer.is_finished(),
            "the store resumes once a slot is released"
        );
        let _tx = writer.join().unwrap();
        assert!(writer_waits() > waits, "the wait was counted");
        assert_eq!(*shared.get(), [99]);
        assert_eq!((&*held[0], &*held[1]), (&vec![0], &vec![2]));
    }

    #[test]
    fn reads_racing_stores_see_whole_publications() {
        let (_changes, shared, mut tx) = cell(vec![0; 64]);
        let writer = std::thread::spawn(move || {
            for k in 1..=20_000 {
                tx.store_with(|old| {
                    let mut v = old.unwrap_or_default();
                    v.clear();
                    v.resize(64, k);
                    v
                });
            }
        });
        let mut last = 0;
        while last < 20_000 {
            let read = shared.get();
            assert!(read.iter().all(|w| *w == read[0]), "torn publication");
            assert!(read[0] >= last);
            last = read[0];
        }
        writer.join().unwrap();
    }
}
