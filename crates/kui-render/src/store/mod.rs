//! The window's retained store: which segments are live, where each kind's
//! records sit in its slab, the draw list, and the row table.
//!
//! - **Blocks.** Each kind's slab is split by a buddy allocator into
//!   power-of-two size classes from 1 to 64k records, with dedicated
//!   blocks (rounded to 1,024 records) above (`alloc`, `blocks`). A
//!   segment's records of one kind sit back to back in one block, in run
//!   order. A rewrite in the same class is copied into the same block; one
//!   that changes class moves to a new block (counted).
//! - **Fence-retired frees.** A freed block is reusable only once no
//!   submission that may read it is running: at once on a frame that
//!   writes in place (the GPU is idle), else once the frame being built is
//!   done. A block handed out from such space is *fresh*: no submission
//!   made so far reads it, so its writes go in place even on a staged
//!   frame.
//! - **The budget** (`budget`): retained blocks are capped in bytes per
//!   window; past the cap a segment's records take its kind's transient
//!   region, counted.
//! - **RESYNC** (`resync`): a FULL delta drops every block and rebuilds.
//!
//! Painter's order is the segments' layer, then order key, then index, then
//! run order inside a segment. The draw list merges runs that are adjacent
//! both in painter's order and in their kind's slab. Its order is sorted
//! again only when the live set, a key or a layer changes, and its ranges
//! are walked again only when a block or a run's size changes, so a steady
//! frame's encode walks the draws, not the segments.

mod alloc;
mod blocks;
mod budget;
mod resync;
mod rows;
mod segments;

use kui_records::{FrameDelta, KindId, Layer, Run};

use alloc::{KindAlloc, capacity_for};
use budget::{Budget, Transient};
pub(crate) use resync::Resync;
pub(crate) use rows::Rows;
use segments::{Part, Place, RunInfo, SegmentTable};

use crate::kinds::{DRAWN, slot};
use crate::upload::{Fence, Sink};

/// The most records a kind's slab addresses. Record indices stay below
/// 2^24, so bits 24 to 31 of a draw's first instance never carry a record
/// index. Bit 31 is kept free for ring-retained scroll containers: each of
/// their draws will name one of the container's two wrap rows there, and
/// `fetch_index` (shaders/common.wgsl) will mask it off.
pub(crate) const MAX_RECORDS: u32 = 1 << 24;

/// Each drawn kind's record size in bytes.
const SIZES: [usize; DRAWN.len()] = {
    let mut sizes = [0; DRAWN.len()];
    let mut slot = 0;
    while slot < DRAWN.len() {
        sizes[slot] = DRAWN[slot].record_size();
        slot += 1;
    }
    sizes
};

/// One range of a kind's slab to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrawRange {
    /// The kind's slot in [`DRAWN`].
    pub(crate) slot: u8,
    /// The first record, which is the draw's first instance: below
    /// [`MAX_RECORDS`], so its bit 31 stays free for a wrap row.
    pub(crate) first: u32,
    pub(crate) count: u32,
}

