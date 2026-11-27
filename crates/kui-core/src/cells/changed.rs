//! A window's changed bits (ADR-048 §2: a write sets one changed bit per
//! window, and the writer walks no routes).
//!
//! [`Changes`] holds one summary bit, plus one bit per off-thread cell (its
//! [`CellId`]), so the frame's drain finds the cells that changed in
//! O(capacity / 64 + change): one load per 64 cells, then one step per
//! changed cell, and nothing at all when the summary is clear. A write
//! sets its cell's bit. The first write after a [`Changes::take`] also
//! sets the summary and calls the window's waker, once: a burst of writes
//! costs one wake. A feed (an inbox or a latest map) also calls the
//! window's feed waker ([`Changes::with_feed`]) on its first write since
//! the UI thread last took it ([`Feed::Waiting`]), and an inbox on the push
//! that fills its producers' buffer to half its capacity
//! ([`Feed::Filling`]): a covered window wakes only for these, to ingest at
//! most at 4 Hz, or at once when an inbox fills up.
//!
//! No wake is lost. A writer sets its cell's bit before the summary, and
//! the drain clears the summary before it reads the cell bits, all with
//! acquire-release read-modify-writes. A write whose bit the drain misses
//! therefore sets the summary after the drain cleared it, and wakes. A
//! drain that reads a cell's bit sees everything the writer stored before
//! setting it.

use super::marks::Slots;
use super::sync::{Arc, AtomicBool, AtomicU64, Mutex, MutexGuard, Ordering};

/// One off-thread cell's place in its window's [`Changes`].
///
/// An id is reused once its cell is dropped, so a drain may report an id
/// whose cell was dropped and replaced since its write: a spurious change,
/// never a missed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId(u32);

/// A handle's place in its window: its change set's address, the cell's
/// id there, and the cell's own address (its row's key). A row read
/// checks, indexes and matches with these, kept in the handle so a read
/// that finds its row filled does not look through the cell. The handle
/// keeps its set and its cell alive, so neither address names anything
/// else while the handle lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InWindow {
    pub(crate) set: usize,
    pub(crate) cell: usize,
    pub(crate) id: CellId,
}

impl InWindow {
    /// The place of the cell at address `cell` in `changes`' window, as
    /// `id`.
    pub(crate) fn new((changes, id): (&Changes, CellId), cell: usize) -> Self {
        Self {
            set: changes.addr(),
            cell,
            id,
        }
    }
}

/// What a feed (an inbox or a latest map) tells its window's feed waker
/// ([`Changes::with_feed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    /// The feed's first write since the UI thread last took it: data
    /// waits.
    Waiting,
    /// An inbox's producers filled their buffer to half its capacity: take
    /// it soon, or they wait for space.
    Filling,
}

impl CellId {
    /// The id as an index (below [`Changes::capacity`]).
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A window's changed bits: the summary, which wakes the window, and one bit
/// per off-thread cell. Clones share the bits.
#[derive(Clone)]
pub struct Changes {
    inner: Arc<Inner>,
}

struct Inner {
    summary: AtomicBool,
    words: Box<[AtomicU64]>,
    ids: Mutex<Ids>,
    /// Subscriptions have ended since the drain last looked
    /// ([`Changes::retire`]).
    retiring: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
    /// The window's feed waker (`Changes::with_feed`).
    feed: Box<dyn Fn(Feed) + Send + Sync>,
    /// The setting that sizes the set, which a full set's panic names.
    setting: &'static str,
}

struct Ids {
    next: u32,
    free: Vec<u32>,
    /// Whether a row table reads this set: one may, since its drain takes
    /// the bits every other table would need.
    has_rows: bool,
    /// Ended subscriptions of several-window cells, for the drain.
    retired: Vec<Retired>,
}

/// A several-window cell's subscription that ended in this window: its id
/// here, the cell's slot to release, and the slot's epoch at the drop (see
/// `marks`).
pub(crate) struct Retired {
    pub(crate) id: CellId,
    pub(crate) slots: Arc<Slots>,
    pub(crate) slot: usize,
    pub(crate) epoch: u32,
}

impl Changes {
    /// Bits for `capacity` cells (rounded up to a multiple of 64), and the
    /// window's `wake`, called by the first write after each
    /// [`Self::take`]. `wake` runs on the writing thread; it must not block.
    ///
    /// # Panics
    ///
    /// If `capacity` is 0 or does not fit a `u32`.
    pub fn new(capacity: usize, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::sized_by(capacity, "the change set's capacity", wake)
    }

