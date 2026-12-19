//! Series ranges on the drawing thread: each live range's points in a
//! power-of-two block of the points slab, and its 16-byte header at its
//! index in the headers slab.
//!
//! A range is written whole ([`FrameDelta::write_range`]) and freed
//! whole. The store keeps no CPU copy of the points: they go from the
//! delta's arena to the slab. A rewrite of the same size keeps its block
//! and is written in place or staged, as a frame's records are; a rewrite
//! of another size, or a free, hands the old block to the allocator's
//! queue until no submission reads it, and the new block comes out fresh.
//! The store is made on the first range write or free.

use kui_records::{FrameDelta, RangeId, RangeWrite};

use super::alloc::{Block, KindAlloc};
use super::{DAMAGE_NOTES, Filter, Frame, Grow};
use crate::upload::Sink;

/// The bytes of one point: x and y as `f32`.
pub(crate) const POINT_BYTES: u64 = 8;
/// The bytes of one range header.
pub(crate) const HEADER_BYTES: u64 = 16;
/// The points slab's first size, in points.
pub(crate) const FIRST_POINTS: u32 = 4096;
/// The headers slab's first size, in range indexes.
pub(crate) const FIRST_HEADERS: u32 = 64;
/// The most points the points slab holds: 128 MiB, the most one range
/// holds.
pub(crate) const MAX_POINTS: u32 = kui_records::RANGE_MAX_POINTS;
/// The bits of a header's third word that hold the point count; the block
/// size's power of two sits above them.
const COUNT_BITS: u32 = 27;

/// Counters of the range store.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RangeStoreStats {
    /// Range writes applied.
    pub writes: u64,
    /// Range frees applied.
    pub frees: u64,
    /// Writes and frees refused for their generation: older than the
    /// range at their index, or a write of a generation already freed.
    pub stale: u64,
    /// Writes with no room left in the points slab (drawn as no points).
    pub no_room: u64,
    /// Point bytes written.
    pub point_bytes: u64,
    /// Live ranges now.
    pub live: u64,
    /// Points in live blocks now, counting each block whole.
    pub live_points: u64,
}

/// One range index on the drawing thread.
#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    /// The newest generation applied at this index.
    generation: u32,
    /// Whether that generation was freed: a write of it is stale.
    freed: bool,
    /// The plot row the range is drawn under.
    plot: u32,
    /// The base's y.
    base_y: f32,
    /// Its points.
    count: u32,
    /// Where they are.
    block: Option<Block>,
    /// The submission that was open when the block came out fresh: writes
    /// to it in that frame need no staging. 0 when it did not.
    fresh_for: u64,
    /// Whether the range's node draws in the overlay band.
    in_band: bool,
    /// Whether a write of the current generation was taken and not freed.
    live: bool,
}

impl Slot {
    const fn live(&self) -> bool {
        self.live
    }
}

/// A write placed by the last apply: the range index and the write's
/// position in the delta's range list.
#[derive(Debug, Clone, Copy)]
struct Placed {
    index: u32,
    at: u32,
}

/// Every live range's block and header, and what the last apply placed.
#[derive(Debug)]
pub(crate) struct RangeStore {
    slots: Vec<Slot>,
    alloc: KindAlloc,
    max_points: u32,
    /// The points slab growth the last apply asked for.
    grow: Option<Grow>,
    /// The range indexes the headers slab holds.
    headers: u32,
    /// The headers slab growth the last apply asked for.
    headers_grow: Option<Grow>,
    /// Writes placed by the last apply, with a block.
    placed: Vec<Placed>,
    /// Headers the last apply changed (written, freed or dropped by a
    /// reset), each index once a frame.
    headers_dirty: Vec<u32>,
    /// Plot rows whose clip boxes changed since the last drawn frame:
    /// `(row, before)`, `before` for a range gone from under the row. Kept
    /// only while the window takes damage notes, up to its capacity.
    damaged: Vec<(u32, bool)>,
    /// Whether damage is noted.
    noting: bool,
    /// More was noted than `damaged` holds: the next frame is drawn whole.
    damage_overflow: bool,
    /// Whether a range of a node in the overlay band changed.
    band_changed: bool,
    /// Ranges live now.
    live: u64,
    stats: RangeStoreStats,
}

