//! The glyph heap's allocator: blocks of whole 16-byte units, taken from
//! the front of the heap in order.
//!
//! A block is 16-byte aligned and a whole number of units long, so no two
//! glyphs share a word of the heap (the shader reads one `u32` word per
//! texel). Nothing is freed yet: a block lives as long as the device.
//! Trimming, which frees the blocks no window shows, brings free lists
//! and the reuse of a freed block once the submissions that may read it
//! are done.

/// A block's alignment and size unit, in bytes.
pub(crate) const UNIT: u32 = 16;

/// The heap's blocks.
#[derive(Debug)]
pub(crate) struct HeapAlloc {
    /// Bytes the heap holds, a whole number of units.
    capacity: u32,
    /// The first byte no block holds.
    next: u32,
}

impl HeapAlloc {
    /// An allocator over `capacity` bytes, rounded down to whole units.
    pub(crate) const fn new(capacity: u32) -> Self {
        Self {
            capacity: capacity & !(UNIT - 1),
            next: 0,
        }
    }

    /// Bytes the heap holds.
    pub(crate) const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Bytes the blocks handed out hold.
    pub(crate) const fn used(&self) -> u32 {
        self.next
    }

    /// The bytes a block of `bytes` takes: `bytes` rounded up to whole
    /// units, or `None` past `u32`.
    pub(crate) const fn block_bytes(bytes: u32) -> Option<u32> {
        match bytes.checked_add(UNIT - 1) {
            Some(rounded) => Some(rounded & !(UNIT - 1)),
            None => None,
        }
    }

    /// Whether a block of `bytes` could fit in the heap when it is empty.
    pub(crate) const fn could_hold(&self, bytes: u32) -> bool {
        match Self::block_bytes(bytes) {
            Some(block) => block <= self.capacity,
            None => false,
        }
    }

    /// A block of at least `bytes` bytes (at least one unit): its offset,
    /// or `None` when the heap has no room left for it.
    pub(crate) fn alloc(&mut self, bytes: u32) -> Option<u32> {
        let block = Self::block_bytes(bytes.max(1))?;
        let end = self.next.checked_add(block)?;
        if end > self.capacity {
            return None;
        }
        let at = self.next;
        self.next = end;
        Some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_aligned_disjoint_and_whole_units() {
        let mut heap = HeapAlloc::new(100);
        assert_eq!(heap.capacity(), 96, "rounded down to whole units");
        let a = heap.alloc(1).expect("room");
        let b = heap.alloc(17).expect("room");
        let c = heap.alloc(16).expect("room");
        assert_eq!((a, b, c), (0, 16, 48));
        assert!([a, b, c].iter().all(|at| at % UNIT == 0));
        assert_eq!(heap.used(), 64);
        assert_eq!(heap.alloc(33), None, "48 bytes left in 32 free");
        assert_eq!(heap.alloc(32), Some(64), "an exact fit");
        assert_eq!(heap.alloc(1), None, "full");
        assert_eq!(heap.used(), 96);
    }

    #[test]
    fn sizes_round_up_and_never_wrap() {
        assert_eq!(HeapAlloc::block_bytes(0), Some(0));
        assert_eq!(HeapAlloc::block_bytes(15), Some(16));
        assert_eq!(HeapAlloc::block_bytes(16), Some(16));
        assert_eq!(HeapAlloc::block_bytes(u32::MAX), None);
        let mut heap = HeapAlloc::new(64);
        assert!(heap.could_hold(64) && !heap.could_hold(65));
        assert_eq!(heap.alloc(u32::MAX), None);
        assert_eq!(heap.alloc(0), Some(0), "an empty block still takes a unit");
        assert_eq!(heap.used(), 16);
    }
}