/// Cumulative store counters, and gauges of what it holds now.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    /// Record bytes written to the slabs and transient regions.
    pub record_bytes: u64,
    /// Segment parts placed in a transient region: past the budget or with
    /// no block free (drawn, not retained).
    pub over_budget: u64,
    /// Segment parts that fit nowhere (not drawn).
    pub not_drawn: u64,
    /// Rewrites that changed size class and so moved to a new block.
    pub moves: u64,
    /// Rewrites copied into the block they already had.
    pub rewrites_in_place: u64,
    /// Blocks handed out.
    pub allocs: u64,
    /// Blocks freed.
    pub frees: u64,
    /// Records of kinds this renderer does not draw yet (skipped).
    pub unsupported_records: u64,
    /// Runs and row writes naming a row past the row table (skipped).
    pub row_out_of_range: u64,
    /// Draw-list order sorts (the live set, a key or a layer changed).
    pub sorts: u64,
    /// Draw-list range walks (any structural change).
    pub rebuilds: u64,
    /// FULL deltas applied: transition frames.
    pub fulls: u64,
    /// Of those, the ones that rebuilt lost slab contents.
    pub recoveries: u64,
    /// The largest FULL delta's arena, in bytes.
    pub largest_full_bytes: u64,
    /// Run-table compactions.
    pub compactions: u64,
    /// Transient-region packs.
    pub packs: u64,
    /// Segment table, run table or draw list grows past their reservation.
    pub table_grows: u64,
    /// Staged frames that waited for the GPU because their delta could
    /// free more blocks than the free queue had room for (also counted in
    /// the uploads' `upload_waits`).
    pub free_queue_waits: u64,
    /// Gauge: live segments.
    pub live_segments: u32,
    /// Gauge: rows in the segment table (one past the largest index).
    pub table_len: u32,
    /// Gauge: runs held, garbage included.
    pub runs_held: u32,
    /// Gauge: bytes of allocated blocks (class rounding included).
    pub live_bytes: u64,
    /// Gauge: bytes of freed blocks waiting for their submission.
    pub retiring_bytes: u64,
    /// Gauge: the slabs' high-water mark, in bytes: the highest block end
    /// ever handed out, summed over kinds.
    pub high_water_bytes: u64,
    /// Gauge: live bytes in the transient regions.
    pub transient_bytes: u64,
    /// The budget, in bytes.
    pub budget_bytes: u64,
}

/// A store's capacities.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StoreConfig {
    /// Records each drawn kind's retained space holds, by slot.
    pub(crate) records: [u32; DRAWN.len()],
    /// Records each kind's transient region holds, above the retained ones.
    pub(crate) transient: u32,
    pub(crate) segments: u32,
    pub(crate) runs: u32,
    pub(crate) max_rows: u32,
    pub(crate) budget_bytes: u64,
    /// Freed blocks each kind can hold waiting for their submission.
    pub(crate) pending: usize,
}

/// The frame a change is made in.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frame {
    pub(crate) fence: Fence,
    /// The frame writes in place: every submission so far is complete.
    pub(crate) in_place: bool,
}

impl Frame {
    /// The submission a block freed now may still be read by: none on a
    /// frame that writes in place, else the frame being built (its staged
    /// copies may write the block).
    const fn reader(self) -> u64 {
        if self.in_place { 0 } else { self.fence.open() }
    }
}

/// Which parts a write pass writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    /// Every retained part: an in-place frame.
    All,
    /// Fresh parts only: no submission made so far reads them.
    Fresh,
    /// The others: staged on a staged frame.
    Stale,
}

/// The records a delta's segment writes placed in retained blocks, by kind
/// slot: a kind with none has nothing for [`Store::write_records`] to
/// write.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Placed {
    /// Every retained record.
    pub(crate) records: [u32; DRAWN.len()],
    /// Of those, the ones in blocks that are not fresh: on a staged frame
    /// only these are staged, so a kind with none opens no staged batch.
    pub(crate) stale: [u32; DRAWN.len()],
}

/// The kind slot and drawability of a run, without counting.
fn drawn_slot(run: &Run, max_rows: u32) -> Option<usize> {
    let slot = slot(run.kind)?;
    (run.count > 0 && run.row < max_rows).then_some(slot)
}

/// Runs of `(kind, count)` with neighbours of one kind merged.
fn stretches(runs: impl Iterator<Item = (KindId, u32)>) -> impl Iterator<Item = (KindId, u32)> {
    let mut runs = runs.peekable();
    std::iter::from_fn(move || {
        let (kind, mut count) = runs.next()?;
        while let Some(&(next, more)) = runs.peek()
            && next == kind
        {
            count += more;
            runs.next();
        }
        Some((kind, count))
    })
}

