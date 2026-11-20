//! A window's changed bits (ADR-048 §2: a write sets one changed bit per
//! window, and the writer walks no routes).
//!
//! [`Changes`] holds one summary bit, plus one bit per off-thread cell (its
//! [`CellId`]), so the frame's drain finds the cells that changed in
//! O(capacity / 64 + change): one load per 64 cells, then one step per
//! changed cell, and nothing at all when the summary is clear. A write
//! sets its cell's bit. The first write after a [`Changes::take`] also
//! sets the summary and calls the window's waker, once: a burst of writes
//! costs one wake.
//!
//! No wake is lost. A writer sets its cell's bit before the summary, and
//! the drain clears the summary before it reads the cell bits, all with
//! acquire-release read-modify-writes. A write whose bit the drain misses
//! therefore sets the summary after the drain cleared it, and wakes. A
//! drain that reads a cell's bit sees everything the writer stored before
//! setting it.

use super::sync::{Arc, AtomicBool, AtomicU64, Mutex, Ordering};

/// One off-thread cell's place in its window's [`Changes`].
///
/// An id is reused once its cell is dropped, so a drain may report an id
/// whose cell was dropped and replaced since its write: a spurious change,
/// never a missed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId(u32);

impl CellId {
    /// The id as an index (below [`Changes::capacity`]).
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
    wake: Box<dyn Fn() + Send + Sync>,
    /// Whether a row table reads this set: one may, since its drain takes
    /// the bits every other table would need.
    #[cfg(not(all(test, loom)))]
    has_rows: AtomicBool,
}

struct Ids {
    next: u32,
    free: Vec<u32>,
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
                }),
                wake: Box::new(wake),
                #[cfg(not(all(test, loom)))]
                has_rows: AtomicBool::new(false),
            }),
        }
    }

    /// Record that a row table reads this set; false if one already does.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn attach_rows(&self) -> bool {
        !self.inner.has_rows.swap(true, Ordering::AcqRel)
    }

    /// The set's row table is gone.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn detach_rows(&self) {
        self.inner.has_rows.store(false, Ordering::Release);
    }

    /// How many cells the set can hold at once.
    pub fn capacity(&self) -> usize {
        self.inner.words.len() * 64
    }

    /// Whether a cell changed since the last [`Self::take`].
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

    /// A new cell's bit.
    ///
    /// # Panics
    ///
    /// When every id is in use.
    pub(crate) fn register(&self) -> Mark {
        let mut ids = self
            .inner
            .ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = match ids.free.pop() {
            Some(id) => id,
            None => {
                assert!(
                    (ids.next as usize) < self.capacity(),
                    "the change set holds {} cells, all in use",
                    self.capacity()
                );
                ids.next += 1;
                ids.next - 1
            }
        };
        drop(ids);
        Mark {
            changes: self.clone(),
            id: CellId(id),
        }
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

    /// Mark the cell changed; the first mark after a take wakes the window.
    pub(crate) fn set(&self) {
        let inner = &*self.changes.inner;
        let bit = 1 << (self.id.0 % 64);
        let previous = inner.words[self.id.index() / 64].fetch_or(bit, Ordering::AcqRel);
        if previous & bit == 0 && !inner.summary.swap(true, Ordering::AcqRel) {
            (inner.wake)();
        }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        let inner = &*self.changes.inner;
        let bit = 1_u64 << (self.id.0 % 64);
        inner.words[self.id.index() / 64].fetch_and(!bit, Ordering::AcqRel);
        inner
            .ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .free
            .push(self.id.0);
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
    #[should_panic(expected = "all in use")]
    fn a_full_set_refuses_another_cell() {
        let changes = Changes::new(64, || {});
        let _marks: Vec<Mark> = (0..65).map(|_| changes.register()).collect();
    }
}
