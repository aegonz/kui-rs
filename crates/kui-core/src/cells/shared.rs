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
//! The claim and the swap are both `AcqRel`. A reader releases its old
//! claim before it takes a new one, so the swap that retires the slot the
//! new claim named reads that claim, and with it every release before it:
//! the scan that follows sees the freed slot's counter at zero. Only a
//! window's latest release, the one before its claim on the current slot,
//! can still read stale: at most one slot per window, which the
//! `windows + 2` slots allow for. With an `Acquire` claim and a `Release`
//! swap, the scan may read a counter from before a release that already
//! happened and wait for no reason (the loom models assert that no store
//! waits).
//!
//! **Slots.** Each window's `Rows` holds one claim per cell, on
//! the publication its last drain captured, and moves it at the next
//! drain: it releases the old slot, then claims the new one. The table
//! moves it under `&mut`, so nothing reads the old slot meanwhile, and the
//! window never holds two. So a cell read by `windows` windows needs
//! `windows + 2` slots (the current one, one free to write, one held per
//! window), and with that many a store never waits for a reader. A short
//! [`SharedRef`] beyond those can make a store yield until it is dropped;
//! [`writer_waits`] counts such stores. A store allocates nothing.
//!
//! Each counter is a `u64`: a slot read 2^56 times without a store would
//! wrap its claim count, 2 million years at 1,000 reads a second.
//!
//! **Equality** (design.md §2, the update rule; S5 note §1). A store is
//! compared with the current publication on the writer's thread, before it
//! publishes, marks or wakes anything: an equal store costs the UI thread
//! nothing. The writer may read the current slot beside the readers, since
//! it writes only slots that are not current. The compare is against the
//! last publication, not the window's last capture, so stores A, B, A
//! between two drains re-run the readers once on an equal value: spurious,
//! never stale. `publish` skips the compare.

use std::ops::Deref;
use std::sync::atomic::AtomicU64 as StdAtomicU64;

use super::changed::{CellId, Changes, InWindow};
use super::marks::{CellMarks, Sub, SubscribeError, new_marks};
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
/// beside a held claim waits for a reader to release one (see the module's
/// "Slots").
pub fn writer_waits() -> u64 {
    WRITER_WAITS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Inner<T> {
    /// The current slot, and the claims taken on it since it was published.
    state: AtomicU64,
    slots: Box<[Slot<T>]>,
    pub(crate) marks: CellMarks,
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
        (self.state.fetch_add(CLAIM, Ordering::AcqRel) & SLOT_MASK) as usize
    }

    pub(crate) fn release(&self, slot: usize) {
        self.slots[slot].claims.fetch_sub(1, Ordering::Release);
    }

    /// Move the claim `held` to the current slot: release the old one, then
    /// claim the new. The caller reads neither slot in between (a row table
    /// moves its claim under `&mut self`), so it never holds two, which
    /// keeps `windows + 2` slots enough.
    #[cfg_attr(
        all(test, loom),
        allow(
            dead_code,
            reason = "loom builds leave out its caller, `Rows`; the loom models call it"
        )
    )]
    pub(crate) fn capture(&self, held: &mut usize) {
        self.release(*held);
        *held = self.claim();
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

/// The read side of a shared value cell, in one window.
///
/// A window reads it in its phases (`Rd::shared`) or, outside them, with
/// [`Self::get`]: the publication its last drain captured, read in place.
/// Clones read the same cell in the same window. Cloning or dropping the
/// handle of a cell made for several windows takes the cell's lock,
/// briefly; a one-window handle's takes none.
pub struct Shared<T> {
    pub(crate) inner: Arc<Inner<T>>,
    /// The window's subscription, for a cell made for several windows.
    sub: Option<Sub>,
    at: InWindow,
}

/// The one writer of a [`Shared`].
///
/// [`Self::store`] and [`Self::store_with`] compare the new value with the
/// current publication and skip an equal one; [`Self::publish`] and
/// [`Self::publish_with`] do not compare.
pub struct SharedTx<T> {
    inner: Arc<Inner<T>>,
    current: usize,
    #[cfg(feature = "mutants")]
    mutant: Option<StoreMutant>,
}

/// A planted store bug (`mutants`), for the incremental oracle's tests.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StoreMutant {
    /// Every store publishes and marks: an equal store re-runs its
    /// readers.
    EqualityIgnored,
    /// The compare is inverted: an equal store publishes and an unequal
    /// one is skipped, so its readers miss it.
    EqualityInverted,
}

