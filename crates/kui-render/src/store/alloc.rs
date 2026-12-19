//! One kind's block allocator: size classes, dedicated blocks and
//! fence-retired frees over the kind's [`BuddySpace`].
//!
//! - **Size classes.** A segment's records of one kind take a block of the
//!   smallest power of two that holds them, from one record up to
//!   [`LARGEST_CLASS`] (64k records). A rewrite whose count stays in its
//!   block's class is written in place.
//! - **Dedicated blocks.** Past the largest class a block is the count
//!   rounded up to [`DEDICATED_GRANULE`] records, carved from a buddy block
//!   whose unused tail goes straight back, or, when no block of that order
//!   is free, from a run of adjacent free blocks that holds it.
//! - **Fence-retired frees.** A freed block may still be read by a
//!   submission on the GPU, so it waits in a queue tagged with the last
//!   submission that may read it, and returns to the space only once the
//!   completion check reports that submission done. [`KindAlloc::alloc`]
//!   therefore only ever hands out records no unfinished submission reads,
//!   which is what lets a new block be written in place while the previous
//!   frame is still running.
//! - **Reset** (a FULL delta) drops every block at once; until the
//!   submissions that read the old blocks are done, new blocks are not
//!   fresh, and their writes are staged.
//!
//! The queue is fixed in size; the window makes room before a delta can
//! overflow it ([`KindAlloc::pending_room`]).

use super::blocks::{BuddySpace, order_for};

/// The largest size class, in records.
pub(crate) const LARGEST_CLASS: u32 = 1 << 16;
/// Dedicated blocks are whole multiples of this many records.
pub(crate) const DEDICATED_GRANULE: u32 = 1 << 10;

/// A block of a kind's slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Block {
    /// Its first record.
    pub(crate) first: u32,
    /// The records it holds: its class, or its dedicated size.
    pub(crate) capacity: u32,
}

/// The block size that holds `records` records: its size class, or a
/// dedicated size past the largest class. 0 for none.
pub(crate) const fn capacity_for(records: u32) -> u32 {
    if records == 0 {
        0
    } else if records <= LARGEST_CLASS {
        1 << order_for(records)
    } else {
        records.div_ceil(DEDICATED_GRANULE) * DEDICATED_GRANULE
    }
}

/// A freed block and the last submission that may read it.
#[derive(Debug, Clone, Copy)]
struct Pending {
    block: Block,
    reader: u64,
}

/// Cumulative allocator counters for one kind.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocStats {
    pub(crate) allocs: u64,
    pub(crate) frees: u64,
    /// Allocations that found no block.
    pub(crate) failures: u64,
}

/// One kind's allocator.
#[derive(Debug)]
pub(crate) struct KindAlloc {
    space: BuddySpace,
    /// Freed blocks waiting for their reader, oldest first: a ring.
    pending: Vec<Pending>,
    head: usize,
    queued: usize,
    /// Blocks handed out since a reset are fresh only once this
    /// submission (the last that read the blocks a reset dropped) is done.
    reset_reader: u64,
    /// Records in blocks handed out and not freed.
    live: u64,
    /// Records in the queue.
    retiring: u64,
    /// The highest record end any block has reached since the window was
    /// made.
    high_water: u32,
    pub(crate) stats: AllocStats,
}

impl KindAlloc {
    /// An allocator over `capacity` records with room for `pending` freed
    /// blocks in flight.
    pub(crate) fn new(capacity: u32, pending: usize) -> Self {
        let pending = pending.max(1);
        Self {
            space: BuddySpace::new(capacity),
            pending: vec![
                Pending {
                    block: Block::default(),
                    reader: 0,
                };
                pending
            ],
            head: 0,
            queued: 0,
            reset_reader: 0,
            live: 0,
            retiring: 0,
            high_water: 0,
            stats: AllocStats::default(),
        }
    }

    /// Records the space holds.
    pub(crate) const fn capacity(&self) -> u32 {
        self.space.capacity()
    }

    /// Grow the space to `capacity` records; every block keeps its place.
    #[inline]
    pub(crate) fn grow(&mut self, capacity: u32) {
        self.space.grow(capacity);
    }

    /// Records in live blocks.
    pub(crate) const fn live_records(&self) -> u64 {
        self.live
    }

    /// Records freed and waiting for their reader.
    pub(crate) const fn retiring_records(&self) -> u64 {
        self.retiring
    }

    /// The highest record end reached.
    pub(crate) const fn high_water(&self) -> u32 {
        self.high_water
    }

    /// Whether it holds nothing: no live block and no freed one waiting
    /// for its reader.
    pub(crate) const fn idle(&self) -> bool {
        self.live == 0 && self.queued == 0
    }

    /// How many more frees the queue takes.
    pub(crate) const fn pending_room(&self) -> usize {
        self.pending.len() - self.queued
    }

    /// Frees waiting in the queue.
    #[cfg(test)]
    pub(crate) const fn pending_len(&self) -> usize {
        self.queued
    }

