//! Byte-range slot allocator over a single linear buffer.
//!
//! Used by the per-pipeline boundary vertex/index buffers to give each
//! cached `RepaintBoundary` a stable byte range that survives across
//! frames. The allocator is intentionally simple:
//!
//! - Best-fit allocation over a sorted free list.
//! - Adjacent free ranges are merged on `free`.
//! - `grow` extends the managed capacity without invalidating existing
//!   allocations.
//! - `clear` returns every byte to the free list (used when the
//!   underlying buffer is replaced wholesale).
//!
//! Operations are O(N) over the number of free ranges. In practice the
//! number of free ranges is bounded by the number of live boundary
//! allocations, which is the on-screen `RepaintBoundary` count — well
//! under a thousand on the heaviest realistic scenes. A more elaborate
//! structure (BTreeMap keyed by start, or twin trees keyed by start +
//! size) is a later optimization if profiling shows the linear scan
//! costs more than the bandwidth savings it enables.

/// Half-open byte range `[start, end)` within the managed buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SlotRange {
    pub(super) start: usize,
    pub(super) end: usize,
}

impl SlotRange {
    /// The range that holds nothing: what an allocation of no bytes
    /// returns, and what freeing does nothing with.
    pub(super) const EMPTY: Self = Self::new(0, 0);

    pub(super) const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub(super) const fn len(self) -> usize {
        self.end - self.start
    }

    pub(super) const fn is_empty(self) -> bool {
        self.end == self.start
    }
}

#[derive(Default, Debug)]
pub(super) struct SlotAllocator {
    capacity: usize,
    /// Free ranges sorted by `start`; invariant: pairwise non-adjacent
    /// and non-overlapping. Any abutting ranges are merged on `free`.
    free_ranges: Vec<SlotRange>,
    /// Sum of allocated byte lengths. `capacity - allocated == sum of
    /// free range lengths` by construction.
    allocated: usize,
}

impl SlotAllocator {
    /// Create an allocator with the given initial capacity. All of
    /// `[0, capacity)` is initially free.
    pub(super) fn new(capacity: usize) -> Self {
        let free_ranges = if capacity == 0 {
            Vec::new()
        } else {
            vec![SlotRange::new(0, capacity)]
        };
        Self {
            capacity,
            free_ranges,
            allocated: 0,
        }
    }

    /// Total managed byte capacity. Currently used only by tests; the
    /// production code resets capacity wholesale on grow rather than
    /// querying it.
    #[cfg(test)]
    pub(super) const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Sum of currently-allocated byte lengths.
    #[cfg(test)]
    pub(super) const fn allocated(&self) -> usize {
        self.allocated
    }

    /// Bytes available across all free ranges. May be greater than the
    /// largest single allocation possible if the free list is
    /// fragmented.
    #[cfg(test)]
    pub(super) const fn free_bytes(&self) -> usize {
        self.capacity - self.allocated
    }

    /// Allocate a contiguous range of `size` bytes from the smallest
    /// free range that can hold it (best-fit). Returns `None` if no
    /// single free range is large enough. A `size == 0` allocation is
    /// always satisfied with a degenerate range at offset 0 but does
    /// not consume capacity.
    pub(super) fn allocate(&mut self, size: usize) -> Option<SlotRange> {
        if size == 0 {
            return Some(SlotRange::new(0, 0));
        }
        // Best-fit: smallest free range whose length is >= size.
        let mut best_index: Option<usize> = None;
        let mut best_len = usize::MAX;
        for (index, range) in self.free_ranges.iter().enumerate() {
            let len = range.len();
            if len >= size && len < best_len {
                best_index = Some(index);
                best_len = len;
                if len == size {
                    break;
                }
            }
        }
        let index = best_index?;
        let chosen = self.free_ranges[index];
        let allocated = SlotRange::new(chosen.start, chosen.start + size);
        if chosen.len() == size {
            self.free_ranges.remove(index);
        } else {
            self.free_ranges[index] = SlotRange::new(chosen.start + size, chosen.end);
        }
        self.allocated += size;
        Some(allocated)
    }

