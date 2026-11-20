//! A kind's slab as an address space of records: a binary buddy system.
//!
//! Every block is a power-of-two number of records, aligned to its size.
//! Each order keeps its free blocks in a [`BitTree`], so the lowest free
//! block of an order is found in a few word scans and a freed block meets
//! its free buddy in O(1) and merges with it. A range that is not one
//! block (a dedicated block, or the slab itself when its size is not a power
//! of two) is a run of aligned blocks, freed piece by piece.
//!
//! Everything is sized when the space is made: allocating, freeing and
//! merging never allocate. Growing the space ([`BuddySpace::grow`], a
//! slab growth: a transition frame) builds its trees again.

/// The largest order: records 0 to 2^24 - 1, the slab's whole address.
pub(crate) const MAX_ORDER: u32 = 24;

/// A set of indices below a fixed length, with its lowest member found in
/// one word scan per level.
///
/// Level 0 has one bit per index; each level above has one bit per word of
/// the level below that is not zero, up to a level of one word.
#[derive(Debug)]
pub(crate) struct BitTree {
    levels: Vec<Vec<u64>>,
    len: usize,
}

impl BitTree {
    /// An empty set of indices below `len`.
    pub(crate) fn new(len: usize) -> Self {
        let mut levels = Vec::new();
        let mut words = len.div_ceil(64).max(1);
        loop {
            levels.push(vec![0u64; words]);
            if words == 1 {
                break;
            }
            words = words.div_ceil(64);
        }
        Self { levels, len }
    }

    pub(crate) fn contains(&self, index: usize) -> bool {
        index < self.len && self.levels[0][index / 64] & (1 << (index % 64)) != 0
    }

    pub(crate) fn insert(&mut self, index: usize) {
        debug_assert!(index < self.len, "{index} is past {}", self.len);
        let mut at = index;
        for level in &mut self.levels {
            let word = &mut level[at / 64];
            let was_empty = *word == 0;
            *word |= 1 << (at % 64);
            if !was_empty {
                return;
            }
            at /= 64;
        }
    }

    pub(crate) fn remove(&mut self, index: usize) {
        debug_assert!(index < self.len, "{index} is past {}", self.len);
        let mut at = index;
        for level in &mut self.levels {
            let word = &mut level[at / 64];
            *word &= !(1 << (at % 64));
            if *word != 0 {
                return;
            }
            at /= 64;
        }
    }

    /// The lowest member.
    pub(crate) fn first(&self) -> Option<usize> {
        let mut at = 0;
        for level in self.levels.iter().rev() {
            let word = level[at];
            if word == 0 {
                return None;
            }
            at = at * 64 + word.trailing_zeros() as usize;
        }
        Some(at)
    }

    /// Remove every member.
    pub(crate) fn clear(&mut self) {
        for level in &mut self.levels {
            level.fill(0);
        }
    }
}

/// The largest order of an aligned block that starts at `at` and ends at or
/// before `end`.
fn piece_order(at: u32, end: u32, max_order: u32) -> u32 {
    let align = if at == 0 {
        max_order
    } else {
        at.trailing_zeros().min(max_order)
    };
    let room = (end - at).ilog2();
    align.min(room)
}

/// The smallest order whose blocks hold `records` records (at least 1).
pub(crate) const fn order_for(records: u32) -> u32 {
    if records <= 1 {
        0
    } else {
        32 - (records - 1).leading_zeros()
    }
}

/// A buddy system over `capacity` records.
#[derive(Debug)]
pub(crate) struct BuddySpace {
    capacity: u32,
    max_order: u32,
    /// Per order, the free blocks by block index (first record >> order).
    free: Vec<BitTree>,
    free_records: u32,
}

impl BuddySpace {
    /// The whole of `capacity` records free (at most 2^24).
    pub(crate) fn new(capacity: u32) -> Self {
        let mut space = Self::taken(capacity.min(1 << MAX_ORDER));
        space.reset();
        space
    }

    /// Records the space holds.
    pub(crate) const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Records free.
    #[cfg(test)]
    pub(crate) const fn free_records(&self) -> u32 {
        self.free_records
    }