impl RangeStore {
    /// A store whose points slab starts at a few thousand points and grows
    /// up to `max_points`, with `pending` frees in flight.
    pub(crate) fn new(max_points: u32, pending: usize) -> Self {
        let max_points = max_points.clamp(FIRST_POINTS, MAX_POINTS);
        Self {
            slots: Vec::with_capacity(FIRST_HEADERS as usize),
            alloc: KindAlloc::new(FIRST_POINTS, pending),
            max_points,
            grow: None,
            headers: FIRST_HEADERS,
            headers_grow: None,
            placed: Vec::with_capacity(FIRST_HEADERS as usize),
            headers_dirty: Vec::with_capacity(FIRST_HEADERS as usize),
            damaged: Vec::with_capacity(DAMAGE_NOTES),
            noting: false,
            damage_overflow: false,
            band_changed: false,
            live: 0,
            stats: RangeStoreStats::default(),
        }
    }

    /// The counters, with the gauges read now.
    pub(crate) fn stats(&self) -> RangeStoreStats {
        RangeStoreStats {
            live: self.live,
            live_points: self.alloc.live_records(),
            ..self.stats
        }
    }

    /// Note damage from now on (`on`), or stop.
    pub(crate) fn set_noting(&mut self, on: bool) {
        self.noting = on;
    }

    /// Note a plot row's damage, unless the range draws in the overlay
    /// band: the band is drawn over the retained picture in every
    /// composite, so a change there damages nothing below it (the write
    /// marks the band changed instead).
    fn note_unless_band(&mut self, row: u32, before: bool, in_band: bool) {
        if !in_band {
            self.note(row, before);
        }
    }

    fn note(&mut self, row: u32, before: bool) {
        if !self.noting {
            return;
        }
        if self.damaged.len() == self.damaged.capacity() {
            self.damage_overflow = true;
        } else {
            self.damaged.push((row, before));
        }
    }

    /// Apply a delta's range frees, then its writes, in its apply order.
    pub(crate) fn apply(&mut self, delta: &FrameDelta, frame: Frame) {
        for &id in delta.freed_ranges() {
            self.free(id, frame);
        }
        for (at, write) in delta.ranges().iter().enumerate() {
            self.write(write, at as u32, frame);
        }
    }

    fn slot_mut(&mut self, index: u32) -> &mut Slot {
        let i = index as usize;
        if i >= self.slots.len() {
            self.slots.resize(i + 1, Slot::default());
        }
        &mut self.slots[i]
    }

    fn free(&mut self, id: RangeId, frame: Frame) {
        let index = id.index();
        let slot = *self.slot_mut(index);
        if id.generation() < slot.generation {
            self.stats.stale += 1;
            return;
        }
        if slot.live() {
            self.live -= 1;
            self.release(index, frame);
            self.note_unless_band(slot.plot, true, slot.in_band);
            self.band_changed |= slot.in_band;
            self.headers_dirty.push(index);
        }
        let slot = self.slot_mut(index);
        *slot = Slot {
            generation: id.generation(),
            freed: true,
            ..Slot::default()
        };
        self.stats.frees += 1;
    }

    fn write(&mut self, write: &RangeWrite, at: u32, frame: Frame) {
        let index = write.id.index();
        let generation = write.id.generation();
        let old = *self.slot_mut(index);
        if generation < old.generation || (generation == old.generation && old.freed) {
            self.stats.stale += 1;
            return;
        }
        if old.live() {
            if old.plot != write.plot.index() {
                self.note_unless_band(old.plot, true, old.in_band);
            }
            self.band_changed |= old.in_band;
        }
        if !old.live() {
            self.live += 1;
        }
        let wanted = block_for(write.count);
        let (block, fresh_for) = match old.block {
            _ if !old.live() => self.place(wanted, frame),
            Some(block) if block.capacity == wanted => (Some(block), old.fresh_for),
            _ => {
                self.release(index, frame);
                self.place(wanted, frame)
            }
        };
        let count = if block.is_some() {
            write.count
        } else {
            if wanted > 0 {
                self.stats.no_room += 1;
            }
            0
        };
        *self.slot_mut(index) = Slot {
            generation,
            freed: false,
            plot: write.plot.index(),
            base_y: write.base_y,
            count,
            block,
            fresh_for,
            in_band: write.in_band,
            live: true,
        };
        if block.is_some() && count > 0 {
            self.placed.push(Placed { index, at });
        }
        if index >= self.headers {
            self.grow_headers(index + 1);
        }
        self.headers_dirty.push(index);
        self.note_unless_band(write.plot.index(), false, write.in_band);
        self.band_changed |= write.in_band;
        self.stats.writes += 1;
    }