    /// [`Self::new`], with `capacity` read from the setting `setting`, which
    /// a full set's panic names (a window's `Config::cells`).
    ///
    /// # Panics
    ///
    /// If `capacity` is 0 or does not fit a `u32`.
    pub fn sized_by(
        capacity: usize,
        setting: &'static str,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::with_feed(capacity, setting, wake, |_| {})
    }

    /// [`Self::sized_by`], with the window's `feed` waker, called on the
    /// writer's thread past the feed's lock: with [`Feed::Waiting`] by a
    /// feed's first write since the UI thread last took it, and with
    /// [`Feed::Filling`] instead by the push that fills an inbox's
    /// producers' buffer to half its capacity (once a buffer). `wake` is
    /// called as well, as for any cell. A covered window ingests on these
    /// alone. It must not block.
    ///
    /// # Panics
    ///
    /// If `capacity` is 0 or does not fit a `u32`.
    pub fn with_feed(
        capacity: usize,
        setting: &'static str,
        wake: impl Fn() + Send + Sync + 'static,
        feed: impl Fn(Feed) + Send + Sync + 'static,
    ) -> Self {
        assert!(
            capacity > 0 && u32::try_from(capacity).is_ok(),
            "a change set holds 1 to u32::MAX cells"
        );
        let words = capacity.div_ceil(64);
        Self {
            inner: Arc::new(Inner {
                summary: AtomicBool::new(false),
                words: (0..words).map(|_| AtomicU64::new(0)).collect(),
                ids: Mutex::new(Ids {
                    next: 0,
                    free: Vec::with_capacity(words * 64),
                    has_rows: false,
                    retired: Vec::new(),
                }),
                retiring: AtomicBool::new(false),
                wake: Box::new(wake),
                feed: Box::new(feed),
                setting,
            }),
        }
    }

    fn ids(&self) -> MutexGuard<'_, Ids> {
        self.inner
            .ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record that a row table reads this set; false if one already does.
    pub(crate) fn attach_rows(&self) -> bool {
        !std::mem::replace(&mut self.ids().has_rows, true)
    }

    /// The set's row table is gone: release every subscription that ended
    /// waiting for its drain, and from now on release them at once.
    pub(crate) fn detach_rows(&self) {
        let mut retired = {
            let mut ids = self.ids();
            ids.has_rows = false;
            std::mem::take(&mut ids.retired)
        };
        self.release_all(&mut retired);
    }

    /// Release each entry's slot, under its cell's lock, if the slot has
    /// not moved to `LIVE` since the drop that retired it; then free the
    /// released entries' ids under one ids lock. Empties `retired`.
    ///
    /// An id freed after its cell's lock is dropped is still read by no
    /// one: the writer reads only live slots, and a window that reclaims a
    /// released slot takes a new id.
    fn release_all(&self, retired: &mut Vec<Retired>) {
        retired.retain(|entry| entry.slots.release(entry.slot, entry.epoch));
        if !retired.is_empty() {
            let mut ids = self.ids();
            for entry in retired.drain(..) {
                self.free_locked(&mut ids, entry.id);
            }
        }
    }

    /// Whether `self` and `other` are one set.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// The set's address: equal for two live sets only when they are one.
    pub(crate) fn addr(&self) -> usize {
        Arc::as_ptr(&self.inner).addr()
    }

    /// A weak wake callback that invokes the window's `wake` closure while
    /// this change set is alive and becomes a no-op once the window drops.
    ///
    /// Not in the loom models: loom's `Arc` has no `Weak`, and the models
    /// don't drive the text engine's waker.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn wake_handle(&self) -> impl Fn() + Send + Sync + 'static {
        let weak = Arc::downgrade(&self.inner);
        move || {
            if let Some(inner) = weak.upgrade() {
                (inner.wake)();
            }
        }
    }

    /// Mark `id` changed; the first mark after a take wakes the window.
    pub(crate) fn mark(&self, id: CellId) {
        let inner = &*self.inner;
        let bit = 1 << (id.0 % 64);
        let previous = inner.words[id.index() / 64].fetch_or(bit, Ordering::AcqRel);
        // The swap's acquire half reads `uncover`'s release: a waker that
        // reads a cover flag then sees it cleared.
        if previous & bit == 0 && !inner.summary.swap(true, Ordering::AcqRel) {
            (inner.wake)();
        }
    }

    /// Call the window's feed waker.
    pub(crate) fn feed(&self, feed: Feed) {
        (self.inner.feed)(feed);
    }