    /// The largest order blocks can have here.
    #[cfg(test)]
    pub(crate) const fn max_order(&self) -> u32 {
        self.max_order
    }

    /// Grow the space to `capacity` records (at most 2^24), keeping every
    /// block taken where it is: the free blocks are freed again into the
    /// larger trees, merging as they go, and so are the new records.
    pub(crate) fn grow(&mut self, capacity: u32) {
        let capacity = capacity.min(1 << MAX_ORDER);
        if capacity <= self.capacity {
            return;
        }
        let old = std::mem::replace(self, Self::taken(capacity));
        for order in 0..=old.max_order {
            let tree = &old.free[order as usize];
            for index in 0..tree.len {
                if tree.contains(index) {
                    self.free_block(index as u32, order);
                }
            }
        }
        self.free_range(old.capacity, capacity - old.capacity);
    }

    /// A space of `capacity` records with none free.
    fn taken(capacity: u32) -> Self {
        let max_order = if capacity == 0 { 0 } else { capacity.ilog2() };
        Self {
            capacity,
            max_order,
            free: (0..=max_order)
                .map(|order| BitTree::new((capacity as usize).div_ceil(1 << order)))
                .collect(),
            free_records: 0,
        }
    }

    /// Make every record free again.
    pub(crate) fn reset(&mut self) {
        for tree in &mut self.free {
            tree.clear();
        }
        self.free_records = 0;
        self.free_range(0, self.capacity);
    }

    /// The first record of a free block of `order`, now taken: the lowest
    /// block of the smallest order that has one, split down to `order`.
    pub(crate) fn alloc(&mut self, order: u32) -> Option<u32> {
        if order > self.max_order {
            return None;
        }
        for found in order..=self.max_order {
            let Some(mut index) = self.free[found as usize].first() else {
                continue;
            };
            self.free[found as usize].remove(index);
            for split in (order..found).rev() {
                index *= 2;
                self.free[split as usize].insert(index + 1);
            }
            self.free_records -= 1 << order;
            return Some((index << order) as u32);
        }
        None
    }

    /// The first record of `len` adjacent free records, now taken, for a
    /// dedicated block when no single block of its order is free: first fit
    /// over the runs of free blocks, larger blocks first. `None` when no run
    /// is long enough.
    ///
    /// A run of `len` free records holds an aligned free block of at least
    /// order `ilog2(len) - 1` (free buddies always merge), so only the runs
    /// around blocks of that order or above are measured: at most about
    /// `2 * capacity >> that order` membership checks.
    pub(crate) fn alloc_run(&mut self, len: u32) -> Option<u32> {
        if len == 0 || len > self.free_records {
            return None;
        }
        let least = len.ilog2().saturating_sub(1).min(self.max_order);
        for order in (least..=self.max_order).rev() {
            for index in 0..self.free[order as usize].len {
                if !self.free[order as usize].contains(index) {
                    continue;
                }
                let block = (index as u32) << order;
                let start = self.run_start(block);
                if self.run_end(block) - start >= len {
                    self.take(start, len);
                    return Some(start);
                }
            }
        }
        None
    }

    /// The order of the free block that starts at `at`, if one does.
    fn free_at(&self, at: u32) -> Option<u32> {
        let align = if at == 0 {
            self.max_order
        } else {
            at.trailing_zeros().min(self.max_order)
        };
        (0..=align).find(|&order| self.free[order as usize].contains((at >> order) as usize))
    }

    /// The order of the free block that ends at `at`, if one does.
    fn free_before(&self, at: u32) -> Option<u32> {
        (0..=at.trailing_zeros().min(self.max_order))
            .find(|&order| self.free[order as usize].contains((at >> order) as usize - 1))
    }

    /// The first record of the run of free blocks that `at` (a free block's
    /// first record) belongs to.
    fn run_start(&self, mut at: u32) -> u32 {
        while at > 0
            && let Some(order) = self.free_before(at)
        {
            at -= 1 << order;
        }
        at
    }