    /// Return `range` to the free list, merging with any adjacent free
    /// ranges so the invariant (pairwise non-adjacent / non-overlapping)
    /// is preserved. A `range` of length zero is a no-op.
    ///
    /// Panics in debug builds if `range` is not currently allocated
    /// (i.e. overlaps an existing free range or extends beyond the
    /// managed capacity).
    pub(super) fn free(&mut self, range: SlotRange) {
        if range.is_empty() {
            return;
        }
        debug_assert!(
            range.end <= self.capacity,
            "freed range extends beyond capacity"
        );
        debug_assert!(
            self.free_ranges
                .iter()
                .all(|free| free.end <= range.start || free.start >= range.end),
            "freed range overlaps an existing free range",
        );

        // Find insertion index where free_ranges[idx].start >= range.end
        // (i.e. the first range strictly after `range`).
        let insert_at = self
            .free_ranges
            .iter()
            .position(|free| free.start >= range.end)
            .unwrap_or(self.free_ranges.len());

        let mut new_range = range;

        // Merge with previous range if it abuts `range.start`.
        if insert_at > 0 {
            let prev = self.free_ranges[insert_at - 1];
            if prev.end == new_range.start {
                new_range = SlotRange::new(prev.start, new_range.end);
                self.free_ranges.remove(insert_at - 1);
                self.allocated -= range.len();
                // After removal, indices shift down by one; merge with
                // the next range as well if it abuts.
                let next_idx = insert_at - 1;
                if next_idx < self.free_ranges.len()
                    && self.free_ranges[next_idx].start == new_range.end
                {
                    new_range = SlotRange::new(new_range.start, self.free_ranges[next_idx].end);
                    self.free_ranges.remove(next_idx);
                }
                self.free_ranges.insert(next_idx, new_range);
                return;
            }
        }

        // No merge with previous; try merge with next.
        if insert_at < self.free_ranges.len() && self.free_ranges[insert_at].start == new_range.end
        {
            new_range = SlotRange::new(new_range.start, self.free_ranges[insert_at].end);
            self.free_ranges[insert_at] = new_range;
            self.allocated -= range.len();
            return;
        }

        // No merge possible — insert as a new free range.
        self.free_ranges.insert(insert_at, new_range);
        self.allocated -= range.len();
    }

    /// Extend the managed capacity to `new_capacity`. The new bytes
    /// `[old_capacity, new_capacity)` are added to the free list,
    /// merging with the tail free range if one exists at the end.
    /// Existing allocations stay valid. Shrinking is not supported and
    /// panics in debug builds.
    ///
    /// Production growth path (audit E8): `BoundaryBufferSet`'s
    /// `try_grow_*` copies the old buffer contents into the
    /// replacement at unchanged offsets and then grows the allocator
    /// in place, so live slots survive.
    pub(super) fn grow(&mut self, new_capacity: usize) {
        debug_assert!(
            new_capacity >= self.capacity,
            "grow cannot shrink the allocator"
        );
        if new_capacity == self.capacity {
            return;
        }
        let added = SlotRange::new(self.capacity, new_capacity);
        if let Some(last) = self.free_ranges.last_mut()
            && last.end == self.capacity
        {
            last.end = new_capacity;
        } else {
            self.free_ranges.push(added);
        }
        self.capacity = new_capacity;
    }

    /// Drop every allocation and return all bytes to a single free
    /// range covering `[0, capacity)`. Used when the underlying buffer
    /// is replaced wholesale (e.g. viewport change invalidates all
    /// cached vertex data).
    pub(super) fn clear(&mut self) {
        self.allocated = 0;
        self.free_ranges.clear();
        if self.capacity > 0 {
            self.free_ranges.push(SlotRange::new(0, self.capacity));
        }
    }

