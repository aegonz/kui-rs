//! Blocks of a kind's slab.
//!
//! The first allocator: each segment gets one fixed block at the bump pointer,
//! sized to its first write. A rewrite that fits is copied in place; one
//! that does not takes a new block and abandons the old one (counted).
//! Size classes, frees and the budget come with the full store.

/// The most records a kind's slab addresses. Record indices stay below
/// 2^24, so bits 24 to 31 of a draw's first instance never carry a record
/// index. Bit 31 is kept free for ring-retained scroll containers: each of
/// their draws will name one of the container's two wrap rows there, and
/// `fetch_index` (shaders/common.wgsl) will mask it off.
pub(crate) const MAX_RECORDS: u32 = 1 << 24;

/// A bump allocator over a slab of `capacity` records.
#[derive(Debug)]
pub(crate) struct Blocks {
    next: u32,
    capacity: u32,
}

impl Blocks {
    /// A slab of `capacity` records, at most [`MAX_RECORDS`].
    pub(crate) const fn new(capacity: u32) -> Self {
        let capacity = if capacity > MAX_RECORDS {
            MAX_RECORDS
        } else {
            capacity
        };
        Self { next: 0, capacity }
    }

    /// The first record of a new block of `count` records, or `None` when
    /// the slab is full.
    pub(crate) fn alloc(&mut self, count: u32) -> Option<u32> {
        let end = self.next.checked_add(count)?;
        (end <= self.capacity).then(|| std::mem::replace(&mut self.next, end))
    }

    /// Forget every block: a FULL delta rebuilds the slab from the start.
    pub(crate) fn reset(&mut self) {
        self.next = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_bump_until_the_slab_is_full() {
        let mut blocks = Blocks::new(10);
        assert_eq!(blocks.alloc(4), Some(0));
        assert_eq!(blocks.alloc(6), Some(4));
        assert_eq!(blocks.alloc(1), None, "at capacity");
        blocks.reset();
        assert_eq!(blocks.alloc(10), Some(0));
        assert_eq!(blocks.alloc(u32::MAX), None, "no overflow");
    }

    #[test]
    fn record_indices_leave_the_instance_base_top_bits_free() {
        let mut blocks = Blocks::new(u32::MAX);
        assert_eq!(blocks.alloc(MAX_RECORDS - 1), Some(0));
        assert_eq!(blocks.alloc(1), Some(MAX_RECORDS - 1));
        assert_eq!(blocks.alloc(1), None, "no record index reaches 2^24");
    }
}