    /// The end of the run of free blocks that the free block at `at` starts.
    fn run_end(&self, mut at: u32) -> u32 {
        while at < self.capacity
            && let Some(order) = self.free_at(at)
        {
            at += 1 << order;
        }
        at
    }

    /// Take `len` records from `first`, the start of a run of free blocks at
    /// least that long; the last block's records past them go back.
    fn take(&mut self, first: u32, len: u32) {
        let end = first + len;
        let mut at = first;
        while at < end {
            let order = self.free_at(at).expect("a run of free blocks");
            self.free[order as usize].remove((at >> order) as usize);
            self.free_records -= 1 << order;
            at += 1 << order;
        }
        if at > end {
            self.free_range(end, at - end);
        }
    }

    /// Give back `len` records from `first`, which were taken by
    /// [`Self::alloc`] or [`Self::alloc_run`] (possibly as part of a larger
    /// block) and not given
    /// back since: they are freed as aligned blocks, each merged with its
    /// buddy while that is free.
    pub(crate) fn free_range(&mut self, first: u32, len: u32) {
        let end = first + len;
        debug_assert!(end <= self.capacity, "{first}+{len} past {}", self.capacity);
        let mut at = first;
        while at < end {
            let order = piece_order(at, end, self.max_order);
            self.free_block(at >> order, order);
            at += 1 << order;
        }
    }

    fn free_block(&mut self, mut index: u32, mut order: u32) {
        self.free_records += 1 << order;
        while order < self.max_order {
            let tree = &mut self.free[order as usize];
            debug_assert!(!tree.contains(index as usize), "a block freed twice");
            let buddy = (index ^ 1) as usize;
            if !tree.contains(buddy) {
                break;
            }
            tree.remove(buddy);
            index /= 2;
            order += 1;
        }
        self.free[order as usize].insert(index as usize);
    }

    /// The largest order with a free block, if any.
    #[cfg(test)]
    pub(crate) fn largest_free_order(&self) -> Option<u32> {
        (0..=self.max_order)
            .rev()
            .find(|&order| self.free[order as usize].first().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bit_tree_finds_its_lowest_member() {
        let mut one = BitTree::new(1);
        one.insert(0);
        assert_eq!(one.first(), Some(0));
        one.remove(0);
        assert_eq!(one.first(), None);
        // Four distinct picks per length.
        for len in [63, 64, 65, 4096, 4097, 300_000] {
            let mut tree = BitTree::new(len);
            assert_eq!(tree.first(), None);
            let picks = [len - 1, len / 2, len / 3, 0];
            for &pick in &picks {
                tree.insert(pick);
                assert!(tree.contains(pick));
            }
            assert_eq!(tree.first(), Some(0), "len {len}");
            tree.remove(0);
            assert_eq!(tree.first(), Some(len / 3), "len {len}");
            tree.remove(len / 3);
            tree.remove(len / 2);
            assert_eq!(tree.first(), Some(len - 1), "len {len}");
            tree.remove(len - 1);
            assert_eq!(tree.first(), None, "len {len}");
        }
    }

    #[test]
    fn orders_hold_their_records() {
        assert_eq!(order_for(0), 0);
        assert_eq!(order_for(1), 0);
        assert_eq!(order_for(2), 1);
        assert_eq!(order_for(3), 2);
        assert_eq!(order_for(4), 2);
        assert_eq!(order_for(5), 3);
        assert_eq!(order_for(1 << 16), 16);
        assert_eq!(order_for((1 << 16) + 1), 17);
    }

    #[test]
    fn equal_blocks_come_out_back_to_back() {
        let mut space = BuddySpace::new(1 << 12);
        for expected in 0..1000 {
            assert_eq!(space.alloc(0), Some(expected));
        }
        assert_eq!(space.free_records(), (1 << 12) - 1000);
    }

    #[test]
    fn a_space_that_is_not_a_power_of_two_is_used_whole() {
        let mut space = BuddySpace::new(12);
        assert_eq!(space.max_order(), 3);
        assert_eq!(space.alloc(3), Some(0));
        assert_eq!(space.alloc(2), Some(8));
        assert_eq!(space.alloc(0), None, "all 12 records taken");
        space.free_range(8, 4);
        space.free_range(0, 8);
        assert_eq!(space.free_records(), 12);
        // [8, 12) never merges with the records past the end.
        assert_eq!(space.alloc(3), Some(0));
        assert_eq!(space.alloc(3), None);
    }

    #[test]
    fn freed_buddies_merge_back_to_the_whole_space() {
        let mut space = BuddySpace::new(1 << 10);
        let mut taken = Vec::new();
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for _ in 0..10_000 {
            if taken.is_empty() || next() % 3 != 0 {
                let order = (next() % 6) as u32;
                if let Some(first) = space.alloc(order) {
                    taken.push((first, 1u32 << order));
                }
            } else {
                let at = (next() % taken.len() as u64) as usize;
                let (first, len) = taken.swap_remove(at);
                space.free_range(first, len);
            }
            let held: u32 = taken.iter().map(|&(_, len)| len).sum();
            assert_eq!(space.free_records() + held, 1 << 10);
        }
        // No two blocks overlap.
        taken.sort_unstable();
        for pair in taken.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:?} overlap");
        }
        for (first, len) in std::mem::take(&mut taken) {
            space.free_range(first, len);
        }
        assert_eq!(space.largest_free_order(), Some(10), "everything merged");
        assert_eq!(space.alloc(10), Some(0));
    }