    /// A block for `records` records (at least 1) from space no unfinished
    /// submission reads, with whether it is fresh: whether no submission at
    /// all may still read it, given that every submission up to `done` is
    /// complete. `None` when no block is free.
    pub(crate) fn alloc(&mut self, records: u32, done: u64) -> Option<(Block, bool)> {
        let capacity = capacity_for(records.max(1));
        let order = order_for(capacity);
        let first = if let Some(first) = self.space.alloc(order) {
            let taken = 1u32 << order;
            if capacity < taken {
                // A dedicated block: the tail past it goes straight back.
                self.space.free_range(first + capacity, taken - capacity);
            }
            first
        } else if let Some(first) = (capacity > LARGEST_CLASS)
            .then(|| self.space.alloc_run(capacity))
            .flatten()
        {
            // No aligned block of its order is free, but adjacent ones hold it.
            first
        } else {
            self.stats.failures += 1;
            return None;
        };
        self.stats.allocs += 1;
        self.live += u64::from(capacity);
        self.high_water = self.high_water.max(first + capacity);
        let block = Block { first, capacity };
        Some((block, done >= self.reset_reader))
    }

    /// Free `block`, which submissions up to `reader` may read (0: none
    /// read it). It is reused only after [`Self::retire`] reaches
    /// `reader`. The caller has made room ([`Self::pending_room`]).
    #[inline]
    pub(crate) fn free(&mut self, block: Block, reader: u64) {
        debug_assert!(block.capacity > 0, "a free of no block");
        self.stats.frees += 1;
        self.live -= u64::from(block.capacity);
        if reader == 0 {
            self.space.free_range(block.first, block.capacity);
            return;
        }
        if self.queued == self.pending.len() {
            // A bug guard: the window makes room first. Retiring early here
            // could hand out a block the GPU still reads, so the block is
            // kept out of use instead (counted as live until a reset).
            debug_assert!(false, "the free queue overflowed");
            self.live += u64::from(block.capacity);
            return;
        }
        debug_assert!(
            self.queued == 0 || self.pending[self.back()].reader <= reader,
            "frees queue in submission order"
        );
        let at = (self.head + self.queued) % self.pending.len();
        self.pending[at] = Pending { block, reader };
        self.queued += 1;
        self.retiring += u64::from(block.capacity);
    }

    fn back(&self) -> usize {
        (self.head + self.queued - 1) % self.pending.len()
    }

    /// Every submission up to `done` is complete: give back the blocks
    /// they were the last to read.
    #[inline]
    pub(crate) fn retire(&mut self, done: u64) {
        if self.queued > 0 {
            self.retire_queued(done);
        }
    }

    #[inline(never)]
    fn retire_queued(&mut self, done: u64) {
        while self.queued > 0 {
            let Pending { block, reader } = self.pending[self.head];
            if reader > done {
                break;
            }
            self.space.free_range(block.first, block.capacity);
            self.retiring -= u64::from(block.capacity);
            self.head = (self.head + 1) % self.pending.len();
            self.queued -= 1;
        }
    }

    /// Drop every block, live or retiring: submissions up to `reader` may
    /// still read them, so blocks handed out before that is done are not
    /// fresh.
    pub(crate) fn reset(&mut self, reader: u64) {
        self.space.reset();
        self.head = 0;
        self.queued = 0;
        self.live = 0;
        self.retiring = 0;
        self.reset_reader = self.reset_reader.max(reader);
    }