    /// A block of `wanted` points (none for 0), growing the slab when it
    /// is full, with the submission it is fresh for.
    fn place(&mut self, wanted: u32, frame: Frame) -> (Option<Block>, u64) {
        if wanted == 0 {
            return (None, 0);
        }
        let found = match self.alloc.alloc(wanted, frame.fence.done) {
            Some(found) => Some(found),
            None => self.grow_points(wanted, frame),
        };
        match found {
            Some((block, true)) => (Some(block), frame.fence.open()),
            Some((block, false)) => (Some(block), 0),
            None => (None, 0),
        }
    }

    #[cold]
    fn grow_points(&mut self, wanted: u32, frame: Frame) -> Option<(Block, bool)> {
        let held = self.alloc.capacity();
        if wanted > self.max_points {
            // No slab the cap allows holds it: growing would buy nothing.
            return None;
        }
        let size = (held + wanted).next_power_of_two();
        if size > self.max_points && self.alloc.live_records() + self.alloc.retiring_records() > 0 {
            // Past the cap: the slab is at it already, or (both being powers
            // of two within it) the block is the whole cap. Either way no
            // slab the cap allows holds the block beside another.
            return None;
        }
        // `held` and `wanted` are powers of two, and a block of up to
        // `LARGEST_CLASS` points (65,536) is aligned to its size: a slab of
        // the next power of two past both has room for the new block past
        // every block already placed. A larger block may start at any even
        // point, the start of any free run long enough, so a reader indexes
        // a range's points from its first, never by its alignment.
        let size = size.max(2 * held).min(self.max_points);
        if size <= held {
            return None;
        }
        let keep = self.grow.map_or(held, |grow| grow.keep);
        self.grow = Some(Grow {
            records: size,
            keep,
        });
        self.alloc.grow(size);
        self.alloc.alloc(wanted, frame.fence.done)
    }

    #[cold]
    fn grow_headers(&mut self, need: u32) {
        let held = self.headers;
        let size = need.next_power_of_two().max(2 * held);
        let keep = self.headers_grow.map_or(held, |grow| grow.keep);
        self.headers_grow = Some(Grow {
            records: size,
            keep,
        });
        self.headers = size;
    }

    /// Hand the range at `index`'s block to the allocator's queue.
    fn release(&mut self, index: u32, frame: Frame) {
        let slot = self.slot_mut(index);
        if let Some(block) = slot.block.take() {
            slot.fresh_for = 0;
            self.alloc.free(block, frame.reader());
        }
    }

    /// Drop every range: the start of a FULL delta. Their headers go up
    /// zeroed, so no index names a block handed out again.
    pub(crate) fn reset(&mut self, frame: Frame) {
        for index in 0..self.slots.len() {
            let slot = self.slots[index];
            if slot.live() {
                self.headers_dirty.push(index as u32);
                self.note_unless_band(slot.plot, true, slot.in_band);
                self.band_changed |= slot.in_band;
            }
        }
        self.slots.clear();
        self.live = 0;
        self.alloc.reset(frame.reader());
        self.placed.clear();
        // Each apply takes its growth before the next one starts.
        debug_assert!(self.grow.is_none(), "a growth left from the last apply");
    }

    /// Hand back every freed block whose submission is done.
    pub(crate) fn retire(&mut self, done: u64) {
        self.alloc.retire(done);
    }

    /// The frame ended with no submission.
    pub(crate) fn unsubmitted(&mut self, last: u64) {
        self.alloc.unsubmitted(last);
    }

    /// Whether it holds nothing a frame must still see to: no live range,
    /// no block live or waiting for its reader, no write, header, growth or
    /// damage note left over.
    pub(crate) fn idle(&self) -> bool {
        self.live == 0
            && self.alloc.idle()
            && self.placed.is_empty()
            && self.headers_dirty.is_empty()
            && self.damaged.is_empty()
            && !self.damage_overflow
            && !self.band_changed
            && self.grow.is_none()
            && self.headers_grow.is_none()
    }

    /// How many more frees the queue takes.
    pub(crate) fn pending_room(&self) -> usize {
        self.alloc.pending_room()
    }