    #[test]
    fn a_range_frees_as_aligned_pieces() {
        let mut space = BuddySpace::new(1 << 8);
        assert_eq!(space.alloc(8), Some(0));
        // Keep 100 records, give back the 156 past them.
        space.free_range(100, 156);
        assert_eq!(space.free_records(), 156);
        assert_eq!(space.alloc(7), Some(128), "the upper half came back whole");
        space.free_range(128, 128);
        space.free_range(0, 100);
        assert_eq!(space.alloc(8), Some(0));
    }

    #[test]
    fn a_run_of_adjacent_free_blocks_is_taken_first_fit() {
        let mut space = BuddySpace::new(1 << 10);
        assert_eq!(space.alloc(10), Some(0));
        // Records 0 and 600 held: runs [1, 600) and [601, 1024).
        space.free_range(1, 599);
        space.free_range(601, 423);
        assert_eq!(space.alloc(9), None, "no aligned 512 is free");
        assert_eq!(space.alloc_run(600), None, "neither run holds 600");
        assert_eq!(space.alloc_run(500), Some(1));
        assert_eq!(space.free_records(), 522);
        assert_eq!(space.alloc_run(423), Some(601), "the other run, whole");
        assert_eq!(space.alloc_run(100), None, "99 records are left");
        assert_eq!(space.free_records(), 99);
        for (first, len) in [(0, 1), (1, 500), (600, 1), (601, 423)] {
            space.free_range(first, len);
        }
        assert_eq!(space.alloc(10), Some(0), "everything merged");
    }

    /// The space against a plain bitmap of free records.
    fn check(space: &BuddySpace, free: &[bool], what: &str) {
        let count = free.iter().filter(|&&is_free| is_free).count() as u32;
        assert_eq!(space.free_records, count, "{what}: free records");
        let mut covered = vec![false; free.len()];
        for order in 0..=space.max_order {
            let tree = &space.free[order as usize];
            for index in (0..tree.len).filter(|&index| tree.contains(index)) {
                let first = index << order;
                assert!(first + (1 << order) <= free.len(), "{what}: past the end");
                for record in first..first + (1 << order) {
                    assert!(free[record], "{what}: free block over held {record}");
                    assert!(!covered[record], "{what}: overlap at {record}");
                    covered[record] = true;
                }
                if order < space.max_order {
                    assert!(!tree.contains(index ^ 1), "{what}: buddies unmerged");
                }
            }
        }
        assert_eq!(
            covered, free,
            "{what}: the free blocks cover the free records"
        );
    }