/// The segment table, each kind's blocks, and the draw list.
pub(crate) struct Store {
    table: SegmentTable,
    allocs: [KindAlloc; DRAWN.len()],
    transient: [Transient; DRAWN.len()],
    /// The pre-pack copy of a transient region, reserved at its size.
    scratch: Vec<u8>,
    budget: Budget,
    /// Live segments as (layer, key, index), sorted when `order_dirty`.
    order: Vec<(Layer, u64, u32)>,
    draws: Vec<DrawRange>,
    order_dirty: bool,
    ranges_dirty: bool,
    max_rows: u32,
    pub(crate) resync: Resync,
    stats: StoreStats,
}

impl Store {
    pub(crate) fn new(config: StoreConfig) -> Self {
        let segments = config.segments as usize;
        let transient = config.transient;
        let records = config
            .records
            .map(|records| records.min(MAX_RECORDS - transient));
        let largest = SIZES.iter().max().copied().unwrap_or(0);
        Self {
            table: SegmentTable::new(segments, config.runs as usize),
            allocs: std::array::from_fn(|slot| KindAlloc::new(records[slot], config.pending)),
            transient: std::array::from_fn(|slot| {
                Transient::new(records[slot], transient, SIZES[slot])
            }),
            scratch: Vec::with_capacity(transient as usize * largest),
            budget: Budget::new(config.budget_bytes),
            order: Vec::with_capacity(segments),
            draws: Vec::with_capacity(segments),
            order_dirty: false,
            ranges_dirty: false,
            max_rows: config.max_rows,
            resync: Resync::default(),
            stats: StoreStats {
                budget_bytes: config.budget_bytes,
                ..StoreStats::default()
            },
        }
    }

    /// The counters, with the gauges read now.
    pub(crate) fn stats(&self) -> StoreStats {
        let mut stats = StoreStats {
            fulls: self.resync.fulls,
            recoveries: self.resync.recoveries,
            largest_full_bytes: self.resync.largest_full,
            compactions: self.table.compactions,
            table_grows: self.table.grows + self.stats.table_grows,
            live_segments: self.table.live(),
            table_len: self.table.len() as u32,
            runs_held: self.table.runs_held() as u32,
            ..self.stats
        };
        for (slot, alloc) in self.allocs.iter().enumerate() {
            let size = SIZES[slot] as u64;
            stats.allocs += alloc.stats.allocs;
            stats.frees += alloc.stats.frees;
            stats.live_bytes += alloc.live_records() * size;
            stats.retiring_bytes += alloc.retiring_records() * size;
            stats.high_water_bytes += u64::from(alloc.high_water()) * size;
            stats.transient_bytes += u64::from(self.transient[slot].live()) * size;
            stats.packs += self.transient[slot].packs;
        }
        stats
    }

    /// Bytes the budget counts as held: live and retiring blocks.
    fn held(&self) -> u64 {
        self.allocs
            .iter()
            .zip(SIZES)
            .map(|(alloc, size)| (alloc.live_records() + alloc.retiring_records()) * size as u64)
            .sum()
    }

    /// The window waited for the GPU to make room in the free queue.
    pub(crate) const fn count_free_queue_wait(&mut self) {
        self.stats.free_queue_waits += 1;
    }

    /// Hand back every freed block whose submission is done.
    pub(crate) fn retire(&mut self, fence: Fence) {
        for alloc in &mut self.allocs {
            alloc.retire(fence.done);
        }
    }

    /// The fewest frees any kind can still queue.
    pub(crate) fn free_room(&self) -> usize {
        self.allocs
            .iter()
            .map(KindAlloc::pending_room)
            .min()
            .unwrap_or(usize::MAX)
    }

    /// With the delta's arena, the most bytes the transient regions can
    /// write this apply: each region is written up to its cursor, which
    /// only records placed there from the arena (not written to retained
    /// blocks) can move past where it stands now.
    pub(crate) fn transient_bound(&self) -> u64 {
        self.transient
            .iter()
            .map(|region| region.upload().len() as u64)
            .sum()
    }