    /// The most header bytes the next apply of `delta` writes.
    pub(crate) fn header_bound(&self, delta: &FrameDelta) -> u64 {
        let changed = delta.ranges().len() + delta.freed_ranges().len();
        let reset = if delta.flags.contains(kui_records::DeltaFlags::FULL) {
            self.slots.len()
        } else {
            0
        };
        (changed + reset) as u64 * HEADER_BYTES
    }

    /// The slab growths the last apply asked for: points, then headers;
    /// taken once.
    pub(crate) fn take_grows(&mut self) -> (Option<Grow>, Option<Grow>) {
        (self.grow.take(), self.headers_grow.take())
    }

    /// Whether the last apply placed points or changed a header.
    pub(crate) fn has_writes(&self) -> bool {
        !self.placed.is_empty() || !self.headers_dirty.is_empty()
    }

    /// Whether the last apply placed points in a block that a submission
    /// made so far may read.
    pub(crate) fn has_stale(&self, frame: Frame) -> bool {
        self.placed
            .iter()
            .any(|placed| self.slots[placed.index as usize].fresh_for != frame.fence.open())
    }

    /// Write the points the last apply placed, those `filter` selects,
    /// through `sink`; returns the bytes written.
    pub(crate) fn write_points(
        &mut self,
        delta: &FrameDelta,
        filter: Filter,
        frame: Frame,
        sink: &mut dyn Sink,
    ) -> u64 {
        let mut bytes = 0;
        for placed in &self.placed {
            let slot = &self.slots[placed.index as usize];
            let (Some(block), Some(write)) = (slot.block, delta.ranges().get(placed.at as usize))
            else {
                continue;
            };
            let fresh = slot.fresh_for == frame.fence.open();
            let wanted = match filter {
                Filter::All => true,
                Filter::Fresh => fresh,
                Filter::Stale => !fresh,
            };
            if !wanted {
                continue;
            }
            // Whole 16-byte units: a block holds an even count of points.
            let source = delta.range_bytes(write);
            sink.write(u64::from(block.first) * POINT_BYTES, source);
            bytes += source.len() as u64;
        }
        self.stats.point_bytes += bytes;
        bytes
    }

    /// Write the headers the last apply changed through `sink`; returns
    /// the bytes written.
    pub(crate) fn write_headers(&mut self, sink: &mut dyn Sink) -> u64 {
        let mut bytes = 0;
        for &index in &self.headers_dirty {
            let header = match self.slots.get(index as usize) {
                Some(slot) if slot.live() => header(slot),
                _ => [0; 4],
            };
            sink.write(
                u64::from(index) * HEADER_BYTES,
                bytemuck::cast_slice(&header),
            );
            bytes += HEADER_BYTES;
        }
        bytes
    }

    /// The end of an apply's writes: the placed list and headers start
    /// over.
    pub(crate) fn written(&mut self) {
        self.placed.clear();
        self.headers_dirty.clear();
    }

    /// The plot rows whose clip boxes changed since the last drawn frame,
    /// with `true` for a range gone from under the row; `None` when more
    /// changed than the list holds.
    pub(crate) fn damaged(&self) -> Option<&[(u32, bool)]> {
        (!self.damage_overflow).then_some(self.damaged.as_slice())
    }

    /// Whether a range of a node in the overlay band changed since the
    /// last drawn frame.
    pub(crate) const fn band_changed(&self) -> bool {
        self.band_changed
    }

    /// A frame drew the store as it is.
    pub(crate) fn drawn(&mut self) {
        self.damaged.clear();
        self.damage_overflow = false;
        self.band_changed = false;
    }
}

/// The block size for `count` points: a power of two, at least two, so a
/// block holds whole 16-byte units. 0 for none.
const fn block_for(count: u32) -> u32 {
    if count == 0 {
        0
    } else {
        let size = count.next_power_of_two();
        if size < 2 { 2 } else { size }
    }
}