    /// Random allocations (some giving a tail back, as dedicated blocks
    /// do), runs and frees (some in two parts) on slabs of many sizes,
    /// powers of two or not: after each, the free blocks are exactly the
    /// free records, merged, and `alloc_run` finds a run exactly when one
    /// exists.
    #[test]
    fn runs_match_a_bitmap_on_any_slab() {
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = move |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let (mut taken, mut refused, mut at_zero, mut at_end) = (0, 0, 0, 0);
        for capacity in [1u32, 2, 3, 6, 7, 64, 100, 777, 1024, 1025, 1536, 5000] {
            for _ in 0..8 {
                let mut space = BuddySpace::new(capacity);
                let mut free = vec![true; capacity as usize];
                let mut held: Vec<(u32, u32)> = Vec::new();
                for step in 0..300 {
                    let what = format!("{capacity} records, step {step}");
                    let got = match below(10) {
                        0..=2 => {
                            let order = below(u64::from(space.max_order) + 2) as u32;
                            space.alloc(order).map(|first| {
                                let size = 1 << order;
                                let keep = if below(2) == 0 {
                                    size
                                } else {
                                    1 + below(u64::from(size)) as u32
                                };
                                if keep < size {
                                    space.free_range(first + keep, size - keep);
                                }
                                (first, keep)
                            })
                        }
                        3..=5 => {
                            let len = 1 + below(u64::from(capacity) + 2) as u32;
                            let fits = free
                                .split(|&is_free| !is_free)
                                .any(|run| run.len() >= len as usize);
                            let got = space.alloc_run(len);
                            assert_eq!(got.is_some(), fits, "{what}: a run of {len}");
                            match got {
                                Some(first) => {
                                    taken += 1;
                                    at_zero += u32::from(first == 0);
                                    at_end += u32::from(first + len == capacity);
                                }
                                None => refused += 1,
                            }
                            got.map(|first| (first, len))
                        }
                        _ => {
                            if !held.is_empty() {
                                let at = below(held.len() as u64) as usize;
                                let (first, len) = held.swap_remove(at);
                                if len > 1 && below(3) == 0 {
                                    let cut = 1 + below(u64::from(len) - 1) as u32;
                                    space.free_range(first + cut, len - cut);
                                    space.free_range(first, cut);
                                } else {
                                    space.free_range(first, len);
                                }
                                free[first as usize..(first + len) as usize].fill(true);
                            }
                            None
                        }
                    };
                    if let Some((first, len)) = got {
                        let span = &mut free[first as usize..(first + len) as usize];
                        assert!(
                            span.iter().all(|&is_free| is_free),
                            "{what}: handed out held"
                        );
                        span.fill(false);
                        held.push((first, len));
                    }
                    check(&space, &free, &what);
                }
            }
        }
        assert!(
            taken > 500 && refused > 500 && at_zero > 10 && at_end > 10,
            "{taken} taken, {refused} refused, {at_zero} at 0, {at_end} at the end"
        );
    }

    #[test]
    fn the_largest_address_stays_below_two_to_the_24() {
        let mut space = BuddySpace::new(u32::MAX);
        assert_eq!(space.capacity(), 1 << 24);
        assert_eq!(space.alloc(MAX_ORDER), Some(0));
        assert_eq!(space.alloc(0), None);
    }

    #[test]
    fn a_grown_space_keeps_its_blocks_and_merges_the_new_records() {
        let mut space = BuddySpace::new(48);
        let a = space.alloc(4).expect("16 records");
        let b = space.alloc(3).expect("8 records");
        let c = space.alloc(0).expect("1 record");
        let free = space.free_records();
        space.grow(256);
        assert_eq!(space.capacity(), 256);
        assert_eq!(space.free_records(), free + 208, "the new records are free");
        // Nothing taken is handed out again, and the new space serves a
        // block no order of the old one could.
        let big = space.alloc(7).expect("128 records past the old end");
        assert!(big >= 48, "{big}");
        let mut taken = vec![(a, 16), (b, 8), (c, 1), (big, 128)];
        while let Some(first) = space.alloc(0) {
            taken.push((first, 1));
        }
        taken.sort_unstable();
        for pair in taken.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:?} overlap");
        }
        assert_eq!(
            taken.iter().map(|t| t.1).sum::<u32>(),
            256,
            "every record once"
        );
    }
}
