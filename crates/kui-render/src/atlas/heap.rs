//! The glyph heap's allocator: a safe two-level segregated fit (TLSF)
//! allocator over 16-byte aligned byte ranges of GPU memory.
//!
//! A block is 16-byte aligned and a whole number of [`UNIT`]s long, so no
//! two glyphs share a word of the heap (the shader reads one `u32` word
//! per texel). Because the heap itself is GPU memory, all block headers
//! and boundary tags live in a compact CPU-side arena ([`Block`]):
//!
//! - **O(1) segregated free lists.** Block sizes are expressed in 16-byte
//!   units (`u = bytes / 16`, up to `2^28 - 1`). First-level classes cover
//!   powers of two, each subdivided into 16 linear second-level bins
//!   (`SL_BITS = 4`). Blocks up to 31 units (496 bytes — most 1x and 2x
//!   UI glyphs) have exact 1-unit bins with zero rounding overshoot. Both
//!   `alloc` and `free` find or update bins in O(1) via `leading_zeros`
//!   and `trailing_zeros` over a `u32` first-level bitmap and per-level
//!   `u16` second-level bitmaps.
//! - **Immediate neighbour coalescing.** Each block carries `prev_phys`
//!   and `next_phys` links to its physically adjacent blocks in the heap.
//!   [`HeapAlloc::free`] immediately merges with either or both free
//!   neighbours so no two adjacent free blocks ever exist.
//! - **Tombstone-free offset lookup.** [`OffsetMap`] maps allocated byte
//!   offsets back to CPU block indices with open addressing and backward-
//!   shift deletion (Knuth Algorithm R), so long alloc/free soaks neither
//!   accumulate tombstones nor allocate once grown to peak live blocks.

/// A block's alignment and size unit, in bytes.
pub(crate) const UNIT: u32 = 16;

/// `UNIT.trailing_zeros()`: bytes to 16-byte units shift.
const UNIT_SHIFT: u32 = 4;

/// Maximum addressable units in a `u32` byte heap (`!(UNIT - 1) >> UNIT_SHIFT`).
const MAX_UNITS: u32 = !(UNIT - 1) >> UNIT_SHIFT;

/// Second-level subdivision exponent (`1 << 4 = 16` linear sub-bins per level).
const SL_BITS: u32 = 4;

/// Second-level sub-bins per first-level class.
const SL_COUNT: usize = 1 << SL_BITS;

/// First-level classes:
/// - `fl = 0`: exact 1-unit bins for `units in 1..16` (16..240 B)
/// - `fl = 1`: exact 1-unit bins for `units in 16..32` (256..496 B)
/// - `fl = 2..25`: `msb in 5..28` (`units in 32..2^28`, 512 B .. 4 GiB)
const FL_COUNT: usize = 25;

/// Sentinel for "no block" / "empty free list" / "empty map slot".
const NONE: u32 = u32::MAX;

/// High bit of [`Block::units_and_flag`] marking a free block in TLSF bins.
/// Valid unit counts are at most [`MAX_UNITS`] (`< 2^28`), so bit 31 is free.
const FREE_BIT: u32 = 1 << 31;

/// Mask extracting the unit count from [`Block::units_and_flag`].
const UNITS_MASK: u32 = !FREE_BIT;

/// Bounded scan of the exact (unrounded) sub-bin when the O(1) rounded
/// TLSF lookup finds no larger block (near-full / exact-capacity edge).
const EXACT_BIN_SCAN: usize = 16;

/// Map a block size in 16-byte `units` (`1..=MAX_UNITS`) to its TLSF bin
/// `(fl, sl)` for insertion.
#[inline]
const fn mapping_insert(units: u32) -> (usize, usize) {
    if units < SL_COUNT as u32 {
        (0, units as usize)
    } else {
        let msb = units.ilog2();
        let fl = (msb - (SL_BITS - 1)) as usize;
        let sl = ((units >> (msb - SL_BITS)) ^ (SL_COUNT as u32)) as usize;
        (fl, sl)
    }
}

/// CPU-side boundary tag and free-list node for one contiguous heap block.
#[derive(Debug, Clone, Copy)]
struct Block {
    /// Byte offset in the GPU heap (multiple of [`UNIT`]).
    offset: u32,
    /// `0` when this node is recycled on `free_node_head`; otherwise unit
    /// count (`1..=MAX_UNITS`) OR'd with [`FREE_BIT`] if currently free.
    units_and_flag: u32,
    /// Physically preceding block index in `blocks`, or [`NONE`] at offset 0.
    prev_phys: u32,
    /// Physically following block index in `blocks`, or [`NONE`] at heap end.
    next_phys: u32,
    /// Previous block in the TLSF bin doubly-linked list (valid when free).
    prev_free: u32,
    /// Next block in the TLSF bin doubly-linked list (valid when free), or
    /// next recycled node on `free_node_head` when `units_and_flag == 0`.
    next_free: u32,
}

