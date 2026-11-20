//! The window's byte budget for retained records, and the over-budget path.
//!
//! Every retained block counts its whole capacity (class rounding
//! included) against the budget while it is allocated or waiting to
//! retire. A segment whose block would pass the budget is not refused: its
//! records go to its kind's **transient region**, a fixed span at the top of
//! the kind's slab, and are counted (`over_budget`). The region's records
//! are kept on the CPU and the region is rewritten whole on any frame that
//! changes it, so it is a non-retained path: its cost grows with the
//! over-budget records, never with the retained ones. A region too small
//! for a segment grows (with its slab: a transition frame, counted
//! `slab_grows`); only past the slab's hard limit is a segment not drawn,
//! counted (`not_drawn`).

/// The retained byte budget. What it holds is read from the allocators
/// (live plus retiring records), so it cannot drift from them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Budget {
    cap: u64,
}

impl Budget {
    pub(crate) const fn new(cap: u64) -> Self {
        Self { cap }
    }

    /// Whether `bytes` more fit beside the `held` bytes.
    pub(crate) const fn admits(self, held: u64, bytes: u64) -> bool {
        held + bytes <= self.cap
    }
}

/// One kind's transient region: its records on the CPU, packed by a bump
/// cursor, and whether the GPU's copy is behind.
#[derive(Debug)]
pub(crate) struct Transient {
    /// The region's first record in the kind's slab.
    pub(crate) base: u32,
    /// Its size in records.
    capacity: u32,
    record_size: usize,
    /// The records, `capacity` of them reserved.
    bytes: Vec<u8>,
    /// Records in use, garbage included.
    next: u32,
    /// Records owned by live segments.
    live: u32,
    /// The GPU's copy must be rewritten.
    pub(crate) dirty: bool,
    /// Bytes written to the GPU so far for this region.
    pub(crate) bytes_written: u64,
    /// Times the region was packed to make room.
    pub(crate) packs: u64,
}

impl Transient {
    pub(crate) fn new(base: u32, capacity: u32, record_size: usize) -> Self {
        Self {
            base,
            capacity,
            record_size,
            bytes: Vec::with_capacity(capacity as usize * record_size),
            next: 0,
            live: 0,
            dirty: false,
            bytes_written: 0,
            packs: 0,
        }
    }

    /// Records owned by live segments.
    pub(crate) const fn live(&self) -> u32 {
        self.live
    }

    /// Its size in records.
    pub(crate) const fn capacity(&self) -> u32 {
        self.capacity
    }

    /// Move the region to start at record `base` with room for `capacity`
    /// records: a slab growth. Its records keep their offsets in it, and
    /// the GPU's copy is rewritten whole.
    pub(crate) fn relocate(&mut self, base: u32, capacity: u32) {
        self.base = base;
        self.capacity = self.capacity.max(capacity);
        self.bytes
            .reserve(self.capacity as usize * self.record_size - self.bytes.len());
        self.dirty = self.next > 0;
    }

    /// Whether `records` more fit after packing.
    pub(crate) const fn fits(&self, records: u32) -> bool {
        self.live + records <= self.capacity
    }

    /// Whether `records` fit at the cursor without packing.
    pub(crate) const fn fits_now(&self, records: u32) -> bool {
        self.next + records <= self.capacity
    }

    /// Room for `records` at the cursor: their offset in the region. The
    /// caller checks [`Self::fits_now`] first.
    pub(crate) fn take(&mut self, records: u32) -> u32 {
        debug_assert!(self.fits_now(records));
        let first = self.next;
        self.next += records;
        self.live += records;
        self.bytes.resize(self.next as usize * self.record_size, 0);
        self.dirty = true;
        first
    }

    /// A live span of `records` is dropped. Its records stay in the region
    /// as garbage until it is packed, undrawn, so the GPU's copy needs no
    /// rewrite for it; an emptied region starts over.
    pub(crate) fn drop_span(&mut self, records: u32) {
        self.live -= records;
        if self.live == 0 {
            self.bytes.clear();
            self.next = 0;
        }
    }

    /// The bytes of `records` at `first`, to write.
    pub(crate) fn span_mut(&mut self, first: u32, records: u32) -> &mut [u8] {
        let start = first as usize * self.record_size;
        &mut self.bytes[start..start + records as usize * self.record_size]
    }

    /// Start packing: the region is rebuilt from the live spans, which the
    /// caller moves back in with [`Self::repack`], in any order.
    pub(crate) fn begin_pack(&mut self, scratch: &mut Vec<u8>) {
        self.packs += 1;
        scratch.clear();
        scratch.extend_from_slice(&self.bytes);
        self.bytes.clear();
        self.next = 0;
        self.live = 0;
        self.dirty = true;
    }

    /// Move a live span from the pre-pack copy `scratch` to the cursor; its
    /// new offset.
    pub(crate) fn repack(&mut self, scratch: &[u8], first: u32, records: u32) -> u32 {
        let start = first as usize * self.record_size;
        let at = self.take(records);
        let len = records as usize * self.record_size;
        self.span_mut(at, records)
            .copy_from_slice(&scratch[start..start + len]);
        at
    }

    /// The bytes the GPU's copy needs: the region up to the cursor.
    pub(crate) fn upload(&self) -> &[u8] {
        &self.bytes
    }

    /// Byte offset of the region in the kind's slab.
    pub(crate) fn slab_offset(&self) -> u64 {
        u64::from(self.base) * self.record_size as u64
    }

    /// Drop everything: a reset.
    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.next = 0;
        self.live = 0;
        self.dirty = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_admits_up_to_its_cap() {
        let budget = Budget::new(100);
        assert!(budget.admits(60, 40), "exactly the cap");
        assert!(!budget.admits(60, 41), "past the cap");
    }

    #[test]
    fn a_packed_region_keeps_its_live_spans() {
        let mut region = Transient::new(100, 8, 4);
        let a = region.take(3);
        region.span_mut(a, 3).copy_from_slice(&[1; 12]);
        let b = region.take(3);
        region.span_mut(b, 3).copy_from_slice(&[2; 12]);
        region.drop_span(3);
        assert!(!region.fits_now(3) && region.fits(3));
        let mut scratch = Vec::new();
        region.begin_pack(&mut scratch);
        let b = region.repack(&scratch, b, 3);
        assert_eq!((b, region.live()), (0, 3));
        assert_eq!(region.upload(), &[2; 12]);
        assert_eq!(region.slab_offset(), 400);
    }
}