    /// Largest single allocation that can currently be satisfied
    /// without `grow`. Returns 0 when the allocator is fully exhausted
    /// or fully fragmented to zero-byte gaps.
    #[cfg(test)]
    pub(super) fn largest_free(&self) -> usize {
        self.free_ranges
            .iter()
            .map(|range| range.len())
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_allocator_reports_full_capacity_free() {
        let alloc = SlotAllocator::new(1024);
        assert_eq!(alloc.capacity(), 1024);
        assert_eq!(alloc.allocated(), 0);
        assert_eq!(alloc.free_bytes(), 1024);
        assert_eq!(alloc.largest_free(), 1024);
    }

    #[test]
    fn allocate_returns_offset_zero_for_first_alloc() {
        let mut alloc = SlotAllocator::new(1024);
        let r = alloc.allocate(64).expect("must succeed");
        assert_eq!(r, SlotRange::new(0, 64));
        assert_eq!(alloc.allocated(), 64);
        assert_eq!(alloc.free_bytes(), 960);
    }

    #[test]
    fn allocate_consecutive_packs_tightly() {
        let mut alloc = SlotAllocator::new(1024);
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(200).unwrap();
        let c = alloc.allocate(50).unwrap();
        assert_eq!(a, SlotRange::new(0, 100));
        assert_eq!(b, SlotRange::new(100, 300));
        assert_eq!(c, SlotRange::new(300, 350));
        assert_eq!(alloc.allocated(), 350);
    }

    #[test]
    fn allocate_too_large_returns_none() {
        let mut alloc = SlotAllocator::new(100);
        assert!(alloc.allocate(101).is_none());
        assert_eq!(alloc.allocated(), 0, "failed alloc must not consume bytes");
    }

    #[test]
    fn allocate_zero_returns_degenerate_range_without_consuming() {
        let mut alloc = SlotAllocator::new(1024);
        let r = alloc.allocate(0).unwrap();
        assert!(r.is_empty());
        assert_eq!(alloc.allocated(), 0);
        assert_eq!(alloc.free_bytes(), 1024);
    }

    #[test]
    fn free_returns_bytes_to_free_list() {
        let mut alloc = SlotAllocator::new(1024);
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(200).unwrap();
        alloc.free(a);
        assert_eq!(alloc.allocated(), 200);
        assert_eq!(alloc.free_bytes(), 824);
        // The freed slot is reusable.
        let reused = alloc.allocate(100).unwrap();
        assert_eq!(reused, SlotRange::new(0, 100));
        let _ = b;
    }

    #[test]
    fn free_merges_with_previous_adjacent_range() {
        let mut alloc = SlotAllocator::new(1024);
        // Allocate four blocks back-to-back.
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(100).unwrap();
        let c = alloc.allocate(100).unwrap();
        let _d = alloc.allocate(100).unwrap();
        alloc.free(a);
        alloc.free(b);
        // Now `[0, 200)` and `[300, 400)` are free; allocate 200 should
        // succeed in the merged front range.
        let merged = alloc.allocate(200).unwrap();
        assert_eq!(merged, SlotRange::new(0, 200));
        let _ = c;
    }

    #[test]
    fn free_merges_with_next_adjacent_range() {
        let mut alloc = SlotAllocator::new(1024);
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(100).unwrap();
        let _c = alloc.allocate(100).unwrap();
        // Free in reverse order; b is freed first, then a should merge
        // both into a single 200-byte range.
        alloc.free(b);
        alloc.free(a);
        let merged = alloc.allocate(200).unwrap();
        assert_eq!(merged, SlotRange::new(0, 200));
    }

    #[test]
    fn free_merges_both_sides_into_one_range() {
        let mut alloc = SlotAllocator::new(1024);
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(100).unwrap();
        let c = alloc.allocate(100).unwrap();
        // Free a + c first so b is sandwiched between two free regions.
        alloc.free(a);
        alloc.free(c);
        alloc.free(b);
        // The whole [0, 300) range should now be reclaimable in one alloc.
        let merged = alloc.allocate(300).unwrap();
        assert_eq!(merged, SlotRange::new(0, 300));
    }

    #[test]
    fn allocate_best_fit_picks_smallest_sufficient_range() {
        let mut alloc = SlotAllocator::new(1024);
        // Create three free ranges of sizes 100, 50, 200 by allocating
        // and freeing strategically.
        let a = alloc.allocate(100).unwrap();
        let b = alloc.allocate(50).unwrap();
        let c = alloc.allocate(200).unwrap();
        let _gap_after = alloc.allocate(10).unwrap(); // keeps c-end and free list separated
        alloc.free(a);
        alloc.free(b);
        alloc.free(c);
        // Free ranges are now: [0, 100) [100, 150) [150, 350) — wait,
        // freeing adjacent slots merges them. We'd just get one big
        // range. Instead, allocate non-adjacent gaps.
        // Reset and try a different layout that avoids merging.
        let mut alloc = SlotAllocator::new(1024);
        let pad1 = alloc.allocate(1).unwrap();
        let big = alloc.allocate(200).unwrap();
        let pad2 = alloc.allocate(1).unwrap();
        let medium = alloc.allocate(100).unwrap();
        let pad3 = alloc.allocate(1).unwrap();
        let small = alloc.allocate(50).unwrap();
        let _tail = alloc.allocate(1).unwrap();
        // Free the three non-adjacent payload slots; pads keep them
        // unmerged.
        alloc.free(big);
        alloc.free(medium);
        alloc.free(small);
        // Asking for 50 bytes should pick the 50-slot, not the 100 or 200.
        let r = alloc.allocate(50).unwrap();
        assert_eq!(r.len(), 50);
        assert_eq!(r.start, small.start);
        let _ = (pad1, pad2, pad3);
    }

    #[test]
    fn grow_extends_capacity_and_appends_free_range() {
        let mut alloc = SlotAllocator::new(100);
        let _ = alloc.allocate(80);
        alloc.grow(300);
        assert_eq!(alloc.capacity(), 300);
        assert_eq!(alloc.free_bytes(), 220);
        // The new bytes are immediately allocatable.
        let r = alloc.allocate(200).unwrap();
        assert_eq!(r.len(), 200);
        assert!(r.start >= 80, "new alloc must come from grown region");
    }

    #[test]
    fn grow_merges_with_tail_free_range() {
        let mut alloc = SlotAllocator::new(100);
        // Whole capacity is initially free as one range.
        alloc.grow(200);
        // Should still be exactly one free range, not two.
        assert_eq!(alloc.free_ranges.len(), 1);
        assert_eq!(alloc.free_ranges[0], SlotRange::new(0, 200));
    }

    #[test]
    fn clear_returns_everything_to_a_single_free_range() {
        let mut alloc = SlotAllocator::new(1024);
        let _ = alloc.allocate(100);
        let _ = alloc.allocate(200);
        let _ = alloc.allocate(50);
        alloc.clear();
        assert_eq!(alloc.allocated(), 0);
        assert_eq!(alloc.free_bytes(), 1024);
        assert_eq!(alloc.largest_free(), 1024);
        let r = alloc.allocate(1024).unwrap();
        assert_eq!(r, SlotRange::new(0, 1024));
    }

    #[test]
    fn largest_free_tracks_biggest_contiguous_range() {
        let mut alloc = SlotAllocator::new(1024);
        let pad1 = alloc.allocate(1).unwrap();
        let big = alloc.allocate(500).unwrap();
        let pad2 = alloc.allocate(1).unwrap();
        let medium = alloc.allocate(100).unwrap();
        let _tail = alloc.allocate(100).unwrap();
        alloc.free(big);
        alloc.free(medium);
        // Largest contiguous free range is the 500-slot.
        assert_eq!(alloc.largest_free(), 500);
        let _ = (pad1, pad2);
    }

    #[test]
    fn fragmented_allocator_rejects_alloc_larger_than_any_range() {
        let mut alloc = SlotAllocator::new(1024);
        // Lay out: pad1 | gap (200) | pad2 | gap2 (200) | pad3 | tail-fill.
        // Then free `gap` and `gap2` to leave two 200-byte free islands
        // sandwiched between unfreed pads.
        let pad1 = alloc.allocate(1).unwrap();
        let gap = alloc.allocate(200).unwrap();
        let pad2 = alloc.allocate(1).unwrap();
        let gap2 = alloc.allocate(200).unwrap();
        let pad3 = alloc.allocate(1).unwrap();
        let _tail = alloc.allocate(alloc.free_bytes()).unwrap();
        alloc.free(gap);
        alloc.free(gap2);
        // Now the free list holds exactly two 200-byte ranges. Largest
        // single allocation is 200; asking for 400 must fail.
        assert_eq!(alloc.largest_free(), 200);
        assert_eq!(alloc.free_bytes(), 400);
        assert!(
            alloc.allocate(400).is_none(),
            "fragmented free space must not satisfy a contiguous alloc"
        );
        // Two 200-byte allocations succeed.
        assert!(alloc.allocate(200).is_some());
        assert!(alloc.allocate(200).is_some());
        let _ = (pad1, pad2, pad3);
    }

    #[test]
    fn free_zero_size_range_is_noop() {
        let mut alloc = SlotAllocator::new(1024);
        let _ = alloc.allocate(100);
        let before_alloc = alloc.allocated();
        let before_free = alloc.free_ranges.clone();
        alloc.free(SlotRange::new(50, 50));
        assert_eq!(alloc.allocated(), before_alloc);
        assert_eq!(alloc.free_ranges, before_free);
    }

    #[test]
    fn invariant_free_list_stays_sorted_after_random_ops() {
        let mut alloc = SlotAllocator::new(1024);
        let mut live = Vec::new();
        for size in [16, 32, 64, 128, 256, 8, 4, 16, 64] {
            if let Some(r) = alloc.allocate(size) {
                live.push(r);
            }
        }
        // Free every other allocation.
        for (i, r) in live.iter().enumerate() {
            if i % 2 == 0 {
                alloc.free(*r);
            }
        }
        // Free list must be sorted by start and pairwise non-adjacent.
        for window in alloc.free_ranges.windows(2) {
            assert!(window[0].end <= window[1].start, "must be sorted");
            assert!(
                window[0].end < window[1].start,
                "must be non-adjacent (else should have been merged)"
            );
        }
        // Allocated bookkeeping should equal sum-of-live-allocations'
        // lengths.
        let live_total: usize = live
            .iter()
            .enumerate()
            .filter_map(|(i, r)| (i % 2 != 0).then_some(r.len()))
            .sum();
        assert_eq!(alloc.allocated(), live_total);
        // Capacity - allocated must equal sum of free range lengths.
        let free_total: usize = alloc.free_ranges.iter().map(|r| r.len()).sum();
        assert_eq!(alloc.capacity() - alloc.allocated(), free_total);
    }
}