/// A claimed read of a [`Shared`]: the publication current when it was
/// taken, unchanged by later stores until it is dropped. The cells' own
/// tests and models take one; a window reads its row's claim.
pub(crate) struct SharedRef<'a, T> {
    inner: &'a Inner<T>,
    slot: usize,
    /// `Some` until drop, which ends the read before releasing the claim.
    read: Option<ConstPtr<Option<T>>>,
}

impl<T: Send + Sync> Shared<T> {
    /// A cell holding `value`, read by one window, its bit in `changes`,
    /// and its writer: [`Self::with_windows`] for one window, three slots.
    ///
    /// # Panics
    ///
    /// If `changes` is full (the message names the setting that sizes it).
    pub fn new(changes: &Changes, value: T) -> (Self, SharedTx<T>) {
        Self::with_windows(changes, 1, value)
    }

    /// A cell holding `value`, read by up to `windows` windows, here by
    /// `changes`' window, and its writer. It owns `windows + 2` slots.
    /// Other windows subscribe later ([`Self::subscribe`]). With two or
    /// more, a store also does two uncontended read-modify-writes on the
    /// cell's slot word, on the writer's thread.
    ///
    /// # Panics
    ///
    /// If `windows` is not 1 to [`super::MAX_WINDOWS`], or `changes` is
    /// full (the message names the setting that sizes it).
    pub fn with_windows(changes: &Changes, windows: usize, value: T) -> (Self, SharedTx<T>) {
        const { assert!(super::marks::MAX_WINDOWS + 2 <= 1 << SLOT_BITS) };
        let (marks, sub) = new_marks(changes, windows);
        let mut first = Some(value);
        let inner = Arc::new(Inner {
            state: AtomicU64::new(0),
            slots: (0..windows + 2)
                .map(|_| Slot {
                    claims: AtomicU64::new(0),
                    value: UnsafeCell::new(first.take()),
                })
                .collect(),
            marks,
        });
        let tx = SharedTx {
            inner: Arc::clone(&inner),
            current: 0,
            #[cfg(feature = "mutants")]
            mutant: None,
        };
        let at = InWindow::new(inner.marks.window(sub.as_ref()), Arc::as_ptr(&inner).addr());
        (Self { inner, sub, at }, tx)
    }

    /// This cell in `changes`' window: its own handle, with its own id
    /// there. The window is marked, so its next drain captures the
    /// publication. A window that already subscribed gets another handle
    /// on the same subscription.
    ///
    /// # Errors
    ///
    /// When the cell was made for one window, every slot is taken, or the
    /// window's change set is full.
    pub fn subscribe(&self, changes: &Changes) -> Result<Self, SubscribeError> {
        let sub = self.inner.marks.subscribe(changes)?;
        Ok(Self {
            inner: Arc::clone(&self.inner),
            at: InWindow::new((sub.changes(), sub.id()), self.at.cell),
            sub: Some(sub),
        })
    }