const _: () = assert!(size_of::<Block>() == 24, "a block header is 24 bytes");

impl Block {
    #[inline]
    const fn units(self) -> u32 {
        self.units_and_flag & UNITS_MASK
    }

    #[inline]
    const fn is_free(self) -> bool {
        (self.units_and_flag & FREE_BIT) != 0
    }

    #[inline]
    const fn is_recycled(self) -> bool {
        self.units_and_flag == 0
    }

    #[inline]
    fn set_used(&mut self, units: u32) {
        debug_assert!((1..=MAX_UNITS).contains(&units));
        self.units_and_flag = units;
    }

    #[inline]
    fn set_free(&mut self, units: u32) {
        debug_assert!((1..=MAX_UNITS).contains(&units));
        self.units_and_flag = units | FREE_BIT;
    }
}

/// Flat open-addressed `offset -> block_id` map with backward-shift deletion.
///
/// Every valid heap offset is 16-byte aligned (`offset & 15 == 0`), so
/// [`NONE`] (`u32::MAX`) can never be a valid key and serves as the empty-slot
/// sentinel with zero tombstones.
#[derive(Debug, Default)]
struct OffsetMap {
    /// `(offset, block_id)` pairs; length is 0 or a power of two.
    slots: Vec<(u32, u32)>,
    len: usize,
}

impl OffsetMap {
    #[inline]
    const fn hash(offset: u32) -> usize {
        ((offset >> UNIT_SHIFT).wrapping_mul(0x9e37_79b9)) as usize
    }