    /// Drop every segment and block: the start of a FULL delta. A block
    /// any submission so far, or the frame being built, may read is not
    /// handed out fresh until that submission is done.
    pub(crate) fn reset(&mut self, frame: Frame) {
        for alloc in &mut self.allocs {
            alloc.reset(frame.reader());
        }
        for region in &mut self.transient {
            region.clear();
        }
        self.table.clear();
        self.order_dirty = true;
        self.ranges_dirty = true;
    }

    /// Free a segment's part.
    fn release(
        allocs: &mut [KindAlloc; DRAWN.len()],
        transient: &mut [Transient; DRAWN.len()],
        slot: usize,
        part: Part,
        frame: Frame,
    ) {
        match part.place {
            Place::Retained(block) => allocs[slot].free(block, frame.reader()),
            Place::Transient { .. } => transient[slot].drop_span(part.used),
            Place::None => {}
        }
    }

    /// Apply a delta's removals: each removes what is live at its index
    /// with a generation not newer than its own.
    pub(crate) fn apply_removals(&mut self, delta: &FrameDelta, frame: Frame) {
        for id in delta.removed() {
            let index = id.index() as usize;
            let Some(segment) = self.table.get_mut(index) else {
                continue;
            };
            if !segment.live || segment.generation > id.generation() {
                continue;
            }
            let parts = std::mem::take(&mut segment.parts);
            for (slot, part) in parts.into_iter().enumerate() {
                Self::release(&mut self.allocs, &mut self.transient, slot, part, frame);
            }
            self.table.clear_runs(index);
            self.table.set_live(index, false);
            self.order_dirty = true;
        }
    }

    /// Place a delta's segment writes: their runs, and a block (or a
    /// transient span) per kind. Transient records are copied here; retained
    /// ones by [`Self::write_records`]. Returns the records the writes
    /// placed in retained blocks.
    pub(crate) fn place(&mut self, delta: &FrameDelta, frame: Frame) -> Placed {
        let mut placed = Placed::default();
        for write in delta.segments() {
            let runs = delta.runs_of(write);
            let mut totals = [0u32; DRAWN.len()];
            let mut drawn = 0;
            for run in runs {
                if slot(run.kind).is_none() {
                    self.stats.unsupported_records += u64::from(run.count);
                } else if run.row >= self.max_rows {
                    self.stats.row_out_of_range += 1;
                }
                if let Some(slot) = drawn_slot(run, self.max_rows) {
                    totals[slot] += run.count;
                    drawn += 1;
                }
            }
            let index = write.id.index() as usize;
            let segment = self.table.row(index);
            let was_live = segment.live;
            if !was_live || segment.key != write.order_key || segment.layer != write.layer {
                self.order_dirty = true;
            }
            segment.generation = write.id.generation();
            segment.key = write.order_key;
            segment.layer = write.layer;
            segment.root_row = write.root_row.get();
            segment.clip_group = write.clip_group;
            self.table.set_live(index, true);
            self.place_runs(index, runs, drawn);
            for (slot, &need) in totals.iter().enumerate() {
                self.place_part(index, slot, need, frame);
                let part = self.table.rows()[index].parts[slot];
                if let Place::Retained(_) = part.place {
                    placed.records[slot] += need;
                    if part.fresh_for != frame.fence.open() {
                        placed.stale[slot] += need;
                    }
                }
            }
            for (slot, &need) in totals.iter().enumerate() {
                if let Place::Transient { first } = self.table.rows()[index].parts[slot].place {
                    self.copy_transient(delta, runs, slot, first, need);
                }
            }
        }
        placed
    }