    /// Claim the current publication now: for the cells' own tests and
    /// models. A window reads the publication its drain captured.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn claim_now(&self) -> SharedRef<'_, T> {
        let slot = self.inner.claim();
        SharedRef {
            inner: &self.inner,
            slot,
            read: Some(self.inner.read(slot)),
        }
    }

    /// The publication this window's last drain captured (on the cell's
    /// first read in the window, the current one), read in place: an
    /// untracked read, outside the phases.
    ///
    /// # Panics
    ///
    /// If this handle is another window's.
    #[cfg(not(all(test, loom)))]
    #[must_use]
    pub fn get<'a>(&'a self, lease: &'a crate::phase::Lease<'_>) -> &'a T
    where
        T: 'static,
    {
        lease.rows().shared(self)
    }
}

impl<T> Shared<T> {
    /// The cell's bit in this handle's window's [`Changes`].
    #[must_use]
    pub fn id(&self) -> CellId {
        self.at.id
    }

    /// This handle's window and the cell's id there.
    pub(crate) const fn at(&self) -> InWindow {
        self.at
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            sub: self.sub.clone(),
            at: self.at,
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

impl<T: Send + Sync + PartialEq> SharedTx<T> {
    /// Publish `value` unless it equals the current publication: an equal
    /// store (returns false) publishes, marks and wakes nothing, and drops
    /// `value` here. The compare comes first, so an equal store neither
    /// looks for a free slot nor waits for one. A published store drops the
    /// value its recycled slot held before, if any, here, on the writer's
    /// thread.
    ///
    /// The compare is `T::eq`, on the writer's thread, on every store, and
    /// costs what `T::eq` costs: a slice stops at its first differing word,
    /// but a fixed array of words compares them all (a `[u64; 8]` store
    /// costs about 31 more instructions on an M4, slot lookup included),
    /// and an equal large value is compared whole. [`Self::publish`] skips
    /// it, and [`ByPtr`](super::ByPtr) makes it one pointer compare.
    pub fn store(&mut self, value: T) -> bool {
        if self.equals_current(&value) {
            return false;
        }
        self.publish_with(|_| value);
        true
    }

    /// Publish `make(old)` unless it equals the current publication, where
    /// `old` is the value a free slot held (a publication no reader holds
    /// any more), or `None` for a slot not yet written. Reusing its buffers
    /// makes a store allocate nothing. An equal value (returns false)
    /// publishes, marks and wakes nothing; it stays in the free slot, and a
    /// later store that takes that slot gets it as its `old`.
    ///
    /// The free slot is found before `make` runs, so this store may wait
    /// for one as [`Self::publish_with`] does.
    pub fn store_with(&mut self, make: impl FnOnce(Option<T>) -> T) -> bool {
        let slot = self.free_slot();
        self.fill(slot, make);
        let equal = {
            let read = self.inner.read(slot);
            // SAFETY: `fill` has returned, and `slot` is free: not current
            // and with no claim outstanding, so no reader holds it.
            let filled = unsafe { read.deref() }.as_ref().expect("filled above");
            self.equals_current(filled)
        };
        if equal {
            return false;
        }
        self.swap_in(slot);
        true
    }

    /// Whether `value` equals the current publication, by `T::eq` (or as
    /// a planted bug answers, under `mutants`).
    fn equals_current(&self, value: &T) -> bool {
        let read = self.inner.read(self.current);
        // SAFETY: the current slot is written by no one: this writer
        // writes only slots that are not current, and readers only read.
        let current = unsafe { read.deref() }
            .as_ref()
            .expect("the current slot holds a value");
        let equal = value == current;
        #[cfg(feature = "mutants")]
        match self.mutant {
            Some(StoreMutant::EqualityIgnored) => return false,
            Some(StoreMutant::EqualityInverted) => return !equal,
            None => {}
        }
        equal
    }
}

impl<T: Send + Sync> SharedTx<T> {
    /// Publish `value`, with no compare: for a writer that knows its value
    /// changed, or a type without `PartialEq`. It always marks and wakes
    /// the cell's windows. The value the recycled slot held before, if
    /// any, is dropped here, on the writer's thread.
    pub fn publish(&mut self, value: T) {
        self.publish_with(|_| value);
    }

    /// Publish `make(old)`, with no compare, where `old` is as
    /// [`Self::store_with`]'s.
    pub fn publish_with(&mut self, make: impl FnOnce(Option<T>) -> T) {
        let slot = self.free_slot();
        self.fill(slot, make);
        self.swap_in(slot);
    }

    /// Plant `mutant` on this writer's compare (`mutants`): the incremental
    /// oracle's tests.
    #[cfg(feature = "mutants")]
    pub const fn plant(&mut self, mutant: StoreMutant) {
        self.mutant = Some(mutant);
    }

    /// Write `make(old)` into the free `slot`.
    fn fill(&self, slot: usize, make: impl FnOnce(Option<T>) -> T) {
        // The write ends with this block, before the slot is published.
        let write = self.inner.slots[slot].value.get_mut();
        // SAFETY: `slot` is not current and no claim on it is outstanding,
        // and readers claim only the current slot, so nothing reads it
        // until a swap publishes it.
        let value = unsafe { write.deref() };
        *value = Some(make(value.take()));
    }

    /// Publish the filled `slot`, retire the current one, and mark.
    fn swap_in(&mut self, slot: usize) {
        let retired = self.inner.state.swap(slot as u64, Ordering::AcqRel);
        let retired_slot = (retired & SLOT_MASK) as usize;
        // Moved even when it is zero. Skipping a zero move saved 0.6 ns a
        // publish when no window ever claimed the slot and cost 1.5 ns when
        // claimed and unclaimed slots mix (a mispredicted branch; M4 Pro,
        // writer thread), and publishes are rare.
        self.inner.slots[retired_slot]
            .claims
            .fetch_add(retired >> SLOT_BITS, Ordering::Relaxed);
        self.current = slot;
        self.inner.marks.set();
    }

    /// A slot that is not current and has no claim outstanding, waiting
    /// for one if none is.
    fn free_slot(&self) -> usize {
        let mut waited = false;
        loop {
            if let Some(slot) = self.free() {
                return slot;
            }
            if !std::mem::replace(&mut waited, true) {
                WRITER_WAITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            yield_now();
        }
    }
}

impl<T> SharedTx<T> {
    /// A slot that is not current and has no claim outstanding, if one is
    /// (`pub(crate)` for the loom models, which check that every store
    /// finds one).
    pub(crate) fn free(&self) -> Option<usize> {
        (0..self.inner.slots.len()).find(|&slot| {
            slot != self.current && self.inner.slots[slot].claims.load(Ordering::Acquire) == 0
        })
    }
}

impl<T> std::fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").field("id", &self.id()).finish()
    }
}

impl<T> std::fmt::Debug for SharedTx<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedTx")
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
    fn a_cell_for_31_windows_owns_33_slots() {
        let changes = Changes::new(8, || {});
        let (shared, _tx) = Shared::with_windows(&changes, 31, 0_u8);
        assert_eq!(shared.inner.slots.len(), 33);
    }