    /// The frame being built ends with no submission (nothing staged), so
    /// no submission after `last` reads what it freed: blocks queued for a
    /// later one wait for `last` instead, and are not held until some later
    /// frame submits. The queue is in reader order, so only its back, this
    /// frame's frees, can wait past `last`.
    pub(crate) fn unsubmitted(&mut self, last: u64) {
        let len = self.pending.len();
        for at in (0..self.queued).rev() {
            let entry = &mut self.pending[(self.head + at) % len];
            if entry.reader <= last {
                break;
            }
            entry.reader = last;
        }
        self.reset_reader = self.reset_reader.min(last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacities_are_classes_then_dedicated_sizes() {
        assert_eq!(capacity_for(0), 0);
        assert_eq!(capacity_for(1), 1);
        assert_eq!(capacity_for(3), 4);
        assert_eq!(capacity_for(64), 64);
        assert_eq!(capacity_for(65), 128);
        assert_eq!(capacity_for(LARGEST_CLASS), LARGEST_CLASS);
        assert_eq!(capacity_for(LARGEST_CLASS + 1), LARGEST_CLASS + 1024);
        assert_eq!(capacity_for(100_000), 100_352);
    }

    /// `frees_wait_for_retirement`: a freed block is not handed out again
    /// until the submission that last read it is reported done.
    #[test]
    fn frees_wait_for_retirement() {
        let mut alloc = KindAlloc::new(8, 16);
        let (a, fresh) = alloc.alloc(4, 0).expect("room");
        assert!(fresh);
        let (b, _) = alloc.alloc(4, 0).expect("room");
        assert_eq!((a.first, b.first), (0, 4));
        // Submission 7 drew `a`; it is freed while 7 may still run.
        alloc.free(a, 7);
        assert_eq!(alloc.retiring_records(), 4);
        assert_eq!(
            alloc.alloc(4, 6),
            None,
            "a's records are not reused before 7 is done"
        );
        alloc.retire(6);
        assert_eq!(alloc.alloc(1, 6), None, "still not before 7");
        alloc.retire(7);
        assert_eq!(alloc.retiring_records(), 0);
        let (again, fresh) = alloc.alloc(4, 7).expect("retired");
        assert_eq!(again, a);
        assert!(fresh, "no unfinished submission reads it");
    }

    #[test]
    fn a_block_no_submission_read_is_reused_at_once() {
        let mut alloc = KindAlloc::new(4, 4);
        let (a, _) = alloc.alloc(4, 0).expect("room");
        alloc.free(a, 0);
        assert_eq!(alloc.alloc(4, 0).map(|(b, _)| b), Some(a));
    }

    #[test]
    fn retirement_follows_submission_order() {
        let mut alloc = KindAlloc::new(16, 8);
        let blocks: Vec<Block> = (0..4).map(|_| alloc.alloc(4, 0).expect("room").0).collect();
        for (block, reader) in blocks.iter().zip([3, 3, 5, 9]) {
            alloc.free(*block, reader);
        }
        alloc.retire(4);
        assert_eq!(alloc.retiring_records(), 8, "the two read by 5 and 9 wait");
        assert_eq!(alloc.pending_len(), 2);
        alloc.retire(9);
        assert_eq!(alloc.pending_len(), 0);
        assert_eq!(alloc.live_records(), 0);
    }

    /// A frame that ends with no submission: its frees, queued for the
    /// submission it would have made (5), wait for the last one made (4);
    /// an earlier frame's free keeps its own reader.
    #[test]
    fn frees_of_a_frame_that_submits_nothing_wait_for_the_last_submission() {
        let mut alloc = KindAlloc::new(16, 8);
        let blocks: Vec<Block> = (0..3).map(|_| alloc.alloc(4, 0).expect("room").0).collect();
        for (block, reader) in blocks.iter().zip([3, 5, 5]) {
            alloc.free(*block, reader);
        }
        alloc.unsubmitted(4);
        alloc.retire(2);
        assert_eq!(alloc.pending_len(), 3, "3 still reads the first");
        alloc.retire(3);
        assert_eq!(alloc.pending_len(), 2);
        alloc.retire(4);
        assert_eq!(alloc.pending_len(), 0, "nothing after 4 reads the rest");
    }

    #[test]
    fn dedicated_blocks_give_their_tail_back() {
        let mut alloc = KindAlloc::new(1 << 18, 4);
        let (big, _) = alloc.alloc(100_000, 0).expect("room");
        assert_eq!(
            big,
            Block {
                first: 0,
                capacity: 100_352
            }
        );
        // The rest of the 128k block is usable at once.
        let (small, _) = alloc.alloc(16, 0).expect("room");
        assert_eq!(small.first, 100_352);
        alloc.free(big, 0);
        alloc.free(small, 0);
        assert_eq!(
            alloc.alloc(1 << 18, 0).map(|(b, _)| b.first),
            Some(0),
            "all merged"
        );
    }

    #[test]
    fn a_dedicated_block_takes_a_run_when_no_aligned_block_is_free() {
        // One small block in the low half: no aligned 2^18 block is free,
        // but 2^18 - 8 adjacent records are.
        let mut alloc = KindAlloc::new(1 << 18, 4);
        let (small, _) = alloc.alloc(8, 0).expect("room");
        let (big, _) = alloc.alloc(140_000, 0).expect("a run holds it");
        assert_eq!(
            big,
            Block {
                first: 8,
                capacity: 140_288
            }
        );
        let (top, _) = alloc.alloc(LARGEST_CLASS, 0).expect("the rest is free");
        assert_eq!(top.first, 3 << 16);
        assert_eq!(alloc.stats.failures, 0);
        for block in [small, big, top] {
            alloc.free(block, 0);
        }
        assert_eq!(
            alloc.alloc(1 << 18, 0).map(|(b, _)| b.first),
            Some(0),
            "all merged"
        );
    }

    #[test]
    fn a_reset_drops_everything_and_marks_new_blocks_not_fresh() {
        let mut alloc = KindAlloc::new(8, 4);
        let (a, _) = alloc.alloc(8, 0).expect("room");
        alloc.free(a, 2);
        alloc.reset(3);
        assert_eq!(alloc.pending_len(), 0);
        let (b, fresh) = alloc.alloc(8, 2).expect("the whole space is free");
        assert_eq!(b.first, 0);
        assert!(!fresh, "submission 3 may still read it");
        alloc.free(b, 0);
        assert!(alloc.alloc(8, 3).expect("room").1, "fresh once 3 is done");
    }

    #[test]
    fn the_high_water_mark_is_the_highest_end() {
        let mut alloc = KindAlloc::new(64, 4);
        let (a, _) = alloc.alloc(8, 0).expect("room");
        let (b, _) = alloc.alloc(8, 0).expect("room");
        assert_eq!(alloc.high_water(), 16);
        alloc.free(b, 0);
        alloc.free(a, 0);
        assert_eq!(alloc.high_water(), 16, "it never falls");
    }
}
