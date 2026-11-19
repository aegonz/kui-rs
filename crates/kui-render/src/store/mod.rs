//! The window's store: which segments are live, where their records sit in
//! the slab, the draw list, and the row table.
//!
//! The segment table is dense by `SegmentId` index. Painter's order is the
//! segments' order keys, then run order inside a segment; with one kind,
//! each segment's runs sit back to back in its block, so a segment is one
//! range of the slab. The draw list merges ranges that are adjacent both in
//! painter's order and in the slab, and is rebuilt only when the structure
//! changes (a segment added, removed, moved, resized or re-keyed), so a
//! steady frame's encode walks the draws, not the segments.

mod rows;
mod slab;

use kui_records::{DeltaFlags, FrameDelta, KindId, Run, SegmentWrite};

pub(crate) use rows::Rows;
use slab::Blocks;
pub(crate) use slab::MAX_RECORDS;

use crate::upload::Sink;

const QUAD_SIZE: u64 = KindId::Quad.record_size() as u64;

/// One range of the quad slab to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrawRange {
    /// The first record, which is the draw's first instance: below
    /// [`MAX_RECORDS`], so its bit 31 stays free for a wrap row.
    pub(crate) first: u32,
    pub(crate) count: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Segment {
    generation: u32,
    live: bool,
    key: u64,
    /// The block's first record and capacity (0: no block).
    block: u32,
    capacity: u32,
    /// The records written into the block.
    count: u32,
}

/// Cumulative store counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    /// Record bytes handed to the upload path.
    pub record_bytes: u64,
    /// Segments that did not fit in the slab (drawn as empty).
    pub over_budget: u64,
    /// Blocks left behind by a rewrite that outgrew its block.
    pub blocks_abandoned: u64,
    /// Records of kinds this renderer does not draw yet (skipped).
    pub unsupported_records: u64,
    /// Runs and row writes naming a row past the row table (skipped).
    pub row_out_of_range: u64,
    /// Draw-list rebuilds (structural frames).
    pub rebuilds: u64,
}

/// The segment table and the draw list.
pub(crate) struct Store {
    segments: Vec<Segment>,
    order: Vec<(u64, u32)>,
    draws: Vec<DrawRange>,
    dirty: bool,
    blocks: Blocks,
    max_rows: u32,
    pub(crate) stats: StoreStats,
}

impl Store {
    pub(crate) fn new(max_quads: u32, max_segments: u32, max_rows: u32) -> Self {
        let segments = max_segments as usize;
        Self {
            segments: Vec::with_capacity(segments),
            order: Vec::with_capacity(segments),
            draws: Vec::with_capacity(segments),
            dirty: false,
            blocks: Blocks::new(max_quads),
            max_rows,
            stats: StoreStats::default(),
        }
    }

    /// Drop every segment and block: the start of a FULL delta.
    pub(crate) fn reset(&mut self) {
        for segment in &mut self.segments {
            *segment = Segment::default();
        }
        self.blocks.reset();
        self.dirty = true;
    }

    /// Apply a delta's removals: each removes what is live at its index
    /// with a generation not newer than its own.
    pub(crate) fn apply_removals(&mut self, delta: &FrameDelta) {
        for id in delta.removed() {
            if let Some(segment) = self.segments.get_mut(id.index() as usize)
                && segment.live
                && segment.generation <= id.generation()
            {
                segment.live = false;
                self.dirty = true;
            }
        }
    }

    /// Apply a delta's segment writes, writing their records through
    /// `sink`; returns the record bytes written.
    pub(crate) fn apply_writes(&mut self, delta: &FrameDelta, sink: &mut dyn Sink) -> u64 {
        let mut bytes = 0;
        for write in delta.segments() {
            bytes += self.apply_write(delta, write, sink);
        }
        self.stats.record_bytes += bytes;
        bytes
    }

    fn drawable(&mut self, run: &Run) -> bool {
        if run.kind != KindId::Quad {
            self.stats.unsupported_records += u64::from(run.count);
            false
        } else if run.row >= self.max_rows {
            self.stats.row_out_of_range += 1;
            false
        } else {
            true
        }
    }

    fn apply_write(
        &mut self,
        delta: &FrameDelta,
        write: &SegmentWrite,
        sink: &mut dyn Sink,
    ) -> u64 {
        let runs = delta.runs_of(write);
        let mut total = 0u32;
        for run in runs {
            if self.drawable(run) {
                total += run.count;
            }
        }
        let index = write.id.index() as usize;
        if index >= self.segments.len() {
            // Grows only on a structural frame, past the reserved length.
            self.segments.resize(index + 1, Segment::default());
        }
        let segment = &mut self.segments[index];
        let before = *segment;
        if total > segment.capacity {
            if segment.capacity > 0 {
                self.stats.blocks_abandoned += 1;
            }
            if let Some(first) = self.blocks.alloc(total) {
                segment.block = first;
                segment.capacity = total;
            } else {
                self.stats.over_budget += 1;
                segment.capacity = 0;
                total = 0;
            }
        }
        *segment = Segment {
            generation: write.id.generation(),
            live: true,
            key: write.order_key,
            count: total,
            ..*segment
        };
        let segment = *segment;
        if !before.live
            || before.key != segment.key
            || before.count != segment.count
            || before.block != segment.block
        {
            self.dirty = true;
        }
        if total == 0 {
            return 0;
        }
        let mut at = u64::from(segment.block) * QUAD_SIZE;
        let mut bytes = 0;
        for run in runs {
            if run.kind == KindId::Quad && run.row < self.max_rows {
                let source = delta.run_bytes(run);
                sink.write(at, source);
                at += source.len() as u64;
                bytes += source.len() as u64;
            }
        }
        bytes
    }

    /// Apply a delta's order-key edits: each applies only to the live
    /// segment of its generation.
    pub(crate) fn apply_order(&mut self, delta: &FrameDelta) {
        for edit in delta.order_edits() {
            if let Some(segment) = self.segments.get_mut(edit.id.index() as usize)
                && segment.live
                && segment.generation == edit.id.generation()
                && segment.key != edit.key
            {
                segment.key = edit.key;
                self.dirty = true;
            }
        }
    }

    /// Whether `delta` drops everything first.
    pub(crate) fn is_full(delta: &FrameDelta) -> bool {
        delta.flags.contains(DeltaFlags::FULL)
    }

    /// The draw list, rebuilt first if the structure changed.
    pub(crate) fn draws(&mut self) -> &[DrawRange] {
        if self.dirty {
            self.rebuild();
        }
        &self.draws
    }

    fn rebuild(&mut self) {
        self.dirty = false;
        self.stats.rebuilds += 1;
        self.order.clear();
        for (index, segment) in self.segments.iter().enumerate() {
            if segment.live && segment.count > 0 {
                self.order.push((segment.key, index as u32));
            }
        }
        // Unstable sort allocates nothing; the index breaks key ties.
        self.order.sort_unstable();
        self.draws.clear();
        for &(_, index) in &self.order {
            let segment = self.segments[index as usize];
            match self.draws.last_mut() {
                Some(last) if last.first + last.count == segment.block => {
                    last.count += segment.count;
                }
                _ => self.draws.push(DrawRange {
                    first: segment.block,
                    count: segment.count,
                }),
            }
        }
    }
}