    #[test]
    #[should_panic(expected = "1 to 31 windows")]
    fn a_cell_for_no_window_is_refused() {
        Shared::with_windows(&Changes::new(8, || {}), 0, 0_u8);
    }

    #[test]
    #[should_panic(expected = "1 to 31 windows")]
    fn a_cell_for_32_windows_is_refused() {
        Shared::with_windows(&Changes::new(8, || {}), 32, 0_u8);
    }

    /// A second window subscribes, past the cell's `windows` once every
    /// slot is live, and is marked by the next store.
    #[test]
    fn a_subscription_past_the_cells_windows_is_refused() {
        let (a, b, c) = (
            Changes::new(8, || {}),
            Changes::new(8, || {}),
            Changes::new(8, || {}),
        );
        let (one, _) = Shared::new(&a, 0_u8);
        assert_eq!(one.subscribe(&b).err(), Some(SubscribeError::OneWindow));
        let (cell, mut tx) = Shared::with_windows(&a, 2, 0_u8);
        let in_b = cell.subscribe(&b).unwrap();
        assert_eq!(cell.subscribe(&c).err(), Some(SubscribeError::NoSlot));
        assert!(
            b.take(|id| assert_eq!(id, in_b.id())),
            "subscribing marks b"
        );
        tx.store(1);
        assert!(b.take(|id| assert_eq!(id, in_b.id())));
        assert!(a.take(|id| assert_eq!(id, cell.id())));
        assert_eq!(*in_b.claim_now(), 1);
    }