    /// Store a write's drawable runs, noting whether the draw list's ranges
    /// change: they do when the segment's sequence of kinds, with the
    /// records of each stretch of one kind, changes (a split of one kind's
    /// records into runs by row changes no draw).
    fn place_runs(&mut self, index: usize, runs: &[Run], drawn: usize) {
        let max_rows = self.max_rows;
        let new = runs
            .iter()
            .filter(|run| drawn_slot(run, max_rows).is_some())
            .map(|run| (run.kind, run.count));
        let old = self
            .table
            .runs_of(index)
            .iter()
            .map(|run| (run.kind, run.count));
        if !stretches(old).eq(stretches(new)) {
            self.ranges_dirty = true;
        }
        let slots = self.table.replace_runs(index, drawn);
        let mut at = 0;
        for run in runs {
            if drawn_slot(run, max_rows).is_some() {
                slots[at] = RunInfo {
                    bounds: run.bounds,
                    count: run.count,
                    row: run.row,
                    pad: run.pad,
                    kind: run.kind,
                };
                at += 1;
            }
        }
    }

    /// Give the segment at `index` room for `need` records of the kind in
    /// `slot`: its block when the class is unchanged, else a new block, or a
    /// transient span past the budget.
    fn place_part(&mut self, index: usize, slot: usize, need: u32, frame: Frame) {
        let part = self.table.rows()[index].parts[slot];
        if let Place::Retained(block) = part.place
            && need > 0
            && capacity_for(need) == block.capacity
        {
            if part.used != need {
                self.ranges_dirty = true;
            }
            self.table.rows_mut()[index].parts[slot].used = need;
            self.stats.rewrites_in_place += 1;
            return;
        }
        if part.place != Place::None {
            if need > 0 {
                self.stats.moves += 1;
            }
            Self::release(&mut self.allocs, &mut self.transient, slot, part, frame);
            // Off the table before a pack walks it.
            self.table.rows_mut()[index].parts[slot] = Part::default();
            self.ranges_dirty = true;
        }
        let mut placed = Part::default();
        if need > 0 {
            self.ranges_dirty = true;
            let bytes = u64::from(capacity_for(need)) * SIZES[slot] as u64;
            let retained = if self.budget.admits(self.held(), bytes) {
                self.allocs[slot].alloc(need, frame.fence.done)
            } else {
                None
            };
            placed = match retained {
                Some((block, fresh)) => Part {
                    place: Place::Retained(block),
                    used: need,
                    fresh_for: if fresh { frame.fence.open() } else { 0 },
                },
                None => self.place_transient(slot, need),
            };
        }
        self.table.rows_mut()[index].parts[slot] = placed;
    }

    /// A span of the kind's transient region, packed first when needed, or
    /// nothing (counted) when the region is full.
    fn place_transient(&mut self, slot: usize, need: u32) -> Part {
        let region = &self.transient[slot];
        if !region.fits(need) {
            self.stats.not_drawn += 1;
            return Part::default();
        }
        if !region.fits_now(need) {
            self.pack(slot);
        }
        self.stats.over_budget += 1;
        Part {
            place: Place::Transient {
                first: self.transient[slot].take(need),
            },
            used: need,
            fresh_for: 0,
        }
    }

    /// Pack the kind's transient region: one pass over the table.
    fn pack(&mut self, slot: usize) {
        let region = &mut self.transient[slot];
        region.begin_pack(&mut self.scratch);
        for segment in self.table.rows_mut() {
            let part = &mut segment.parts[slot];
            if let Place::Transient { first } = part.place {
                let first = region.repack(&self.scratch, first, part.used);
                part.place = Place::Transient { first };
            }
        }
        self.ranges_dirty = true;
    }

    /// Copy a write's records of the kind in `slot` into its transient
    /// span.
    fn copy_transient(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        slot: usize,
        first: u32,
        need: u32,
    ) {
        let span = self.transient[slot].span_mut(first, need);
        let mut at = 0;
        for run in runs {
            if drawn_slot(run, self.max_rows) == Some(slot) {
                let bytes = delta.run_bytes(run);
                span[at..at + bytes.len()].copy_from_slice(bytes);
                at += bytes.len();
            }
        }
        self.stats.record_bytes += at as u64;
    }