/// A live range's header: where its block starts, the first point (0
/// until the ring), the count with the block size's power of two above it,
/// and the base's y.
fn header(slot: &Slot) -> [u32; 4] {
    let (first, order) = match slot.block {
        Some(block) => (block.first, block.capacity.trailing_zeros()),
        None => (0, 0),
    };
    [
        first,
        0,
        (slot.count & ((1 << COUNT_BITS) - 1)) | (order << COUNT_BITS),
        slot.base_y.to_bits(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upload::Fence;
    use kui_records::PropId;

    /// The series shader splits a header's third word where the store
    /// packs it.
    #[test]
    fn the_series_shader_reads_the_count_bits_the_store_packs() {
        let line = format!("const SERIES_COUNT_BITS: u32 = {COUNT_BITS}u;");
        assert!(crate::kinds::SERIES_WGSL.contains(&line), "{line}");
    }

    fn frame(done: u64, last: u64, in_place: bool) -> Frame {
        Frame {
            fence: Fence { done, last },
            in_place,
        }
    }

    fn id(index: u32, generation: u32) -> RangeId {
        RangeId::new(index, generation).expect("24-bit index")
    }

    fn delta(writes: &[(u32, u32, u32)], frees: &[(u32, u32)]) -> FrameDelta {
        let mut delta = FrameDelta::new();
        let plot = PropId::new(4, 1).expect("24-bit index");
        for &(index, generation, count) in writes {
            let points: Vec<[f32; 2]> = (0..count).map(|i| [i as f32, 1.0]).collect();
            delta
                .write_range(id(index, generation), plot, 0.5, &points, false)
                .expect("fits");
        }
        for &(index, generation) in frees {
            delta.free_range(id(index, generation));
        }
        delta
    }

    #[test]
    fn a_series_past_the_slab_grows_it_with_a_small_range_live() {
        let mut store = RangeStore::new(1 << 20, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(0, 1, 60)], &[]), now);
        store.written();
        // 5,000 points take a block of 8,192, more than the first slab
        // holds: the slab grows to fit it past the 64-point block.
        store.apply(&delta(&[(1, 1, 5000)], &[]), now);
        let stats = store.stats();
        assert_eq!(stats.no_room, 0, "the grown slab holds the block");
        assert_eq!((stats.live, stats.live_points), (2, 64 + 8192));
        assert_eq!(store.slots[1].count, 5000);
        let (grow, _) = store.take_grows();
        let grow = grow.expect("the points slab grew");
        assert_eq!(grow.records, 16_384);
        assert_eq!(grow.keep, FIRST_POINTS, "the old slab's points move over");
    }

    #[test]
    fn a_series_of_the_whole_cap_beside_another_grows_nothing_and_has_no_room() {
        let mut store = RangeStore::new(1 << 13, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(0, 1, 60)], &[]), now);
        store.written();
        // 5,000 points take a block of 8,192, the whole cap: a slab grown to
        // the cap would not hold it beside the 64-point block.
        store.apply(&delta(&[(1, 1, 5000)], &[]), now);
        assert_eq!(store.stats().no_room, 1);
        assert!(
            store.take_grows().0.is_none(),
            "no slab the cap allows holds it beside another"
        );
    }

    /// Each header write, as `(offset, bytes)`.
    #[derive(Default)]
    struct Headers(Vec<(u64, Vec<u8>)>);

    impl Sink for Headers {
        fn write(&mut self, offset: u64, bytes: &[u8]) {
            self.0.push((offset, bytes.to_vec()));
        }
    }

    fn headers(store: &mut RangeStore) -> Vec<(u64, Vec<u8>)> {
        let mut sink = Headers::default();
        store.write_headers(&mut sink);
        store.written();
        sink.0
    }

    #[test]
    fn a_freed_range_s_header_goes_up_zeroed() {
        let mut store = RangeStore::new(1 << 16, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(3, 1, 5)], &[]), now);
        let written = headers(&mut store);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].0, 48);
        assert_ne!(written[0].1, [0; 16], "a live range's header");
        store.apply(&delta(&[], &[(3, 1)]), now);
        assert_eq!(headers(&mut store), [(48, vec![0; 16])]);
    }

    #[test]
    fn a_full_delta_zeroes_every_live_range_s_header() {
        let mut store = RangeStore::new(1 << 16, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(5, 1, 5)], &[]), now);
        headers(&mut store);
        store.reset(now);
        assert_eq!(headers(&mut store), [(80, vec![0; 16])]);
    }

    #[test]
    fn a_range_past_the_headers_slab_grows_it_and_writes_its_header() {
        let mut store = RangeStore::new(1 << 16, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(70, 1, 5)], &[]), now);
        let (_, grow) = store.take_grows();
        assert!(grow.expect("the headers slab grew").records > 70);
        let written = headers(&mut store);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].0, 70 * HEADER_BYTES);
        assert_ne!(written[0].1, [0; 16], "a live range's header");
    }

    #[test]
    fn a_series_past_the_cap_grows_nothing_and_has_no_room() {
        let mut store = RangeStore::new(1 << 13, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(0, 1, 60)], &[]), now);
        store.written();
        // 10,000 points take a block of 16,384, past the 8,192-point cap: a
        // slab grown to the cap would still not hold it.
        store.apply(&delta(&[(1, 1, 10_000)], &[]), now);
        assert_eq!(store.stats().no_room, 1);
        assert!(
            store.take_grows().0.is_none(),
            "no slab the cap allows holds it"
        );
    }

    #[test]
    fn a_write_of_generation_zero_is_live_and_its_free_hands_the_block_back() {
        let mut store = RangeStore::new(1 << 16, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(2, 0, 5)], &[]), now);
        assert_eq!((store.stats().live, store.stats().live_points), (1, 8));
        store.written();
        store.apply(&delta(&[], &[(2, 0)]), now);
        assert_eq!((store.stats().live, store.stats().live_points), (0, 0));
    }

    #[test]
    fn block_sizes_are_even_powers_of_two() {
        assert_eq!([0, 1, 2, 3, 5, 1000].map(block_for), [0, 2, 2, 4, 8, 1024]);
    }

    #[test]
    fn a_free_releases_the_block_and_a_stale_write_is_refused() {
        let mut store = RangeStore::new(1 << 16, 8);
        let now = frame(0, 0, true);
        store.apply(&delta(&[(3, 1, 5)], &[]), now);
        assert_eq!(store.stats().live_points, 8);
        assert_eq!(store.stats().live, 1);
        store.written();
        store.apply(&delta(&[], &[(3, 1)]), now);
        assert_eq!(
            store.stats().live_points,
            0,
            "an in-place frame frees at once"
        );
        assert_eq!(store.stats().live, 0);
        store.written();
        store.apply(&delta(&[(3, 1, 5)], &[]), now);
        assert_eq!(store.stats().stale, 1, "a write of a freed generation");
        assert_eq!(store.stats().live, 0);
        store.apply(&delta(&[(3, 0, 5)], &[]), now);
        assert_eq!(store.stats().stale, 2, "a write of an older generation");
        store.apply(&delta(&[(3, 2, 5)], &[]), now);
        assert_eq!(store.stats().live, 1, "a newer generation is written");
        store.apply(&delta(&[], &[(3, 1)]), now);
        assert_eq!(store.stats().live, 1, "an older free leaves it");
    }

    #[test]
    fn a_held_frame_keeps_the_freed_block_until_it_is_done() {
        let mut store = RangeStore::new(1 << 16, 8);
        store.apply(&delta(&[(0, 1, 4)], &[]), frame(0, 0, true));
        store.written();
        // Submission 1 reads the block and is not done: the rewrite at
        // another size takes a fresh block, and the old one waits.
        let held = frame(0, 1, false);
        store.apply(&delta(&[(0, 1, 9)], &[]), held);
        let first = store.slots[0].block.expect("placed");
        assert_eq!(first.capacity, 16);
        assert_eq!(store.slots[0].fresh_for, held.fence.open());
        assert!(!store.has_stale(held), "a fresh block is written in place");
        assert_eq!(store.stats().live_points, 16);
        store.retire(1);
        store.written();
        // The same size again keeps the block, which submission 2 read.
        let busy = frame(1, 2, false);
        store.apply(&delta(&[(0, 1, 10)], &[]), busy);
        assert_eq!(store.slots[0].block, Some(first));
        assert!(store.has_stale(busy), "a block already read is staged");
    }

    #[test]
    fn a_header_packs_the_count_and_the_block_size() {
        let mut store = RangeStore::new(1 << 16, 8);
        store.apply(&delta(&[(70, 1, 5)], &[]), frame(0, 0, true));
        assert_eq!(store.take_grows().1.map(|grow| grow.records), Some(128));
        let slot = store.slots[70];
        let block = slot.block.expect("placed");
        assert_eq!(
            header(&slot),
            [block.first, 0, 5 | (3 << COUNT_BITS), 0.5f32.to_bits()]
        );
    }
}