    /// The maker is the first of 31 windows: 30 more subscribe, and the
    /// next window gets `NoSlot`, an error and not a panic. A window that
    /// subscribed gets another handle on its slot, and a store marks the
    /// 31 windows and no other.
    #[test]
    fn a_cell_for_31_windows_refuses_the_32nd_with_an_error() {
        let windows: Vec<Changes> = (0..=super::super::MAX_WINDOWS)
            .map(|_| Changes::new(8, || {}))
            .collect();
        let (last, first) = windows.split_last().expect("32 windows");
        let (cell, mut tx) = Shared::with_windows(&first[0], super::super::MAX_WINDOWS, 0_u8);
        let subs: Vec<_> = first[1..]
            .iter()
            .map(|window| cell.subscribe(window).expect("a free slot"))
            .collect();
        assert_eq!(subs.len(), 30);
        assert_eq!(cell.subscribe(last).err(), Some(SubscribeError::NoSlot));
        let again = cell.subscribe(&first[30]).expect("its own slot");
        assert_eq!(again.id(), subs[29].id());
        for window in &windows {
            window.take(|_| {});
        }
        tx.store(1);
        for (k, window) in first.iter().enumerate() {
            assert!(window.take(|_| {}), "window {k} is marked");
        }
        assert!(!last.is_changed(), "the refused window is not");
        assert_eq!(*subs[29].claim_now(), 1);
    }

    #[test]
    fn a_read_keeps_its_publication_through_later_stores() {
        let (changes, shared, mut tx) = cell(vec![1]);
        let held = shared.claim_now();
        for k in 2..10 {
            tx.store(vec![k]);
        }
        assert_eq!(*held, [1], "the held publication is untouched");
        assert_eq!(*shared.claim_now(), [9]);
        drop(held);
        assert!(changes.take(|id| assert_eq!(id, shared.id())));
    }

    #[test]
    fn a_store_recycles_a_retired_value_no_reader_holds() {
        let (_changes, shared, mut tx) = cell(vec![0]);
        let held = shared.claim_now();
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
        assert_eq!(*shared.claim_now(), [20]);
    }