    /// Write a delta's retained records of the kind in `slot` that `filter`
    /// selects through `sink`; returns the bytes written.
    pub(crate) fn write_records(
        &mut self,
        delta: &FrameDelta,
        slot: usize,
        filter: Filter,
        frame: Frame,
        sink: &mut dyn Sink,
    ) -> u64 {
        let size = SIZES[slot] as u64;
        let mut bytes = 0;
        for write in delta.segments() {
            let Some(segment) = self.table.get(write.id.index() as usize) else {
                continue;
            };
            let part = segment.parts[slot];
            let Place::Retained(block) = part.place else {
                continue;
            };
            let fresh = part.fresh_for == frame.fence.open();
            let wanted = match filter {
                Filter::All => true,
                Filter::Fresh => fresh,
                Filter::Stale => !fresh,
            };
            if !wanted {
                continue;
            }
            let mut at = u64::from(block.first) * size;
            for run in delta.runs_of(write) {
                if drawn_slot(run, self.max_rows) == Some(slot) {
                    let source = delta.run_bytes(run);
                    sink.write(at, source);
                    at += source.len() as u64;
                    bytes += source.len() as u64;
                }
            }
        }
        self.stats.record_bytes += bytes;
        bytes
    }

    /// The kind in `slot`'s transient region when its GPU copy is behind:
    /// its slab offset and bytes. Marks it written.
    pub(crate) fn take_transient(&mut self, slot: usize) -> Option<(u64, &[u8])> {
        let region = &mut self.transient[slot];
        if !std::mem::take(&mut region.dirty) || region.upload().is_empty() {
            return None;
        }
        region.bytes_written += region.upload().len() as u64;
        Some((region.slab_offset(), region.upload()))
    }

    /// Apply a delta's order-key edits: each applies only to the live
    /// segment of its generation.
    pub(crate) fn apply_order(&mut self, delta: &FrameDelta) {
        for edit in delta.order_edits() {
            if let Some(segment) = self.table.get_mut(edit.id.index() as usize)
                && segment.live
                && segment.generation == edit.id.generation()
                && segment.key != edit.key
            {
                segment.key = edit.key;
                self.order_dirty = true;
            }
        }
    }

    /// The draw list, sorted and walked again first if the structure
    /// changed.
    pub(crate) fn draws(&mut self) -> &[DrawRange] {
        if self.order_dirty {
            self.sort();
        }
        if self.ranges_dirty {
            self.rebuild();
        }
        &self.draws
    }

    fn sort(&mut self) {
        self.order_dirty = false;
        self.ranges_dirty = true;
        self.stats.sorts += 1;
        self.order.clear();
        for (index, segment) in self.table.rows().iter().enumerate() {
            if segment.live {
                self.order.push((segment.layer, segment.key, index as u32));
            }
        }
        // Unstable sort allocates nothing; the index breaks key ties.
        self.order
            .sort_unstable_by_key(|&(layer, key, index)| (layer as u8, key, index));
    }

    fn rebuild(&mut self) {
        self.ranges_dirty = false;
        self.stats.rebuilds += 1;
        self.draws.clear();
        for &(_, _, index) in &self.order {
            let index = index as usize;
            let parts = self.table.rows()[index].parts;
            let mut offsets = [0u32; DRAWN.len()];
            for run in self.table.runs_of(index) {
                let Some(slot) = slot(run.kind) else { continue };
                let offset = offsets[slot];
                offsets[slot] += run.count;
                let base = match parts[slot].place {
                    Place::Retained(block) => block.first,
                    Place::Transient { first } => self.transient[slot].base + first,
                    Place::None => continue,
                };
                let first = base + offset;
                match self.draws.last_mut() {
                    Some(last)
                        if last.slot as usize == slot && last.first + last.count == first =>
                    {
                        last.count += run.count;
                    }
                    _ => {
                        // Reserved at one draw per segment; kinds that
                        // alternate within a segment can need more.
                        let grows = self.draws.len() == self.draws.capacity();
                        self.stats.table_grows += u64::from(grows);
                        self.draws.push(DrawRange {
                            slot: slot as u8,
                            first,
                            count: run.count,
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