    #[inline]
    fn insert(&mut self, offset: u32, block_id: u32) {
        debug_assert_ne!(offset, NONE);
        debug_assert_eq!(offset & (UNIT - 1), 0);
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut idx = Self::hash(offset) & mask;
        loop {
            let slot = &mut self.slots[idx];
            if slot.0 == NONE {
                *slot = (offset, block_id);
                self.len += 1;
                return;
            }
            if slot.0 == offset {
                slot.1 = block_id;
                return;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    fn remove(&mut self, offset: u32) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut idx = Self::hash(offset) & mask;
        loop {
            let (k, v) = self.slots[idx];
            if k == NONE {
                return None;
            }
            if k == offset {
                self.len -= 1;
                // Knuth Algorithm R backward-shift deletion: pull back any
                // displaced entries in the same probe cluster whose ideal slot
                // precedes or equals `hole` cyclically.
                let mut hole = idx;
                let mut cur = (hole + 1) & mask;
                loop {
                    let (ck, cv) = self.slots[cur];
                    if ck == NONE {
                        self.slots[hole] = (NONE, 0);
                        break;
                    }
                    let ideal = Self::hash(ck) & mask;
                    let dist_cur = cur.wrapping_sub(ideal) & mask;
                    let dist_hole = cur.wrapping_sub(hole) & mask;
                    if dist_cur >= dist_hole {
                        self.slots[hole] = (ck, cv);
                        hole = cur;
                    }
                    cur = (cur + 1) & mask;
                }
                return Some(v);
            }
            idx = (idx + 1) & mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mut new_slots = vec![(NONE, 0); new_cap];
        let mask = new_cap - 1;
        for &(k, v) in &self.slots {
            if k == NONE {
                continue;
            }
            let mut idx = Self::hash(k) & mask;
            while new_slots[idx].0 != NONE {
                idx = (idx + 1) & mask;
            }
            new_slots[idx] = (k, v);
        }
        self.slots = new_slots;
    }

    #[cfg(test)]
    fn get(&self, offset: u32) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut idx = Self::hash(offset) & mask;
        loop {
            let (k, v) = self.slots[idx];
            if k == NONE {
                return None;
            }
            if k == offset {
                return Some(v);
            }
            idx = (idx + 1) & mask;
        }
    }
}

/// The heap's TLSF allocator.
#[derive(Debug)]
pub(crate) struct HeapAlloc {
    /// Bytes the heap holds, a whole number of [`UNIT`]s.
    capacity: u32,
    /// Units (`16` bytes each) currently held by live blocks.
    used_units: u32,
    /// Number of currently allocated blocks.
    live_blocks: u32,
    /// Number of currently free blocks in the TLSF bins.
    free_blocks: u32,
    /// Bit `fl` is set iff `sl_bitmap[fl] != 0`.
    fl_bitmap: u32,
    /// Bit `sl` of `sl_bitmap[fl]` is set iff `heads[fl][sl] != NONE`.
    sl_bitmap: [u16; FL_COUNT],
    /// Head block index of each `(fl, sl)` segregated free list.
    heads: [[u32; SL_COUNT]; FL_COUNT],
    /// CPU-side block metadata arena.
    blocks: Vec<Block>,
    /// Head of the intrusive recycled-node stack inside `blocks`.
    free_node_head: u32,
    /// First block in physical offset order (offset 0), or [`NONE`] when empty.
    #[cfg(test)]
    first_phys: u32,
    /// Allocated byte offset -> block index in `blocks`.
    offset_map: OffsetMap,
}

impl HeapAlloc {
    /// An allocator over `capacity` bytes, rounded down to whole [`UNIT`]s.
    pub(crate) fn new(capacity: u32) -> Self {
        let capacity = capacity & !(UNIT - 1);
        let total_units = capacity >> UNIT_SHIFT;
        let mut alloc = Self {
            capacity,
            used_units: 0,
            live_blocks: 0,
            free_blocks: 0,
            fl_bitmap: 0,
            sl_bitmap: [0; FL_COUNT],
            heads: [[NONE; SL_COUNT]; FL_COUNT],
            blocks: Vec::new(),
            free_node_head: NONE,
            #[cfg(test)]
            first_phys: NONE,
            offset_map: OffsetMap::default(),
        };
        if total_units > 0 {
            let root = alloc.alloc_node(Block {
                offset: 0,
                units_and_flag: total_units,
                prev_phys: NONE,
                next_phys: NONE,
                prev_free: NONE,
                next_free: NONE,
            });
            #[cfg(test)]
            {
                alloc.first_phys = root;
            }
            alloc.insert_free(root);
        }
        alloc
    }

    /// Bytes the heap holds.
    pub(crate) const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Bytes the live allocated blocks hold.
    pub(crate) const fn used(&self) -> u32 {
        self.used_units << UNIT_SHIFT
    }

    /// Free bytes currently available across all free blocks.
    #[cfg(test)]
    pub(crate) const fn free_bytes(&self) -> u32 {
        self.capacity - self.used()
    }

    /// The bytes a block of `bytes` takes: `bytes` rounded up to whole
    /// [`UNIT`]s, or `None` past `u32`.
    pub(crate) const fn block_bytes(bytes: u32) -> Option<u32> {
        match bytes.checked_add(UNIT - 1) {
            Some(rounded) => Some(rounded & !(UNIT - 1)),
            None => None,
        }
    }

    /// Whether a block of `bytes` could fit in the heap when it is empty.
    pub(crate) const fn could_hold(&self, bytes: u32) -> bool {
        let min_bytes = if bytes == 0 { 1 } else { bytes };
        match Self::block_bytes(min_bytes) {
            Some(block) => block <= self.capacity,
            None => false,
        }
    }

    /// Allocate a block of at least `bytes` bytes (at least one [`UNIT`]):
    /// returns its 16-byte-aligned offset, or `None` when no free block can
    /// hold it.
    pub(crate) fn alloc(&mut self, bytes: u32) -> Option<u32> {
        let block_bytes = Self::block_bytes(bytes.max(1))?;
        let need_units = block_bytes >> UNIT_SHIFT;
        let id = self.find_free(need_units)?;
        self.remove_free(id);

        let have_units = self.blocks[id as usize].units();
        debug_assert!(have_units >= need_units);
        let offset = self.blocks[id as usize].offset;

        if have_units > need_units {
            let rem_units = have_units - need_units;
            let rem_offset = offset + (need_units << UNIT_SHIFT);
            let old_next = self.blocks[id as usize].next_phys;
            let rem_id = self.alloc_node(Block {
                offset: rem_offset,
                units_and_flag: rem_units,
                prev_phys: id,
                next_phys: old_next,
                prev_free: NONE,
                next_free: NONE,
            });
            self.blocks[id as usize].set_used(need_units);
            self.blocks[id as usize].next_phys = rem_id;
            if old_next != NONE {
                self.blocks[old_next as usize].prev_phys = rem_id;
            }
            self.insert_free(rem_id);
        }

        self.used_units += need_units;
        self.live_blocks += 1;
        self.offset_map.insert(offset, id);
        Some(offset)
    }

    /// Free the live block at `offset`, immediately coalescing with adjacent
    /// free blocks on either side: returns the bytes freed (or `0` if `offset`
    /// is not live).
    pub(crate) fn free(&mut self, offset: u32) -> u32 {
        let Some(mut id) = self.offset_map.remove(offset) else {
            debug_assert!(false, "free of unknown heap offset {offset}");
            return 0;
        };
        let block = self.blocks[id as usize];
        debug_assert!(!block.is_free() && !block.is_recycled());
        let freed_units = block.units();
        self.used_units -= freed_units;
        self.live_blocks -= 1;

        // Coalesce with physically following free block.
        let next = self.blocks[id as usize].next_phys;
        if next != NONE && self.blocks[next as usize].is_free() {
            self.remove_free(next);
            let merged_units =
                self.blocks[id as usize].units() + self.blocks[next as usize].units();
            let after = self.blocks[next as usize].next_phys;
            self.blocks[id as usize].set_used(merged_units);
            self.blocks[id as usize].next_phys = after;
            if after != NONE {
                self.blocks[after as usize].prev_phys = id;
            }
            self.recycle_node(next);
        }

        // Coalesce with physically preceding free block.
        let prev = self.blocks[id as usize].prev_phys;
        if prev != NONE && self.blocks[prev as usize].is_free() {
            self.remove_free(prev);
            let merged_units =
                self.blocks[prev as usize].units() + self.blocks[id as usize].units();
            let after = self.blocks[id as usize].next_phys;
            self.blocks[prev as usize].set_used(merged_units);
            self.blocks[prev as usize].next_phys = after;
            if after != NONE {
                self.blocks[after as usize].prev_phys = prev;
            }
            self.recycle_node(id);
            id = prev;
        }

        self.insert_free(id);
        freed_units << UNIT_SHIFT
    }

    #[inline]
    fn alloc_node(&mut self, block: Block) -> u32 {
        if self.free_node_head != NONE {
            let id = self.free_node_head;
            self.free_node_head = self.blocks[id as usize].next_free;
            self.blocks[id as usize] = block;
            id
        } else {
            let id = self.blocks.len() as u32;
            self.blocks.push(block);
            id
        }
    }

    #[inline]
    fn recycle_node(&mut self, id: u32) {
        self.blocks[id as usize] = Block {
            offset: 0,
            units_and_flag: 0,
            prev_phys: NONE,
            next_phys: NONE,
            prev_free: NONE,
            next_free: self.free_node_head,
        };
        self.free_node_head = id;
    }

    #[inline]
    fn insert_free(&mut self, id: u32) {
        let units = self.blocks[id as usize].units();
        debug_assert!((1..=MAX_UNITS).contains(&units));
        let (fl, sl) = mapping_insert(units);
        let head = self.heads[fl][sl];
        let block = &mut self.blocks[id as usize];
        block.set_free(units);
        block.prev_free = NONE;
        block.next_free = head;
        if head != NONE {
            self.blocks[head as usize].prev_free = id;
        }
        self.heads[fl][sl] = id;
        self.sl_bitmap[fl] |= 1u16 << sl;
        self.fl_bitmap |= 1u32 << fl;
        self.free_blocks += 1;
    }

    #[inline]
    fn remove_free(&mut self, id: u32) {
        let block = self.blocks[id as usize];
        debug_assert!(block.is_free());
        let units = block.units();
        let (fl, sl) = mapping_insert(units);
        let prev = block.prev_free;
        let next = block.next_free;
        if prev != NONE {
            self.blocks[prev as usize].next_free = next;
        } else {
            self.heads[fl][sl] = next;
        }
        if next != NONE {
            self.blocks[next as usize].prev_free = prev;
        }
        let block = &mut self.blocks[id as usize];
        block.set_used(units);
        block.prev_free = NONE;
        block.next_free = NONE;
        if self.heads[fl][sl] == NONE {
            self.sl_bitmap[fl] &= !(1u16 << sl);
            if self.sl_bitmap[fl] == 0 {
                self.fl_bitmap &= !(1u32 << fl);
            }
        }
        self.free_blocks -= 1;
    }

    /// Find a free block with `units >= need_units` in O(1) via TLSF bitmaps,
    /// with a bounded fallback scan of the exact unrounded sub-bin when no
    /// strictly larger bin is populated.
    #[inline]
    fn find_free(&self, need_units: u32) -> Option<u32> {
        if self.fl_bitmap == 0 || need_units == 0 || need_units > MAX_UNITS {
            return None;
        }

        // Exact-unit bins (`need_units < 32`) or exact bin lower bounds need
        // no rounding; otherwise round up to the next sub-bin so any hit in
        // the bitmap is guaranteed `>= need_units` without traversing a list.
        let needs_round = if need_units < (2 * SL_COUNT as u32) {
            false
        } else {
            let msb = need_units.ilog2();
            let round = (1u32 << (msb - SL_BITS)) - 1;
            (need_units & round) != 0
        };

        let search = if !needs_round {
            Some(mapping_insert(need_units))
        } else {
            let msb = need_units.ilog2();
            let round = (1u32 << (msb - SL_BITS)) - 1;
            let rounded = need_units + round;
            (rounded <= MAX_UNITS).then(|| mapping_insert(rounded))
        };

        if let Some((fl, sl)) = search {
            let sl_map = self.sl_bitmap[fl] & (!0u16 << sl);
            if sl_map != 0 {
                let bin = sl_map.trailing_zeros() as usize;
                let id = self.heads[fl][bin];
                debug_assert!(id != NONE && self.blocks[id as usize].units() >= need_units);
                return Some(id);
            }
            let fl_map = self.fl_bitmap & (!0u32 << (fl + 1));
            if fl_map != 0 {
                let level = fl_map.trailing_zeros() as usize;
                let bin = self.sl_bitmap[level].trailing_zeros() as usize;
                let id = self.heads[level][bin];
                debug_assert!(id != NONE && self.blocks[id as usize].units() >= need_units);
                return Some(id);
            }
        }

        // Near-full fallback: no larger bin has any block, so check the exact
        // sub-bin (bounded to keep worst-case O(1)).
        if needs_round {
            let (fl0, sl0) = mapping_insert(need_units);
            let mut cur = self.heads[fl0][sl0];
            let mut steps = 0;
            while cur != NONE && steps < EXACT_BIN_SCAN {
                if self.blocks[cur as usize].units() >= need_units {
                    return Some(cur);
                }
                cur = self.blocks[cur as usize].next_free;
                steps += 1;
            }
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn live_blocks(&self) -> u32 {
        self.live_blocks
    }

    #[cfg(test)]
    pub(crate) fn free_blocks(&self) -> u32 {
        self.free_blocks
    }

    /// Exhaustively verify every physical-chain, coalescing, bitmap, free-list,
    /// offset-map, and node-freelist invariant.
    #[cfg(test)]
    pub(crate) fn check_invariants(&self) {
        if self.capacity == 0 {
            assert_eq!(self.used_units, 0);
            assert_eq!(self.live_blocks, 0);
            assert_eq!(self.free_blocks, 0);
            assert_eq!(self.fl_bitmap, 0);
            assert_eq!(self.first_phys, NONE);
            assert_eq!(self.offset_map.len, 0);
            return;
        }

        // 1. Walk the entire physical chain from offset 0 to `capacity`.
        let mut cur = self.first_phys;
        let mut prev = NONE;
        let mut expected_offset = 0u32;
        let mut seen_live = 0u32;
        let mut seen_free = 0u32;
        let mut seen_used_units = 0u32;
        let mut prev_was_free = false;

        while cur != NONE {
            let b = self.blocks[cur as usize];
            assert!(!b.is_recycled(), "physical chain points to recycled node");
            assert_eq!(b.prev_phys, prev, "prev_phys mismatch at block {cur}");
            assert_eq!(b.offset, expected_offset, "offset discontinuity");
            assert_eq!(b.offset % UNIT, 0, "unaligned block");
            let u = b.units();
            assert!(u >= 1, "zero-sized block");
            if b.is_free() {
                assert!(
                    !prev_was_free,
                    "adjacent free blocks at offset {}",
                    b.offset
                );
                seen_free += 1;
                assert_eq!(
                    self.offset_map.get(b.offset),
                    None,
                    "free block still in offset_map"
                );
            } else {
                seen_live += 1;
                seen_used_units += u;
                assert_eq!(
                    self.offset_map.get(b.offset),
                    Some(cur),
                    "live block missing from offset_map"
                );
            }
            prev_was_free = b.is_free();
            expected_offset = expected_offset
                .checked_add(u << UNIT_SHIFT)
                .expect("offset overflow");
            prev = cur;
            cur = b.next_phys;
        }
        assert_eq!(expected_offset, self.capacity, "physical chain length");
        assert_eq!(seen_live, self.live_blocks);
        assert_eq!(seen_free, self.free_blocks);
        assert_eq!(seen_used_units, self.used_units);
        assert_eq!(self.offset_map.len, seen_live as usize);

        // 2. Verify TLSF bitmaps and doubly-linked bin lists.
        let mut bin_free_count = 0u32;
        for fl in 0..FL_COUNT {
            let fl_bit = (self.fl_bitmap & (1u32 << fl)) != 0;
            assert_eq!(
                fl_bit,
                self.sl_bitmap[fl] != 0,
                "fl_bitmap mismatch at {fl}"
            );
            for sl in 0..SL_COUNT {
                let sl_bit = (self.sl_bitmap[fl] & (1u16 << sl)) != 0;
                let head = self.heads[fl][sl];
                assert_eq!(sl_bit, head != NONE, "sl_bitmap mismatch at ({fl}, {sl})");
                let mut cur = head;
                let mut prev = NONE;
                while cur != NONE {
                    let b = self.blocks[cur as usize];
                    assert!(b.is_free(), "non-free block in bin ({fl}, {sl})");
                    assert_eq!(b.prev_free, prev);
                    assert_eq!(mapping_insert(b.units()), (fl, sl));
                    bin_free_count += 1;
                    prev = cur;
                    cur = b.next_free;
                }
            }
        }
        assert_eq!(bin_free_count, self.free_blocks);

        // 3. Verify recycled-node freelist accounts for every remaining node.
        let mut recycled = 0u32;
        let mut cur = self.free_node_head;
        while cur != NONE {
            let b = self.blocks[cur as usize];
            assert!(b.is_recycled());
            recycled += 1;
            cur = b.next_free;
        }
        assert_eq!(
            (seen_live + seen_free + recycled) as usize,
            self.blocks.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Simple deterministic xorshift64* PRNG for soak tests.
    struct Rng(u64);

    impl Rng {
        #[inline]
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        #[inline]
        fn range(&mut self, lo: u32, hi: u32) -> u32 {
            lo + (self.next() as u32 % (hi - lo + 1))
        }
    }

    /// Draw a realistic glyph coverage byte size (including 1 px border):
    /// 60% small 1x UI glyphs (48..288 B), 35% 2x UI glyphs (256..1536 B),
    /// 5% large heading glyphs (1536..4096 B).
    #[inline]
    fn sample_glyph_bytes(rng: &mut Rng) -> u32 {
        let pick = rng.next() % 100;
        if pick < 60 {
            let w = rng.range(6, 16);
            let h = rng.range(8, 18);
            w * h
        } else if pick < 95 {
            let w = rng.range(14, 36);
            let h = rng.range(18, 42);
            w * h
        } else {
            let w = rng.range(36, 64);
            let h = rng.range(40, 64);
            w * h
        }
    }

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
        heap.check_invariants();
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
        heap.check_invariants();
        let mut empty = HeapAlloc::new(15);
        assert_eq!(empty.capacity(), 0);
        assert!(!empty.could_hold(0));
        assert_eq!(empty.alloc(0), None);
        assert_eq!(empty.alloc(1), None);
        empty.check_invariants();
    }

    #[test]
    fn free_coalesces_left_right_and_both_neighbours_to_single_block() {
        // Non-power-of-two capacity (33 units = 528 B) exercises the exact-bin
        // fallback as well as full coalescing.
        let mut heap = HeapAlloc::new(528);
        let b0 = heap.alloc(128).unwrap(); // [0, 128)
        let b1 = heap.alloc(128).unwrap(); // [128, 256)
        let b2 = heap.alloc(128).unwrap(); // [256, 384)
        let b3 = heap.alloc(144).unwrap(); // [384, 528)
        assert_eq!((b0, b1, b2, b3), (0, 128, 256, 384));
        assert_eq!(heap.used(), 528);
        heap.check_invariants();

        // Free b0 then b2: two non-adjacent free blocks (256 B total, max 128 B).
        assert_eq!(heap.free(b0), 128);
        assert_eq!(heap.free(b2), 128);
        assert_eq!((heap.live_blocks(), heap.free_blocks()), (2, 2));
        assert_eq!(heap.alloc(256), None, "split by b1");
        heap.check_invariants();

        // Free b1: double-coalesces b0 + b1 + b2 into one 384-byte block.
        assert_eq!(heap.free(b1), 128);
        assert_eq!((heap.live_blocks(), heap.free_blocks()), (1, 1));
        heap.check_invariants();

        // Free b3: left-coalesces into the entire 528-byte heap.
        assert_eq!(heap.free(b3), 144);
        assert_eq!(
            (heap.used(), heap.live_blocks(), heap.free_blocks()),
            (0, 0, 1)
        );
        heap.check_invariants();

        // Reallocate the entire odd-sized 528-byte heap in one block.
        assert_eq!(heap.alloc(528), Some(0));
        assert_eq!(heap.used(), 528);
        heap.check_invariants();
        assert_eq!(heap.free(0), 528);

        // Right-coalescing only: allocate [0, 160), [160, 320), [320, 528).
        let r0 = heap.alloc(160).unwrap();
        let r1 = heap.alloc(160).unwrap();
        let r2 = heap.alloc(208).unwrap();
        assert_eq!(heap.free(r1), 160);
        assert_eq!(heap.free(r0), 160); // right-coalesces with r1 -> [0, 320)
        assert_eq!(heap.free_blocks(), 1);
        assert_eq!(heap.alloc(320), Some(0));
        assert_eq!(heap.free(0), 320);
        assert_eq!(heap.free(r2), 208);
        assert_eq!((heap.used(), heap.free_blocks()), (0, 1));
        heap.check_invariants();
    }

    #[test]
    fn bin_boundaries_and_offset_map_churn_stay_exact() {
        let mut heap = HeapAlloc::new(4 << 20);
        let mut live = Vec::new();
        // Exercise every unit size from 1..=128 plus powers of two ± 1 unit.
        let mut sizes: Vec<u32> = (1..=128).map(|u| u * UNIT).collect();
        for shift in 8..16 {
            let base = (1u32 << shift) * UNIT;
            sizes.push(base - UNIT);
            sizes.push(base);
            sizes.push(base + UNIT);
        }
        for &sz in &sizes {
            let off = heap.alloc(sz).expect("fits in 4 MB");
            assert_eq!(off % UNIT, 0);
            live.push((off, sz));
        }
        heap.check_invariants();
        // Free in interleaved order to exercise backward-shift delete and
        // mixed left/right/double coalescing.
        for &(off, sz) in live.iter().step_by(2) {
            assert_eq!(heap.free(off), sz);
        }
        heap.check_invariants();
        for &(off, sz) in live.iter().skip(1).step_by(2) {
            assert_eq!(heap.free(off), sz);
        }
        assert_eq!(
            (heap.used(), heap.live_blocks(), heap.free_blocks()),
            (0, 0, 1)
        );
        heap.check_invariants();
    }

    /// `atlas/fragmentation_soak`: 1,000,000 random alloc/free operations over a
    /// realistic glyph-size distribution in a 4 MB heap must keep utilization
    /// at >= 85% and maintain exact block disjointness and coalescing invariants.
    #[test]
    fn atlas_fragmentation_soak_million_ops() {
        const HEAP_BYTES: u32 = 4 << 20;
        const OPS: usize = 1_000_000;
        let mut heap = HeapAlloc::new(HEAP_BYTES);
        let mut rng = Rng(0x4b55_495f_544c_5346);
        let size_lut: [u32; 256] = std::array::from_fn(|_| sample_glyph_bytes(&mut rng));
        let mut live: Vec<(u32, u32)> = Vec::with_capacity(16_384);

        let mut fill_samples = 0u64;
        let mut min_util = 1.0_f64;
        let mut sum_util = 0.0_f64;
        let mut alloc_ops = 0u64;
        let mut free_ops = 0u64;
        let mut audit_ns = 0u128;

        let start = Instant::now();
        for step in 0..OPS {
            // Bias towards filling until an alloc fails (~90%+ full), then
            // churn random frees and allocs under sustained pressure.
            let r = rng.next();
            let do_alloc = live.is_empty() || (r & 0xff) < 140;
            if do_alloc {
                let req = size_lut[((r >> 8) & 0xff) as usize];
                let blk = HeapAlloc::block_bytes(req).unwrap();
                alloc_ops += 1;
                if let Some(off) = heap.alloc(req) {
                    live.push((off, blk));
                } else {
                    // Heap could not satisfy `req`: record utilization right
                    // at saturation, then free a handful of random blocks.
                    let util = f64::from(heap.used()) / f64::from(HEAP_BYTES);
                    min_util = min_util.min(util);
                    sum_util += util;
                    fill_samples += 1;
                    for _ in 0..8 {
                        if live.is_empty() {
                            break;
                        }
                        let pick = (((rng.next() >> 32) * live.len() as u64) >> 32) as usize;
                        let (off, expect) = live.swap_remove(pick);
                        let freed = heap.free(off);
                        debug_assert_eq!(freed, expect);
                        free_ops += 1;
                    }
                }
            } else {
                let pick = (((r >> 32) * live.len() as u64) >> 32) as usize;
                let (off, expect) = live.swap_remove(pick);
                let freed = heap.free(off);
                debug_assert_eq!(freed, expect);
                free_ops += 1;
            }

            // Periodic exact disjointness + structural invariant verification
            // (excluded from allocator ns/op timing).
            if step == 10_000 || step == 250_000 || step == OPS - 1 {
                let audit_start = Instant::now();
                heap.check_invariants();
                let mut sorted = live.clone();
                sorted.sort_unstable_by_key(|&(off, _)| off);
                let mut total = 0u64;
                for pair in sorted.windows(2) {
                    assert!(
                        pair[0].0 + pair[0].1 <= pair[1].0,
                        "overlapping blocks: {:?} and {:?}",
                        pair[0],
                        pair[1]
                    );
                }
                for &(off, sz) in &sorted {
                    assert_eq!(off % UNIT, 0);
                    assert!(off + sz <= HEAP_BYTES);
                    total += u64::from(sz);
                }
                assert_eq!(total, u64::from(heap.used()));
                audit_ns += audit_start.elapsed().as_nanos();
            }
        }
        let elapsed_ns = start.elapsed().as_nanos().saturating_sub(audit_ns);
        let total_ops = alloc_ops + free_ops;
        let ns_per_op = elapsed_ns as f64 / total_ops as f64;
        let mean_util = sum_util / fill_samples.max(1) as f64;

        // Drain everything and prove complete coalescing back to 1 block.
        for (off, expect) in live {
            assert_eq!(heap.free(off), expect);
        }
        assert_eq!(
            (heap.used(), heap.live_blocks(), heap.free_blocks()),
            (0, 0, 1)
        );
        assert_eq!(heap.free_bytes(), HEAP_BYTES);
        heap.check_invariants();

        eprintln!(
            "atlas/fragmentation_soak: ops={total_ops} fills={fill_samples} \
             min_util={:.2}% mean_util={:.2}% ns_per_op={ns_per_op:.1}",
            min_util * 100.0,
            mean_util * 100.0,
        );
        assert!(fill_samples >= 100, "soak must reach saturation repeatedly");
        assert!(
            min_util >= 0.85,
            "minimum utilization {:.2}% fell below 85% target",
            min_util * 100.0
        );
        assert!(
            mean_util >= 0.85,
            "mean utilization {:.2}% fell below 85% target",
            mean_util * 100.0
        );
    }

    /// `atlas/tlsf_alloc_free_10k`: steady-state alloc + free throughput over
    /// 10,000 realistic glyphs (`<= 50 ns/op` in release).
    #[test]
    fn atlas_tlsf_alloc_free_10k() {
        const COUNT: usize = 10_000;
        let mut heap = HeapAlloc::new(8 << 20);
        let mut rng = Rng(0x746c_7366_3130_6b21);
        let sizes: Vec<u32> = (0..COUNT).map(|_| sample_glyph_bytes(&mut rng)).collect();
        let mut offsets = vec![0u32; COUNT];

        // Warm up metadata tables so we measure steady-state allocator cost.
        for (&sz, off) in sizes.iter().zip(&mut offsets) {
            *off = heap.alloc(sz).expect("fits in 8 MB");
        }
        for &off in &offsets {
            heap.free(off);
        }

        const ROUNDS: usize = 10;
        let mut best_ns_per_op = f64::MAX;
        let mut total_ns = 0u128;
        for _ in 0..ROUNDS {
            let start = Instant::now();
            for (&sz, off) in sizes.iter().zip(&mut offsets) {
                *off = heap.alloc(sz).expect("fits in 8 MB");
            }
            for &off in &offsets {
                heap.free(off);
            }
            let ns = start.elapsed().as_nanos();
            total_ns += ns;
            best_ns_per_op = best_ns_per_op.min(ns as f64 / (COUNT * 2) as f64);
        }
        let mean_ns_per_op = total_ns as f64 / (ROUNDS * COUNT * 2) as f64;
        heap.check_invariants();
        assert_eq!((heap.used(), heap.free_blocks()), (0, 1));
        eprintln!(
            "atlas/tlsf_alloc_free_10k: best_ns_per_op={best_ns_per_op:.1} \
             mean_ns_per_op={mean_ns_per_op:.1}"
        );
        #[cfg(not(debug_assertions))]
        assert!(
            best_ns_per_op <= 50.0,
            "TLSF 10k best {best_ns_per_op:.1} ns/op exceeded 50 ns/op target"
        );
    }
}