    /// Hand an ended subscription's id to the drain, which releases its
    /// row and slot and frees the id. With no row table there is no drain:
    /// the slot is released and the id freed here.
    pub(crate) fn retire(&self, retired: Retired) {
        let mut ids = self.ids();
        if ids.has_rows {
            ids.retired.push(retired);
            // An RMW, like the drain's swap. A plain store is as sound in
            // the memory model, but loom 0.7 let the swap read past it and
            // lose the flag (the reclaim model); two RMWs it orders exactly.
            self.inner.retiring.fetch_or(true, Ordering::Release);
        } else if retired.slots.release_dropped(retired.slot) {
            // The caller, the last drop, holds the cell's lock.
            self.free_locked(&mut ids, retired.id);
        }
    }

    /// The drain's retire pass: for each ended subscription, `release_row`
    /// (its row's claim), then its slot's release, and its id freed if the
    /// slot was not revived since the drop. `scratch` is reused. With
    /// nothing retired it reads one flag.
    #[inline]
    pub(crate) fn drain_retired(
        &self,
        scratch: &mut Vec<Retired>,
        release_row: impl FnMut(&Retired),
    ) {
        // A load first: most frames retire nothing, and a load is cheaper
        // than the swap. A retire's flag precedes its mark, so the frame
        // that mark wakes sees it.
        if self.inner.retiring.load(Ordering::Acquire) {
            self.drain_retired_now(scratch, release_row);
        }
    }

    /// [`Self::drain_retired`] past its flag load. Out of line: a frame
    /// rarely has a subscription that ended, and inlined, the pass's locks
    /// and loops took registers from the frame's own loops.
    #[cold]
    #[inline(never)]
    fn drain_retired_now(&self, scratch: &mut Vec<Retired>, mut release_row: impl FnMut(&Retired)) {
        if !self.inner.retiring.swap(false, Ordering::AcqRel) {
            return;
        }
        std::mem::swap(&mut self.ids().retired, scratch);
        for retired in scratch.iter() {
            release_row(retired);
        }
        self.release_all(scratch);
    }

    /// Free `id`: its bit cleared, its number back on the free list.
    fn free_locked(&self, ids: &mut Ids, id: CellId) {
        let bit = 1_u64 << (id.0 % 64);
        self.inner.words[id.index() / 64].fetch_and(!bit, Ordering::AcqRel);
        ids.free.push(id.0);
    }

    /// The ids on the free list, sorted, and how many ids were ever made:
    /// for the double-free checks.
    #[cfg(test)]
    pub(crate) fn free_ids(&self) -> (Vec<u32>, u32) {
        let ids = self.ids();
        let mut free = ids.free.clone();
        free.sort_unstable();
        (free, ids.next)
    }

    /// How many cells the set can hold at once.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inner.words.len() * 64
    }

    /// Clear `cover`, the flag a waker reads to stay quiet while its
    /// window is covered, and order the clear against every writer's first
    /// mark with a read-modify-write of the summary that changes nothing.
    /// A first mark after it in the summary's order acquires it and sees
    /// the flag clear in its waker; one before it set the summary, which
    /// the window's next drain then reads even through its one-load check
    /// ([`Self::is_changed`]). With a plain store the drain's load and the
    /// waker's load may both miss the other side's store, and the summary
    /// stays set with no wake. kui-app calls it when a covered window is
    /// exposed; not a frame-path call.
    pub fn uncover(&self, cover: &AtomicBool) {
        cover.store(false, Ordering::Relaxed);
        self.inner.summary.fetch_or(false, Ordering::AcqRel);
    }

    /// Whether a cell changed since the last [`Self::take`].
    #[must_use]
    pub fn is_changed(&self) -> bool {
        self.inner.summary.load(Ordering::Acquire)
    }

    /// Clear the bits and report each changed cell to `changed`, in id
    /// order. Returns whether anything changed. One thread takes: the
    /// window's UI thread, at the frame's drain. With nothing changed it
    /// reads one bit.
    pub fn take(&self, mut changed: impl FnMut(CellId)) -> bool {
        let inner = &*self.inner;
        if !inner.summary.swap(false, Ordering::AcqRel) {
            return false;
        }
        for (index, word) in inner.words.iter().enumerate() {
            if word.load(Ordering::Acquire) == 0 {
                continue;
            }
            let mut bits = word.swap(0, Ordering::AcqRel);
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                changed(CellId(index as u32 * 64 + bit));
            }
        }
        true
    }

    /// Report each cell changed since the last [`Self::take`], in id
    /// order, without clearing anything: the demand a frame would see.
    pub fn peek(&self, mut changed: impl FnMut(CellId)) -> bool {
        let inner = &*self.inner;
        if !inner.summary.load(Ordering::Acquire) {
            return false;
        }
        for (index, word) in inner.words.iter().enumerate() {
            let mut bits = word.load(Ordering::Acquire);
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                changed(CellId(index as u32 * 64 + bit));
            }
        }
        true
    }

    /// A new cell's id, or `None` when every id is in use.
    pub(crate) fn try_register(&self) -> Option<CellId> {
        let mut ids = self.ids();
        let id = match ids.free.pop() {
            Some(id) => id,
            None => {
                if ids.next as usize >= self.capacity() {
                    return None;
                }
                ids.next += 1;
                ids.next - 1
            }
        };
        Some(CellId(id))
    }

    /// A new cell's bit.
    ///
    /// # Panics
    ///
    /// When every id is in use; the message names the setting that sizes
    /// the set.
    pub(crate) fn register(&self) -> Mark {
        let Some(id) = self.try_register() else {
            self.full()
        };
        Mark {
            changes: self.clone(),
            id,
        }
    }

    /// The panic of a full set, naming the setting that sizes it.
    pub(crate) fn full(&self) -> ! {
        panic!(
            "the change set holds {} cells, all in use: raise {}",
            self.capacity(),
            self.inner.setting
        )
    }
}

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("capacity", &self.capacity())
            .field("changed", &self.is_changed())
            .finish_non_exhaustive()
    }
}