    #[test]
    fn a_store_waits_while_every_other_slot_is_held() {
        use std::time::{Duration, Instant};

        let (_changes, shared, mut tx) = cell(vec![0]);
        let waits = writer_waits();
        // Hold three publications; the fourth slot is current.
        let mut held: Vec<_> = (1..4)
            .map(|k| {
                let read = shared.claim_now();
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
        assert_eq!(*shared.claim_now(), [99]);
        assert_eq!((&*held[0], &*held[1]), (&vec![0], &vec![2]));
    }

    /// An equal store returns false and marks nothing; an unequal one
    /// publishes and marks (the positive control); `publish` marks an
    /// equal value too.
    #[test]
    fn an_equal_store_marks_nothing_and_publish_always_marks() {
        let (changes, shared, mut tx) = cell(vec![1, 2, 3]);
        changes.take(|_| {});
        assert!(!tx.store(vec![1, 2, 3]), "equal to the first value");
        assert!(!changes.is_changed(), "an equal store marked");
        assert!(tx.store(vec![1, 2, 4]));
        assert!(changes.take(|id| assert_eq!(id, shared.id())));
        assert_eq!(*shared.claim_now(), [1, 2, 4]);
        assert!(!tx.store(vec![1, 2, 4]), "equal to the last store");
        assert!(!changes.is_changed());
        tx.publish(vec![1, 2, 4]);
        assert!(
            changes.take(|id| assert_eq!(id, shared.id())),
            "publish marks"
        );
        tx.publish_with(|old| old.unwrap_or_default());
        assert!(changes.take(|_| {}), "and so does publish_with");
    }

    /// An equal `store` compares before it looks for a slot: with every
    /// other slot held it returns at once, where an unequal store waits
    /// (`a_store_waits_while_every_other_slot_is_held`).
    #[test]
    fn an_equal_store_neither_scans_nor_waits() {
        let (changes, shared, mut tx) = cell(vec![0]);
        let held: Vec<_> = (1..4)
            .map(|k| {
                let read = shared.claim_now();
                tx.store(vec![k]);
                read
            })
            .collect();
        changes.take(|_| {});
        let writer = std::thread::spawn(move || {
            let equal = tx.store(vec![3]);
            (equal, tx)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !writer.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(writer.is_finished(), "the equal store waited for a slot");
        let (stored, _tx) = writer.join().unwrap();
        assert!(!stored, "equal to the current publication");
        assert!(!changes.is_changed());
        drop(held);
    }

    /// An equal `store_with` leaves its value in the free slot, unpublished,
    /// and the next store gets it back as `old`; an unequal one publishes.
    #[test]
    fn an_equal_store_with_keeps_its_value_for_the_next_store() {
        let (changes, shared, mut tx) = cell(vec![5; 8]);
        changes.take(|_| {});
        let mut buffer = std::ptr::null();
        let equal = tx.store_with(|old| {
            assert!(old.is_none(), "a slot not yet written");
            let made = vec![5; 8];
            buffer = made.as_ptr();
            made
        });
        assert!(!equal && !changes.is_changed());
        let stored = tx.store_with(|old| {
            let mut v = old.expect("the equal value stayed in its slot");
            assert_eq!(v.as_ptr(), buffer, "its buffer comes back");
            v[0] = 6;
            v
        });
        assert!(stored);
        assert!(changes.take(|id| assert_eq!(id, shared.id())));
        assert_eq!(shared.claim_now()[..2], [6, 5]);
    }

    /// `ByPtr` stores compare by pointer: a shared handle is equal, an
    /// equal payload in another allocation is a change.
    #[test]
    fn a_by_ptr_store_compares_the_pointer() {
        use super::super::ByPtr;
        let changes = Changes::new(8, || {});
        let payload = ByPtr::new(Arc::new([9_u64; 512]));
        let (shared, mut tx) = Shared::new(&changes, payload.share());
        changes.take(|_| {});
        assert!(!tx.store(payload.share()), "the same allocation");
        assert!(!changes.is_changed());
        assert!(tx.store(ByPtr::new(Arc::new([9_u64; 512]))), "another one");
        assert!(changes.take(|id| assert_eq!(id, shared.id())));
        assert!(*shared.claim_now() != payload);
    }

    /// The planted bugs answer the compare wrongly, each its own way.
    #[cfg(feature = "mutants")]
    #[test]
    fn the_planted_store_bugs_answer_wrongly() {
        let (changes, _shared, mut tx) = cell(vec![1]);
        changes.take(|_| {});
        tx.plant(StoreMutant::EqualityIgnored);
        assert!(tx.store(vec![1]), "an equal store published");
        assert!(changes.take(|_| {}));
        tx.plant(StoreMutant::EqualityInverted);
        assert!(!tx.store(vec![2]), "an unequal store was skipped");
        assert!(tx.store(vec![1]), "and an equal one published");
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
            let read = shared.claim_now();
            assert!(read.iter().all(|w| *w == read[0]), "torn publication");
            assert!(read[0] >= last);
            last = read[0];
        }
        writer.join().unwrap();
    }
}
