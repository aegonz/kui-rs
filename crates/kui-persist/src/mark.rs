//! A store's change mark: its change count, whether a change is unsaved,
//! and whether the burst of changes since the last save began has woken
//! the save thread. Every change and the save's first step are one atomic
//! read-modify-write each on the same word, so a change is either in the
//! count a save writes, or opens the next burst and wakes the thread. A
//! change needs no lock for it: `Store::touch` takes none.
//!
//! The first change of a burst also keeps its time, for the store's
//! ceiling; that time decides no wake.
//!
//! The process's count of unsaved stores (`saver::DIRTY_STORES`, which a
//! flush of every store and `save_all_soon` read as "nothing to do" at 0)
//! is kept by these steps: a change from saved adds one before the mark
//! says unsaved, and a settle or a retire takes one off after it says
//! saved, so the count is never below the stores unsaved. A `touch` holds
//! no lock a save waits on, so a save can settle a change as soon as the
//! mark shows it: a count added after the mark would let a flush read 0
//! while another store is unsaved.

use crate::sync::{AtomicU64, AtomicUsize, Ordering};

/// Bit 0: a change is unsaved.
const DIRTY: u64 = 1;
/// Bit 1: a change came since the last save began; it woke the thread.
const BURST: u64 = 2;
/// The change count, from bit 2.
const SHIFT: u32 = 2;

/// Whether the mark `bits` (from [`Mark::load`]) holds an unsaved change.
pub(crate) const fn dirty(bits: u64) -> bool {
    bits & DIRTY != 0
}

/// The change count in the mark `bits`.
pub(crate) const fn count(bits: u64) -> u64 {
    bits >> SHIFT
}

/// What a change found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Change {
    /// The first change since the last save began: it wakes the save
    /// thread (once per burst).
    pub(crate) opened: bool,
    /// The store was saved before it: it is unsaved now.
    pub(crate) was_clean: bool,
}

pub(crate) struct Mark {
    bits: AtomicU64,
    /// When the open burst's first change came (0: none since the last
    /// save began), for the ceiling.
    first: AtomicU64,
}

impl Mark {
    pub(crate) fn new() -> Self {
        Self {
            bits: AtomicU64::new(0),
            first: AtomicU64::new(0),
        }
    }

    /// The mark as it stands: read it with [`dirty`] and [`count`].
    pub(crate) fn load(&self) -> u64 {
        self.bits.load(Ordering::Acquire)
    }

    /// When the open burst's first change came; 0 when none has since the
    /// last save began, or its time is not stored yet.
    pub(crate) fn first(&self) -> u64 {
        self.first.load(Ordering::Relaxed)
    }

    /// One change, at `now`: the count goes up, the store is unsaved, and
    /// the burst is open. The change that opens it stores its time. A
    /// change from saved adds one to `unsaved` first (and takes it back if
    /// another change got there before it).
    pub(crate) fn change(&self, now: u64, unsaved: &AtomicUsize) -> Change {
        // Only a guess for the exchange: the exchange that succeeds reads
        // the mark it replaces with Acquire, and every decision below is
        // made on that value. A failed one (or a spurious failure of the
        // weak exchange) hands the next guess, relaxed too.
        let mut before = self.bits.load(Ordering::Relaxed);
        loop {
            let from_saved = !dirty(before);
            if from_saved {
                unsaved.fetch_add(1, Ordering::AcqRel);
            }
            let next = before.wrapping_add(1 << SHIFT) | BURST | DIRTY;
            match self
                .bits
                .compare_exchange_weak(before, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(bits) => {
                    if from_saved {
                        unsaved.fetch_sub(1, Ordering::AcqRel);
                    }
                    before = bits;
                }
            }
        }
        let opened = before & BURST == 0;
        if opened {
            // After the save's `first = 0` whenever this change came after
            // the save's step (that step closed the burst, and this change
            // read its write), so an open burst never keeps a 0 here. An
            // opener the save already counted may store its time after the
            // save's 0: the store reads as clean or as a newer burst, and
            // the ceiling times from a moment a little early.
            self.first.store(now, Ordering::Relaxed);
        }
        Change {
            opened,
            was_clean: before & DIRTY == 0,
        }
    }

    /// A save's first step: the change count it writes, or `None` when
    /// nothing is unsaved. Closes the burst in the same atomic step that
    /// reads the count, so a change after it opens the next burst and
    /// wakes the thread. Only a save calls it, one at a time (the store's
    /// io lock), and nothing else clears the unsaved bit meanwhile.
    pub(crate) fn begin_save(&self) -> Option<u64> {
        if !dirty(self.load()) {
            return None;
        }
        // Before the burst closes: see `change`.
        self.first.store(0, Ordering::Relaxed);
        let bits = self.bits.fetch_and(!BURST, Ordering::AcqRel);
        Some(count(bits))
    }

    /// Clears the unsaved bit if no change came since the save step that
    /// gave `count` (whose value the file now holds), and then takes the
    /// store off `unsaved`. `true` when it did.
    pub(crate) fn settle(&self, count: u64, unsaved: &AtomicUsize) -> bool {
        let marked = (count << SHIFT) | DIRTY;
        let settled = self
            .bits
            .compare_exchange(marked, count << SHIFT, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if settled {
            unsaved.fetch_sub(1, Ordering::AcqRel);
        }
        settled
    }

    /// The store is retired: nothing unsaved is kept. A change that was
    /// unsaved is taken off `unsaved`; `true` then.
    pub(crate) fn retire(&self, unsaved: &AtomicUsize) -> bool {
        let was = dirty(self.bits.fetch_and(!(DIRTY | BURST), Ordering::AcqRel));
        if was {
            unsaved.fetch_sub(1, Ordering::AcqRel);
        }
        was
    }
}