/// One cell's bit: set by its writes, freed with the cell.
pub(crate) struct Mark {
    changes: Changes,
    id: CellId,
}

impl Mark {
    pub(crate) const fn id(&self) -> CellId {
        self.id
    }

    /// Whether the bit is in `changes`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn is_in(&self, changes: &Changes) -> bool {
        Arc::ptr_eq(&self.changes.inner, &changes.inner)
    }

    /// The window's change set.
    pub(crate) const fn changes(&self) -> &Changes {
        &self.changes
    }

    /// Mark the cell changed; the first mark after a take wakes the window.
    #[inline]
    pub(crate) fn set(&self) {
        self.changes.mark(self.id);
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        let mut ids = self.changes.ids();
        self.changes.free_locked(&mut ids, self.id);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn counted() -> (Changes, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let changes = Changes::new(100, move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        (changes, wakes)
    }

    fn taken(changes: &Changes) -> Vec<usize> {
        let mut ids = Vec::new();
        changes.take(|id| ids.push(id.index()));
        ids
    }

    #[test]
    fn a_burst_wakes_once_and_take_reports_each_cell_once() {
        let (changes, wakes) = counted();
        assert_eq!(changes.capacity(), 128);
        let marks: Vec<Mark> = (0..70).map(|_| changes.register()).collect();
        assert!(!changes.is_changed());
        for _ in 0..3 {
            marks[69].set();
            marks[2].set();
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert!(changes.is_changed());
        assert_eq!(taken(&changes), [2, 69]);
        assert!(!changes.take(|_| panic!("nothing changed")));
        marks[5].set();
        assert_eq!(
            wakes.load(Ordering::Relaxed),
            2,
            "the next burst wakes again"
        );
        assert_eq!(taken(&changes), [5]);
    }

    #[test]
    fn an_id_is_reused_once_its_cell_is_gone_and_starts_clean() {
        let (changes, _) = counted();
        let first = changes.register();
        let second = changes.register();
        assert_eq!((first.id().index(), second.id().index()), (0, 1));
        first.set();
        drop(first);
        let third = changes.register();
        assert_eq!(third.id().index(), 0, "reused");
        // The dropped cell's bit went with it.
        assert!(taken(&changes).is_empty());
    }

    #[test]
    #[should_panic(expected = "all in use: raise Config::cells")]
    fn a_full_set_refuses_another_cell_and_names_its_setting() {
        let changes = Changes::sized_by(64, "Config::cells", || {});
        let _marks: Vec<Mark> = (0..65).map(|_| changes.register()).collect();
    }

    #[test]
    fn a_peek_reports_without_clearing() {
        let (changes, _) = counted();
        let marks: Vec<Mark> = (0..3).map(|_| changes.register()).collect();
        assert!(!changes.peek(|_| panic!("nothing changed")));
        marks[2].set();
        let mut seen = Vec::new();
        assert!(changes.peek(|id| seen.push(id.index())));
        assert_eq!(seen, [2]);
        assert_eq!(taken(&changes), [2], "the peek took nothing");
    }
}
