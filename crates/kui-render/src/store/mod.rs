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
//! - **Slab growth.** A kind whose retained space has no block for a
//!   segment the budget admits, or whose transient region is too small,
//!   grows: the store takes the larger space at once and tells the window
//!   ([`Store::take_grows`]), which makes the larger slab, copies the old
//!   one into it on the GPU and rebuilds the bind group before any record
//!   is written (a transition frame, counted `slab_grows`). Only past a
//!   slab's hard limit (2^24 records, or the device's binding size) is a
//!   segment not drawn, counted `not_drawn`.
//! - **RESYNC** (`resync`): a FULL delta drops every block and rebuilds.
//!
//! Painter's order is the segments' layer, then order key, then index, then
//! run order inside a segment. The painter list holds every kept run in
//! that order with its first record and count, for the encode (layers and
//! draw lists, `encode`). Effect runs are kept as barriers: they draw
//! nothing yet, and split the encode into passes. The list's order is
//! sorted again only when the live set, a key or a layer changes, and it
//! is walked again only when that happens or a compaction renumbers the
//! runs. A segment whose run count changes has its entries spliced in
//! place, the entries after it moved as one block (F-771); a block that
//! moves updates only its own segment's entries.

mod alloc;
mod blocks;
mod budget;
mod ranges;
mod resync;
mod rows;
mod segments;

use kui_records::{
    EMITTER_REBASE_INTERVAL_NS, EmitterRec, FrameDelta, KindId, Layer, OrderEdit, QuadRec, Run,
    SegmentWrite, flags,
};

use alloc::{KindAlloc, capacity_for};
use budget::{Budget, Transient};
pub use ranges::RangeStoreStats;
pub(crate) use ranges::{
    FIRST_HEADERS, FIRST_POINTS, HEADER_BYTES, MAX_POINTS, POINT_BYTES, RangeStore,
};
pub(crate) use resync::Resync;
pub(crate) use rows::{Rows, compose, map_box, viewport};
pub(crate) use segments::{NO_CONTAINER, RunInfo};
use segments::{Part, Place, SegmentTable, UNSORTED};

use crate::kinds::{ALL_KINDS, CHART_FREE, DRAWN, SERIES, series_pipe, slot, slot_in};
use crate::upload::{Fence, Sink};

/// The most records a kind's slab addresses. Record indices stay below
/// 2^24, so bits 24 to 31 of a draw's first instance never carry a record
/// index. Bit 31 is kept free for ring-retained scroll containers: each of
/// their draws will name one of the container's two wrap rows there, and
/// `fetch_index` (shaders/common.wgsl) will mask it off.
pub(crate) const MAX_RECORDS: u32 = 1 << 24;

// `Segment::kinds` holds a bit per drawn kind, and `Store::place` has a
// single-kind arm for each: a new kind adds its arm there.
const _: () = assert!(
    DRAWN.len() == 4,
    "give the new kind its arm in Store::place"
);
const _: () = assert!(
    DRAWN.len() <= u8::BITS as usize,
    "Segment::kinds holds a bit per kind"
);

/// The fewest records a kind's retained space is first made with, when it
/// starts with none (series draws: 12 KiB, only in a window that draws a
/// chart).
const FIRST_RECORDS: u32 = 256;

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

/// A painter-list entry's slot when it is an effect barrier, not a draw.
pub(crate) const BARRIER: u8 = u8::MAX;

/// A band painter-list entry's slot when it is an overlay-band emitter
/// (`KindId::Emitter`, drawn exclusively in the composite pass).
pub(crate) const EMITTER: u8 = u8::MAX - 1;

/// Size in bytes of one [`EmitterRec`] record.
const EMITTER_RECORD_SIZE: usize = size_of::<EmitterRec>();

/// A run's class bits: how its draw draws it ([`Run::SLIM`]: which
/// pipeline; [`Run::NO_INSET`]: which strip), not where.
pub(crate) const CLASS: u8 = Run::SLIM | Run::NO_INSET;

/// [`CLASS`] together with [`Run::SERIES_PIPE`]: the four contiguous bits
/// (`SLIM | SERIES_LINE | SERIES_AREA | NO_INSET`) that affect painter
/// entries (`PRun::class`, `PRun::pipe`) without affecting geometry or
/// exactness. Keeping them contiguous means both `CLASS_AND_PIPE` and
/// `!CLASS_AND_PIPE` encode as single logical immediates on aarch64.
pub(crate) const CLASS_AND_PIPE: u8 = CLASS | Run::SERIES_PIPE;
const _: () = assert!(
    CLASS_AND_PIPE == 0b0011_1100,
    "CLASS_AND_PIPE stays a contiguous four-bit mask"
);

/// A footprint a run no longer has: its container and the box, in the
/// container's units.
pub(crate) type Vacated = (u32, [f32; 4]);

/// The damage notes each list holds ([`Store::damage_notes`]): past them
/// the frame is full damage. A frame with more than 256 boxes is full
/// damage anyway (`encode::damage`).
pub(crate) const DAMAGE_NOTES: usize = 1024;

/// Where a run drew that it no longer draws: its row, bounds and
/// device-pixel pad, so its old box is its bounds under the row as the
/// last drawn frame read it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Gone {
    pub(crate) row: u32,
    pub(crate) bounds: [f32; 4],
    pub(crate) pad: f32,
}

/// For damage, since the last drawn frame ([`Store::drawn`]): the drawn
/// runs removed, replaced by runs of another shape, or moved in painter's
/// order by an order edit or by a rekey that fell back to one (their old
/// boxes), and the segments written (their runs' new boxes). Only these
/// notes damage anything: an edit that notes nothing (an order key set to
/// the value it has, or one for a stale generation) leaves the picture as
/// it is. A key changed by an order edit, or by a rekey that fell back to
/// one, notes its runs gone, whether or not painter's order moves; a
/// rekey that keeps the order notes nothing. Reserved at
/// [`DAMAGE_NOTES`]; past either, `overflow`, and the frame is full
/// damage. Taken only while `on` ([`Store::set_noting`]).
#[derive(Debug)]
struct Notes {
    gone: Vec<Gone>,
    written: Vec<u32>,
    overflow: bool,
    on: bool,
}

impl Notes {
    fn new() -> Self {
        Self {
            gone: Vec::with_capacity(DAMAGE_NOTES),
            written: Vec::with_capacity(DAMAGE_NOTES),
            overflow: false,
            on: false,
        }
    }

    /// Note where the drawn runs of `runs` drew. Effect barriers draw
    /// nothing.
    fn gone(&mut self, runs: &[RunInfo]) {
        if self.on {
            for run in runs {
                self.gone_one(run);
            }
        }
    }

    /// [`Self::gone`] for one run.
    #[inline]
    fn gone_one(&mut self, run: &RunInfo) {
        if !self.on || slot(run.kind).is_none() {
            return;
        }
        if self.gone.len() == self.gone.capacity() {
            self.overflow = true;
            return;
        }
        self.gone.push(Gone {
            row: run.row,
            bounds: run.bounds,
            pad: run.pad,
        });
    }

    /// Note the segment at `index` written.
    #[inline]
    fn written(&mut self, index: u32) {
        if !self.on {
            return;
        }
        if self.written.len() < self.written.capacity() {
            self.written.push(index);
        } else {
            self.overflow = true;
        }
    }
}

/// The changes a frame notes one by one for a window of `runs` runs (a
/// sixteenth of them, at least 64): the segments reshaped, and the painter
/// entries whose addresses changed. Past them the frame works from the
/// whole list.
pub(crate) const fn changes_capacity(runs: usize) -> usize {
    let noted = runs.div_ceil(16);
    if noted > 64 { noted } else { 64 }
}

/// The most windows a refresh splices into a list of `segments` sorted
/// segments, with `reserve` noted at most: an eighth of them, and at least
/// [`SPLICE_MIN`]. Past it the list is walked: a window costs more than a
/// walk does a segment (refilled and its entries read again, where a walk
/// writes each segment once), so on 10,000 one-quad segments a splice of
/// every segment ran 6.8 % more instructions a frame than the walk, one
/// of a quarter 0.9 % more, and one of an eighth 1.8 % fewer: the two
/// cost the same near a fifth (F-771's worst case).
const fn splice_limit(segments: usize, reserve: usize) -> usize {
    let part = segments / 8;
    let limit = if part > SPLICE_MIN { part } else { SPLICE_MIN };
    if limit < reserve { limit } else { reserve }
}

/// The windows a refresh splices into a list of any length: at these few
/// the splice and the walk both cost microseconds.
const SPLICE_MIN: usize = 8;

/// A segment whose painter entries a refresh spliced in place, without a
/// walk of the list ([`Store::refresh`], F-771): a write changed its run
/// count, or a kept run's row or kind (then `old_len == new_len`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    /// The segment's index.
    pub(crate) seg: u32,
    /// Its entries before the refresh: the first, and how many.
    pub(crate) old_start: u32,
    pub(crate) old_len: u32,
    /// Its entries after it.
    pub(crate) new_start: u32,
    pub(crate) new_len: u32,
}

impl Window {
    /// How far the entries past the window moved.
    #[inline]
    fn shift(&self) -> i64 {
        i64::from(self.new_start + self.new_len) - i64::from(self.old_start + self.old_len)
    }
}

/// What the layering reads from the store ([`Store::layering_input`]).
pub(crate) struct LayeringInput<'a> {
    /// The painter list.
    pub(crate) painter: &'a [PRun],
    /// The run table, for the layering's caches.
    pub(crate) runs: &'a mut [RunInfo],
    /// The footprints vacated since [`Store::layered`]; `None` when more
    /// were vacated than the list holds (the layering starts over).
    pub(crate) vacated: Option<&'a [Vacated]>,
    /// The painter entries (ranges, one a segment) of runs whose shape
    /// changed in place since then; `None` when more segments did than
    /// the list holds.
    pub(crate) reshaped: Option<&'a [(u32, u32)]>,
    /// A run's shape changed or a footprint was vacated since then.
    pub(crate) geometry: bool,
    /// The last refresh's splices of the painter list, in painter's order
    /// (none when it changed no entry's index); `None` when it walked the
    /// list, so no entry's index relates to the last list's. One refresh
    /// runs between two layerings ([`crate::encode::Encoder::prepare`]).
    pub(crate) windows: Option<&'a [Window]>,
}

/// One kept run in painter's order, as the encode reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PRun {
    /// The run's first record in its kind's slab, below [`MAX_RECORDS`] (0
    /// for a barrier, or a run that fits nowhere).
    pub(crate) first: u32,
    /// Its records (0 for a barrier, or a run that fits nowhere).
    pub(crate) count: u32,
    /// Its index in the run table.
    pub(crate) run: u32,
    /// Its segment's index.
    pub(crate) seg: u32,
    /// Its kind's slot in [`DRAWN`], or [`BARRIER`].
    pub(crate) slot: u8,
    /// A series run's pipeline index ([`series_pipe`] of its flags); 0 for
    /// every other kind.
    pub(crate) pipe: u8,
    /// Packed draw class: [`Self::SLIM`] (`0`) when every record draws with
    /// its kind's slim pipeline ([`Run::SLIM`]: the slim quad or the plain
    /// glyph pipeline; lines and series draws have one each); [`Self::FULL`]
    /// for the full pipeline; [`Self::FULL`] | [`Self::INSET`] for a full
    /// quad run whose records may hold an inset shadow (`Run::NO_INSET`
    /// clear, taking the inset strip). Never [`Self::INSET`] without
    /// [`Self::FULL`].
    pub(crate) class: u8,
}

impl PRun {
    /// Every record draws with its kind's slim pipeline.
    pub(crate) const SLIM: u8 = 0;
    /// Drawn with its kind's full pipeline (full quad or colour glyph).
    pub(crate) const FULL: u8 = 1 << 0;
    /// Full quad run whose records may hold an inset shadow (takes the
    /// inset strip). Always paired with [`Self::FULL`].
    pub(crate) const INSET: u8 = 1 << 1;

    /// Whether every record draws with its kind's slim pipeline.
    #[inline]
    pub(crate) const fn is_slim(self) -> bool {
        self.class == Self::SLIM
    }

    /// Whether any record needs its kind's full pipeline.
    #[inline]
    pub(crate) const fn is_full(self) -> bool {
        self.class & Self::FULL != 0
    }

    /// Whether this is a full quad run that may hold an inset shadow.
    #[inline]
    pub(crate) const fn is_inset(self) -> bool {
        self.class & Self::INSET != 0
    }
}

/// What changed in the painter list since the encode last read it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PainterChanges {
    /// The list was walked or spliced again (entries added, removed or
    /// reordered, or moved in the run table), or a kept run's row or kind
    /// changed: the layering cuts its groups again.
    pub(crate) structure: bool,
    /// An entry's first record or count changed.
    pub(crate) addresses: bool,
    /// A FULL delta dropped everything since.
    pub(crate) reset: bool,
}

/// A slab the window must grow before writing records: its new size and
/// the records of the old one to copy into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Grow {
    /// The slab's new size in records: retained and transient.
    pub(crate) records: u32,
    /// Records of the old slab to copy, from its start: its retained space
    /// before the first growth of the frame (its transient region is
    /// written again whole).
    pub(crate) keep: u32,
}

/// What the store keeps of a run: a draw of a kind's slot, or a barrier.
/// Or, to a store walking the chart-free kinds ([`CHART_FREE`]), a series
/// run, which it does not tally: the write starts over with every kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    Draw(usize),
    Barrier,
    Series,
}

/// The kinds of a write of several runs that keeps any: it is not read
/// for them, so it takes the path over every kind in [`Store::place`].
const EVERY_KIND: u8 = u8::MAX;

/// Whether the store keeps `run`: drawn kinds and effect barriers with
/// records and a row in the table. [`Store::tally`] and the loop in
/// [`Store::place`] hold the same rule.
fn kept(run: &Run, max_rows: u32) -> Option<Kept> {
    if run.count == 0 || run.row >= max_rows {
        return None;
    }
    match slot(run.kind) {
        Some(slot) => Some(Kept::Draw(slot)),
        None => (run.kind == KindId::Effect).then_some(Kept::Barrier),
    }
}

/// Whether an overlay-band run is kept in the band painter list: any drawn
/// kind, effect barrier, or [`KindId::Emitter`] with records and a valid row.
fn is_band_kept(run: &Run, max_rows: u32) -> bool {
    if run.count == 0 || run.row >= max_rows {
        return false;
    }
    run.kind == KindId::Emitter || kept(run, max_rows).is_some()
}

fn ambient_period_ns(rec: &EmitterRec) -> u64 {
    ((f64::from(rec.ambient_period_s()) * 1_000_000_000.0).round() as u64).max(1)
}

/// Whether `rec` is a loop that puts no pixel on screen at display `scale`
/// (alpha 0, zero size or width: [`EmitterRec::loop_step_ns`] is
/// `u64::MAX`). The schedule scan and `build_band_items` both skip such a
/// record with this one test: no draw item, no wake, no rebase, and no
/// composite forced by it on a frame drawn for another reason (R4-4ab M8).
pub(crate) fn is_invisible_loop(rec: &EmitterRec, scale: f32) -> bool {
    rec.is_looping() && rec.loop_step_ns(scale) == u64::MAX
}

/// Earliest `planned_ns` at which [`ambient_rebased_start`] will advance an
/// ambient emitter's `start_ns`.
fn ambient_next_rebase_ns(rec: &EmitterRec) -> Option<u64> {
    if !rec.is_looping() || rec.draw_instances() == 0 {
        return None;
    }
    let period_ns = ambient_period_ns(rec);
    let slack = period_ns.max(1_000_000_000);
    let threshold = EMITTER_REBASE_INTERVAL_NS
        .max(period_ns)
        .saturating_add(slack);
    rec.start_time_ns().checked_add(threshold)
}

/// Compute the phase-preserving 60 s rebased `start_ns` for an ambient loop
/// ([`EmitterRec::is_looping`]), or `None` if no rebase is needed at
/// `planned_ns`.
///
/// Leaves at least `max(period_ns, 1 s)` of slack behind `planned_ns` so a
/// subsequent replan that steps `planned_ns` slightly earlier never makes
/// `planned_ns < start_ns` (which would blank the emitter).
fn ambient_rebased_start(rec: &EmitterRec, planned_ns: u64) -> Option<u64> {
    if !rec.is_looping() || rec.draw_instances() == 0 {
        return None;
    }
    let start = rec.start_time_ns();
    let period_ns = ambient_period_ns(rec);
    let slack = period_ns.max(1_000_000_000);
    let threshold = EMITTER_REBASE_INTERVAL_NS
        .max(period_ns)
        .saturating_add(slack);
    let elapsed = planned_ns.checked_sub(start)?;
    if elapsed < threshold {
        return None;
    }
    let cycles = (elapsed - slack) / period_ns;
    if cycles == 0 {
        return None;
    }
    let next = start.saturating_add(cycles.saturating_mul(period_ns));
    (next != start).then_some(next)
}

/// Result of synchronizing the overlay-band emitter schedule at `(planned_ns, scale)`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct EmitterTick {
    /// Whether the set of drawing emitters may have changed since the last
    /// `build_band_items` (structure changed, an emitter started/expired, or
    /// `planned_ns` stepped backward).
    pub(crate) items_changed: bool,
    /// Whether at least one emitter is drawing at `planned_ns`.
    pub(crate) any_drawing: bool,
    /// Whether at least one ambient emitter needs a 60 s rebase at `planned_ns`.
    pub(crate) needs_rebase: bool,
}

impl EmitterTick {
    pub(crate) const NONE: Self = Self {
        items_changed: false,
        any_drawing: false,
        needs_rebase: false,
    };
}

/// Cached emitter wake & transition schedule kept inside [`BandStore`] so
/// steady emitter ticks run in `O(1)` (zero record scans, zero
/// `build_band_items` rebuilds) and `WindowRenderer::emitter_wake_ns` is a
/// single field read.
#[derive(Debug, Clone, Copy)]
struct EmitterSchedule {
    dirty: bool,
    evaluated_ns: u64,
    scale_bits: u32,
    any_drawing: bool,
    /// True while a one-shot emitter (not a loop) was drawing on the
    /// last evaluated frame; guarantees `emitter_wake_ns` returns `Some(0)`
    /// until the post-expiry erase frame renders.
    oneshot_drawing: bool,
    oneshot_future_start_ns: Option<u64>,
    loop_min_step_ns: Option<u64>,
    loop_future_start_ns: Option<u64>,
    next_transition_ns: u64,
    next_rebase_ns: u64,
}

impl EmitterSchedule {
    const EMPTY: Self = Self {
        dirty: false,
        evaluated_ns: 0,
        scale_bits: 0,
        any_drawing: false,
        oneshot_drawing: false,
        oneshot_future_start_ns: None,
        loop_min_step_ns: None,
        loop_future_start_ns: None,
        next_transition_ns: u64::MAX,
        next_rebase_ns: u64::MAX,
    };
}

/// Cumulative store counters, and gauges of what it holds now.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    /// Record bytes written to the slabs and transient regions.
    pub record_bytes: u64,
    /// Segment parts placed in a transient region: past the budget or with
    /// no block free (drawn, not retained).
    pub over_budget: u64,
    /// Segment parts that fit nowhere, past a slab's hard limit (not
    /// drawn).
    pub not_drawn: u64,
    /// Slab growths: a kind's retained space or transient region made
    /// larger, each a transition frame.
    pub slab_grows: u64,
    /// Rewrites that changed size class and so moved to a new block.
    pub moves: u64,
    /// Rewrites copied into the block they already had.
    pub rewrites_in_place: u64,
    /// Blocks handed out.
    pub allocs: u64,
    /// Blocks freed.
    pub frees: u64,
    /// Records of kinds this renderer does not draw yet (skipped; effect
    /// runs are kept as barriers but draw nothing).
    pub unsupported_records: u64,
    /// Runs and row writes naming a row past the row table (skipped).
    pub row_out_of_range: u64,
    /// Painter-order sorts (the live set, a key or a layer changed).
    pub sorts: u64,
    /// Keys written by rekeys that kept the order: no sort, no layering,
    /// no damage.
    pub rekeys: u64,
    /// Deltas whose rekeys did not keep the order, applied as order edits.
    pub rekey_fallbacks: u64,
    /// Painter-list walks: a sort, a run-table compaction, or more
    /// segments changed (a run count, or a kept run's row or kind) in one
    /// render than a splice takes (an eighth of the list, at least 8, at
    /// most the reserve).
    pub rebuilds: u64,
    /// Segments whose entries a refresh spliced into the painter list
    /// instead of walking it (F-771); 0 without the `metrics` feature.
    pub splices: u64,
    /// FULL deltas applied: transition frames.
    pub fulls: u64,
    /// Of those, the ones that rebuilt lost slab contents.
    pub recoveries: u64,
    /// The largest FULL delta's arena, in bytes.
    pub largest_full_bytes: u64,
    /// The series ranges' counters.
    pub ranges: RangeStoreStats,
    /// Run-table compactions.
    pub compactions: u64,
    /// Transient-region packs.
    pub packs: u64,
    /// Segment table, run table or painter list grows past their
    /// reservation.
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
    /// Records each kind's transient region holds, above the retained ones
    /// (series draws: none at first, grown on first use).
    pub(crate) transient: u32,
    pub(crate) segments: u32,
    pub(crate) runs: u32,
    pub(crate) max_rows: u32,
    pub(crate) budget_bytes: u64,
    /// Freed blocks each kind can hold waiting for their submission.
    pub(crate) pending: usize,
    /// The most records each kind's slab may grow to, by slot.
    pub(crate) max_records: [u32; DRAWN.len()],
    /// Records the overlay-band emitter slab retains at first.
    pub(crate) emitters: u32,
    /// The most records the overlay-band emitter slab may grow to.
    pub(crate) max_emitters: u32,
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

/// Hint to the optimizer that a branch is cold without outlining it.
#[cold]
#[inline]
fn cold_path() {}

/// A kept run's painter entry: its slot (or [`BARRIER`]), first record,
/// count, class ([`PRun::class`]) and pipeline index ([`PRun::pipe`]), from
/// its segment's per-kind `bases`; `offsets` carries each kind's records so
/// far in the segment. `K`: the kinds the store walks, every one while it
/// holds a series draw ([`Store::holds_series`]); with [`CHART_FREE`] no
/// run is a series draw's, and no pipeline index is read.
fn entry_of<const K: usize>(
    run: &RunInfo,
    bases: &[Option<u32>; DRAWN.len()],
    offsets: &mut [u32; DRAWN.len()],
) -> (u8, u32, u32, u8, u8) {
    // Quads and glyphs have a slim and a full pipeline each (a glyph run is
    // slim when none of its glyphs comes from a colour face); the other
    // kinds have one, drawn as slim. A full quad run whose `NO_INSET` bit
    // is clear also carries `PRun::INSET`. Most runs are slim, so keeping
    // the full/inset classification off the slim path avoids hoisting extra
    // constants and register spills into `read_addresses`. Series draws have
    // one per index.
    let class = if !matches!(run.kind, KindId::Quad | KindId::Glyph) || run.flags & Run::SLIM != 0 {
        PRun::SLIM
    } else {
        cold_path();
        if run.kind == KindId::Quad && run.flags & Run::NO_INSET == 0 {
            PRun::FULL | PRun::INSET
        } else {
            PRun::FULL
        }
    };
    let pipe = if K > CHART_FREE && run.kind == KindId::SeriesDraw {
        series_pipe(run.flags)
    } else {
        0
    };
    match slot_in::<K>(run.kind) {
        Some(slot) => {
            let offset = offsets[slot];
            offsets[slot] += run.count;
            match bases[slot] {
                Some(base) => (slot as u8, base + offset, run.count, class, pipe),
                None => (slot as u8, 0, 0, class, pipe),
            }
        }
        None => (BARRIER, 0, 0, PRun::SLIM, 0),
    }
}

/// Whether painter entry `entry` reads as `read` ([`entry_of`]). Its
/// pipeline index is compared only while the store walks series draws
/// (`K`): with [`CHART_FREE`] no entry is a series draw's, and a run that
/// stopped being one changed its slot too.
#[inline]
fn reads_as<const K: usize>(entry: &PRun, read: (u8, u32, u32, u8, u8)) -> bool {
    let (slot, first, count, class, pipe) = read;
    (entry.slot, entry.first, entry.count, entry.class) == (slot, first, count, class)
        && (K == CHART_FREE || entry.pipe == pipe)
}

/// With debug assertions: a quad run flagged [`Run::SLIM`] holds only
/// records the slim pipeline draws ([`flags::QUAD_FULL`] clear). The store
/// copies a run's records as they are and its entry takes the run's class,
/// so a slim draw holds only slim records.
#[inline]
fn debug_check_slim(delta: &FrameDelta, run: &Run) {
    if cfg!(debug_assertions)
        && run.flags & Run::SLIM != 0
        && let Some(quads) = delta.run_records::<QuadRec>(run)
    {
        debug_assert!(
            quads
                .iter()
                .all(|quad| quad.flags() & flags::QUAD_FULL == 0),
            "a slim quad run holds a full record"
        );
    }
}

/// What painter's order sorts a live segment by.
fn sort_key(&(layer, key, index): &(Layer, u64, u32)) -> (u8, u64, u32) {
    (layer as u8, key, index)
}

/// Initial reservation for overlay-band lists (`BandStore::order`,
/// `pending_add`, `painter`), sized to cover typical active overlay/effect
/// counts without reallocation on steady frames; allocated lazily only when a
/// window first writes a `Layer::Overlay` segment.
const BAND_RESERVE: usize = 256;

/// Cold overlay-band (`Layer::Overlay`) tables owned by [`Store`], allocated
/// lazily on the first overlay write so non-band windows pay zero memory and
/// zero hot-path instruction overhead.
struct BandStore {
    /// Live overlay-band (`Layer::Overlay`) segments as `(key, index)`, sorted
    /// when `order_dirty`, kept completely separate from retained layering and
    /// damage. Maintained incrementally in `O(band)` via `pending_add` so band
    /// changes never walk the full segment table.
    order: Vec<(u64, u32)>,
    /// Indices that newly entered `Layer::Overlay` since the last
    /// [`Store::sort_band`]; drained into `order` during `sort_band` without
    /// mutating `order` during `apply_structure` (preserving `order_at` for
    /// `check_rekeys_with_band`).
    pending_add: Vec<u32>,
    painter: Vec<PRun>,
    order_dirty: bool,
    painter_dirty: bool,
    addresses_dirty: bool,
    /// `painter` was rebuilt since the window last built `band_items`.
    list_dirty: bool,
    /// An overlay-band segment was written, removed, moved, or reset since
    /// the last [`Store::drawn`].
    changed: bool,
    /// Overlay-band keys changed by rekeys in the current `apply_structure`.
    rekeyed: u64,
    /// `SegmentTable::compactions` value at the last [`Store::rebuild_band`];
    /// a mismatch triggers a rebuild so `painter[*].run` never holds stale
    /// run-table indices after a base write compacts the table (`N1`).
    compactions_seen: u64,
    /// Dedicated buddy allocator for overlay-band emitter records.
    emitter_alloc: KindAlloc,
    /// CPU shadow of the emitter slab (`len == emitter_alloc.capacity()`).
    emitter_records: Vec<EmitterRec>,
    /// Active emitter blocks keyed by segment index `(seg_index, Part)`,
    /// kept sorted ascending by `seg_index` for `O(log band)` binary search,
    /// keeping [`segments::Segment`] at zero extra bytes.
    emitter_parts: Vec<(u32, Part)>,
    /// Live emitter records currently placed across overlay segments.
    emitter_live: u32,
    emitter_grow: Option<Grow>,
    /// Emitter records placed in the current `apply_structure` call
    /// (`(total, stale)`), keeping [`Placed`] at its exact retained size.
    placed_emitters: u32,
    placed_emitters_stale: u32,
    /// Cached wake, transition, and 60 s rebase schedule for live emitters.
    schedule: EmitterSchedule,
}

impl BandStore {
    fn new(emitters: u32, pending: usize) -> Self {
        Self {
            order: Vec::with_capacity(BAND_RESERVE),
            pending_add: Vec::with_capacity(BAND_RESERVE),
            painter: Vec::with_capacity(BAND_RESERVE),
            order_dirty: false,
            painter_dirty: false,
            addresses_dirty: false,
            list_dirty: false,
            changed: false,
            rekeyed: 0,
            compactions_seen: 0,
            emitter_alloc: KindAlloc::new(emitters, pending),
            emitter_records: vec![bytemuck::Zeroable::zeroed(); emitters as usize],
            emitter_parts: Vec::new(),
            emitter_live: 0,
            emitter_grow: None,
            placed_emitters: 0,
            placed_emitters_stale: 0,
            schedule: EmitterSchedule::EMPTY,
        }
    }

    fn emitter_part(&self, index: u32) -> Option<(usize, Part)> {
        let pos = self
            .emitter_parts
            .binary_search_by_key(&index, |&(seg, _)| seg)
            .ok()?;
        Some((pos, self.emitter_parts[pos].1))
    }
}

/// The segment table, each kind's blocks, and the painter list.
pub(crate) struct Store {
    table: SegmentTable,
    allocs: [KindAlloc; DRAWN.len()],
    transient: [Transient; DRAWN.len()],
    /// The pre-pack copy of a transient region, reserved at its size.
    scratch: Vec<u8>,
    budget: Budget,
    /// Live retained (`Layer::Base`) segments as (layer, key, index), sorted
    /// when `order_dirty`.
    order: Vec<(Layer, u64, u32)>,
    painter: Vec<PRun>,
    /// The painter entries drawn full ([`PRun::slim`] false): with none a
    /// build of the lists does no class work.
    full_entries: u32,
    order_dirty: bool,
    /// The painter list must be walked again (a sort, or more segments
    /// changed than a splice notes).
    painter_dirty: bool,
    /// Every entry's address must be read again (a pack or a growth moved
    /// transient spans).
    addresses_all: bool,
    /// Segments written since the encode last read the list whose runs'
    /// kinds or counts, or whose blocks or spans, changed: their entries'
    /// addresses may have. Reserved, and past it `addresses_all`.
    touched: Vec<u32>,
    /// Writes placed by the one-kind path and by the several-kinds one; a
    /// write of no kinds onto a segment of none takes neither, unless it
    /// has several runs and keeps one (an effect barrier).
    #[cfg(test)]
    paths: (u32, u32),
    /// Footprints that runs no longer have, as (container, footprint) from
    /// their caches: removed, replaced or moved in order. Reserved; past
    /// it the layering starts over.
    vacated: Vec<Vacated>,
    vacated_overflow: bool,
    /// The painter entries, as ranges (`start..end`), of the segments
    /// whose runs changed shape in place (the segment kept its runs and
    /// its place) since the layering last ran: the layering computes
    /// those runs' footprints alone. One range a segment, so a frame that
    /// re-records every segment checks the reserve once a segment; a
    /// refresh that splices moves them with their segments. Reserved at a
    /// sixteenth of the runs; past it, `reshaped_overflow`, and the
    /// layering walks every entry.
    reshaped: Vec<(u32, u32)>,
    reshaped_overflow: bool,
    /// What damage reads since the last drawn frame.
    notes: Notes,
    /// The painter entries whose first record or count the last
    /// [`Self::refresh`] changed, segment by segment, for the encode's
    /// patch. Reserved as `reshaped` is; past it, `readdressed_overflow`,
    /// and the encode builds its lists again.
    readdressed: Vec<u32>,
    readdressed_overflow: bool,
    /// The segments written since the last [`Self::refresh`] whose run
    /// count changed, or a kept run's row or kind: the refresh splices
    /// their entries instead of walking the list (F-771). Reserved as
    /// `reshaped` is, and held to `note_limit`; past it,
    /// `noted_overflow`, and the list is walked.
    noted: Vec<u32>,
    noted_overflow: bool,
    /// [`splice_limit`] for the list as the last walk left it: the list
    /// changes length only by a sort, which walks it.
    note_limit: usize,
    /// A write changed a segment's run count since the last refresh: its
    /// entries name new run slots.
    recounted: bool,
    /// The last refresh's windows, in painter's order; empty when it
    /// walked the list instead, or spliced nothing.
    windows: Vec<Window>,
    /// The last refresh walked the list (a sort, a compaction, or past the
    /// noted segments): its entries' indices are unrelated to the last
    /// list's (F-771 step 3).
    walked: bool,
    /// The run-table compactions the painter list has seen: a compaction
    /// renumbers every run, so the list is walked again.
    compactions_seen: u64,
    /// A run's shape changed, or a footprint was vacated, since the
    /// layering last ran.
    geometry_dirty: bool,
    /// A FULL delta dropped everything since the encode last read the list.
    reset_since: bool,
    /// A kept run's row or kind changed since the encode last read the
    /// list: its container, or its slot in its group's profile, may have,
    /// so the layering cuts its groups again.
    regroup_since: bool,
    grows: [Option<Grow>; DRAWN.len()],
    max_records: [u32; DRAWN.len()],
    max_rows: u32,
    pub(crate) resync: Resync,
    stats: StoreStats,
    /// Live overlay-band (`Layer::Overlay`) segments (`0` on non-band windows).
    band_live: u32,
    /// Cold overlay-band tables, allocated lazily on the first overlay write.
    band: Option<Box<BandStore>>,
    /// Initial `(emitters, max_emitters, pending)` capacities for lazy
    /// [`BandStore`] creation.
    emitter_cfg: (u32, u32, usize),
    /// Series ranges, made on the first range write or free.
    ranges: Option<Box<RangeStore>>,
    /// The drawn kinds the last delta's segment writes were placed over:
    /// every kind while the store holds a series draw or the delta brings
    /// one, else the chart-free ones ([`CHART_FREE`]). A delta that changes
    /// no segment places nothing and leaves it as it was: the timing
    /// check's build has this feature, and its structure-free frames pay
    /// nothing for it. For tests.
    #[cfg(any(test, feature = "testing"))]
    kinds_placed: u8,
    /// A series run was kept with no place (its slab past its limit) since
    /// the last FULL delta.
    series_unplaced: bool,
    /// The window holds a chart: a series run took a place (or was kept
    /// with none) or a range was written or freed, and the series kind's
    /// space or the ranges still hold something ([`Self::chart_idle`]).
    /// Set where a series record or a range comes in, cleared by
    /// [`Self::retire`] once the last of them is gone and given back.
    /// While it is clear the series kind's space and the ranges hold
    /// nothing, and the per-frame steps (retire, room, bounds, the
    /// transient uploads, the ranges, the kinds walked) pass them at this
    /// one test: a window with no chart, or whose charts all closed, pays
    /// nothing else for them.
    chart: bool,
    /// A placement asked a slab to grow ([`Self::note_grow`]) since the
    /// last [`Self::take_grows`]: the apply's one test for it.
    grew: bool,
}

impl Store {
    pub(crate) fn new(config: StoreConfig) -> Self {
        let segments = config.segments as usize;
        let transient = config.transient;
        let max_records: [u32; DRAWN.len()] = std::array::from_fn(|slot| {
            config.max_records[slot].clamp(2 * transient.max(1), MAX_RECORDS)
        });
        let records: [u32; DRAWN.len()] =
            std::array::from_fn(|slot| config.records[slot].min(max_records[slot] - transient));
        let max_emitters = config.max_emitters.clamp(1, MAX_RECORDS);
        let emitters = config.emitters.clamp(1, max_emitters);
        let largest = SIZES.iter().max().copied().unwrap_or(0);
        let runs = config.runs as usize;
        Self {
            table: SegmentTable::new(segments, runs),
            allocs: std::array::from_fn(|slot| KindAlloc::new(records[slot], config.pending)),
            // Series draws start with no transient region either: a window
            // with no chart reserves nothing for them, and the region grows
            // on first use as any region does.
            transient: std::array::from_fn(|slot| {
                let region = if slot == SERIES as usize {
                    0
                } else {
                    transient
                };
                Transient::new(records[slot], region, SIZES[slot])
            }),
            scratch: Vec::with_capacity(transient as usize * largest),
            budget: Budget::new(config.budget_bytes),
            order: Vec::with_capacity(segments),
            painter: Vec::with_capacity(runs),
            full_entries: 0,
            order_dirty: false,
            painter_dirty: false,
            addresses_all: false,
            touched: Vec::with_capacity(segments),
            #[cfg(test)]
            paths: (0, 0),
            vacated: Vec::with_capacity(runs),
            vacated_overflow: false,
            reshaped: Vec::with_capacity(changes_capacity(runs)),
            reshaped_overflow: false,
            notes: Notes::new(),
            readdressed: Vec::with_capacity(changes_capacity(runs)),
            readdressed_overflow: false,
            noted: Vec::with_capacity(changes_capacity(runs)),
            noted_overflow: false,
            note_limit: splice_limit(0, changes_capacity(runs)),
            recounted: false,
            windows: Vec::with_capacity(changes_capacity(runs)),
            walked: false,
            compactions_seen: 0,
            geometry_dirty: false,
            reset_since: false,
            regroup_since: false,
            grows: [None; DRAWN.len()],
            max_records,
            max_rows: config.max_rows,
            resync: Resync::default(),
            stats: StoreStats {
                budget_bytes: config.budget_bytes,
                ..StoreStats::default()
            },
            band_live: 0,
            band: None,
            emitter_cfg: (emitters, max_emitters, config.pending),
            ranges: None,
            #[cfg(any(test, feature = "testing"))]
            kinds_placed: CHART_FREE as u8,
            series_unplaced: false,
            chart: false,
            grew: false,
        }
    }

    /// Apply a delta's range frees and writes. A range of a node in the
    /// overlay band marks the band changed.
    #[inline(never)]
    pub(crate) fn apply_ranges(&mut self, delta: &FrameDelta, frame: Frame) {
        self.chart = true;
        let pending = self.emitter_cfg.2;
        let noting = self.notes.on;
        let ranges = self
            .ranges
            .get_or_insert_with(|| Box::new(RangeStore::new(MAX_POINTS, pending)));
        ranges.set_noting(noting);
        ranges.apply(delta, frame);
        if ranges.band_changed()
            && let Some(band) = self.band.as_deref_mut()
        {
            band.changed = true;
        }
    }

    /// The series ranges, once a range was written or freed.
    pub(crate) fn ranges_mut(&mut self) -> Option<&mut RangeStore> {
        self.ranges.as_deref_mut()
    }

    /// The plot rows whose boxes ranges changed since the last drawn
    /// frame (`true`: a range gone from under the row); `None` when more
    /// changed than the notes hold.
    pub(crate) fn range_damage(&self) -> Option<&[(u32, bool)]> {
        match self.ranges.as_deref() {
            Some(ranges) => ranges.damaged(),
            None => Some(&[]),
        }
    }

    /// The most range header bytes the next apply of `delta` writes.
    pub(crate) fn range_header_bound(&self, delta: &FrameDelta) -> u64 {
        match self.ranges.as_deref() {
            Some(ranges) => ranges.header_bound(delta),
            None => (delta.ranges().len() + delta.freed_ranges().len()) as u64 * HEADER_BYTES,
        }
    }

    #[cold]
    #[inline(never)]
    fn band_mut(&mut self) -> &mut BandStore {
        let (emitters, _, pending) = self.emitter_cfg;
        self.band
            .get_or_insert_with(|| Box::new(BandStore::new(emitters, pending)))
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
        if let Some(ranges) = self.ranges.as_deref() {
            stats.ranges = ranges.stats();
        }
        if let Some(band) = self.band.as_deref() {
            let em_size = EMITTER_RECORD_SIZE as u64;
            stats.allocs += band.emitter_alloc.stats.allocs;
            stats.frees += band.emitter_alloc.stats.frees;
            stats.live_bytes += band.emitter_alloc.live_records() * em_size;
            stats.retiring_bytes += band.emitter_alloc.retiring_records() * em_size;
            stats.high_water_bytes += u64::from(band.emitter_alloc.high_water()) * em_size;
        }
        stats
    }

    /// Bytes the budget counts as held: live and retiring blocks. The
    /// series kind's hold none while the window holds no chart. Each arm
    /// keeps its kind count constant so the sum unrolls with no loop or
    /// stack spill of [`SIZES`].
    #[inline]
    fn held(&self) -> u64 {
        if self.chart {
            self.held_over::<ALL_KINDS>()
        } else {
            self.held_over::<CHART_FREE>()
        }
    }

    /// [`Self::held`] summed over the first `K` drawn kinds.
    #[inline]
    fn held_over<const K: usize>(&self) -> u64 {
        self.allocs[..K]
            .iter()
            .zip(SIZES)
            .map(|(alloc, size)| (alloc.live_records() + alloc.retiring_records()) * size as u64)
            .sum()
    }

    /// Whether the window holds a chart: the series kind's space or the
    /// ranges may hold something. While it does not, the per-frame steps
    /// pass them.
    #[inline]
    pub(crate) const fn chart(&self) -> bool {
        self.chart
    }

    /// The window waited for the GPU to make room in the free queue.
    pub(crate) const fn count_free_queue_wait(&mut self) {
        self.stats.free_queue_waits += 1;
    }

    /// Hand back every freed block whose submission is done.
    pub(crate) fn retire(&mut self, fence: Fence) {
        for alloc in &mut self.allocs[..CHART_FREE] {
            alloc.retire(fence.done);
        }
        if self.band.is_some() {
            self.retire_band(fence.done);
        }
        if self.chart {
            self.allocs[SERIES as usize].retire(fence.done);
            if let Some(ranges) = self.ranges.as_deref_mut() {
                ranges.retire(fence.done);
            }
            // The last series record and range gone and given back: the
            // window walks the chart-free kinds again.
            self.chart = !self.chart_idle();
        }
    }

    /// Whether the series kind's space and the ranges hold nothing a frame
    /// must still see to: no series block live or waiting for its reader,
    /// no series record in the transient region, no series run kept with
    /// no place, and the ranges idle ([`RangeStore::idle`]). (A growth the
    /// last apply asked for was taken by its window before this one.)
    fn chart_idle(&self) -> bool {
        let slot = SERIES as usize;
        self.allocs[slot].idle()
            && self.transient[slot].live() == 0
            && !self.series_unplaced
            && self.ranges.as_deref().is_none_or(RangeStore::idle)
    }

    #[cold]
    #[inline(never)]
    fn retire_band(&mut self, done: u64) {
        if let Some(band) = self.band.as_deref_mut() {
            band.emitter_alloc.retire(done);
        }
    }

    /// The frame ended with no submission: what it freed waits only for
    /// the submissions up to `last`.
    pub(crate) fn unsubmitted(&mut self, last: u64) {
        for alloc in &mut self.allocs[..CHART_FREE] {
            alloc.unsubmitted(last);
        }
        if let Some(band) = self.band.as_deref_mut() {
            band.emitter_alloc.unsubmitted(last);
        }
        if self.chart {
            self.allocs[SERIES as usize].unsubmitted(last);
            if let Some(ranges) = self.ranges.as_deref_mut() {
                ranges.unsubmitted(last);
            }
        }
    }

    /// The fewest frees any kind can still queue.
    pub(crate) fn free_room(&self) -> usize {
        let room = self.allocs[..CHART_FREE]
            .iter()
            .map(KindAlloc::pending_room)
            .min()
            .unwrap_or(usize::MAX);
        let room = match self.band.as_deref() {
            Some(band) => room.min(band.emitter_alloc.pending_room()),
            None => room,
        };
        if !self.chart {
            return room;
        }
        let room = room.min(self.allocs[SERIES as usize].pending_room());
        match self.ranges.as_deref() {
            Some(ranges) => room.min(ranges.pending_room()),
            None => room,
        }
    }

    /// With the delta's arena, the most bytes the transient regions can
    /// write this apply: each region is written up to its cursor, which
    /// only records placed there from the arena (not written to retained
    /// blocks) can move past where it stands now.
    pub(crate) fn transient_bound(&self) -> u64 {
        let bound = self.transient[..CHART_FREE]
            .iter()
            .map(|region| region.upload().len() as u64)
            .sum();
        if self.chart {
            bound + self.transient[SERIES as usize].upload().len() as u64
        } else {
            bound
        }
    }

    /// Drop every segment and block: the start of a FULL delta. A block
    /// any submission so far, or the frame being built, may read is not
    /// handed out fresh until that submission is done.
    pub(crate) fn reset(&mut self, frame: Frame) {
        for alloc in &mut self.allocs {
            alloc.reset(frame.reader());
        }
        if let Some(ranges) = self.ranges.as_deref_mut() {
            ranges.set_noting(self.notes.on);
            ranges.reset(frame);
        }
        for region in &mut self.transient {
            region.clear();
        }
        self.table.clear();
        self.order_dirty = true;
        self.painter_dirty = true;
        self.band_live = 0;
        if let Some(band) = self.band.as_deref_mut() {
            band.order.clear();
            band.pending_add.clear();
            band.order_dirty = true;
            band.painter_dirty = true;
            band.addresses_dirty = false;
            band.changed = true;
            band.rekeyed = 0;
            band.emitter_alloc.reset(frame.reader());
            band.emitter_parts.clear();
            band.emitter_live = 0;
            band.emitter_grow = None;
            band.placed_emitters = 0;
            band.placed_emitters_stale = 0;
            band.schedule = EmitterSchedule {
                dirty: true,
                ..EmitterSchedule::EMPTY
            };
        }
        self.reset_since = true;
        self.geometry_dirty = true;
        self.series_unplaced = false;
        self.vacated.clear();
        self.vacated_overflow = false;
        self.reshaped.clear();
        self.reshaped_overflow = false;
        self.noted.clear();
        self.noted_overflow = false;
        self.recounted = false;
        self.touched.clear();
    }

    /// Note the cached footprints of `runs` as vacated: the layering checks
    /// what they overlapped.
    ///
    /// Every caller marks each of `runs` stale, resets it or removes it with
    /// its footprint: the layering keeps a group whole on a cut only when
    /// its runs are clean, and so does not test a kept group's container
    /// for vacated footprints (F-764 A2). A vacate that leaves its run clean
    /// would keep a footprint that is gone.
    fn vacate(vacated: &mut Vec<Vacated>, overflow: &mut bool, runs: &[RunInfo]) {
        for run in runs {
            if run.container == NO_CONTAINER {
                continue;
            }
            if vacated.len() == vacated.capacity() {
                *overflow = true;
                return;
            }
            vacated.push((run.container, run.foot));
        }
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

    /// Apply a delta's structure in its apply order: the rekeys that keep
    /// the order, the removals, the segment writes (placed), the order
    /// edits, and then the check of the rekeys once those moves are in.
    ///
    /// Out of line ([`Self::apply_structure_with`]), one call a frame: its
    /// loops then reach the store's fields from the store itself, wherever
    /// the window's layout puts the store. Inlined into the window's apply,
    /// a store placed past a load's immediate offset range (4 KiB for a
    /// byte on arm64) costs the place loop a second base register, and the
    /// registers it spills. A delta that writes, removes, reorders and
    /// rekeys no segment (a scroll, a row's move, a palette write) changes
    /// nothing here: in a window with no overlay band it takes four tests,
    /// not the call.
    #[inline]
    pub(crate) fn apply_structure(&mut self, delta: &FrameDelta, frame: Frame) -> Placed {
        if self.band.is_none()
            && delta.segments().is_empty()
            && delta.removed().is_empty()
            && delta.order_edits().is_empty()
            && delta.rekeys().is_empty()
        {
            return Placed::default();
        }
        self.apply_structure_with(delta, frame)
    }

    /// [`Self::apply_structure`] of a delta that changes a segment.
    #[inline(never)]
    fn apply_structure_with(&mut self, delta: &FrameDelta, frame: Frame) -> Placed {
        if let Some(band) = self.band.as_deref_mut() {
            band.placed_emitters = 0;
            band.placed_emitters_stale = 0;
        }
        let rekeyed = if self.band_live == 0 {
            self.write_rekeys(delta)
        } else {
            self.write_rekeys_with_band(delta)
        };
        if self.holds_series() {
            self.apply_removals::<ALL_KINDS>(delta, frame);
        } else {
            self.apply_removals::<CHART_FREE>(delta, frame);
        }
        let placed = self.place(delta, frame);
        self.apply_order(delta);
        if self.band_live == 0 && self.band.as_deref().is_none_or(|b| b.rekeyed == 0) {
            self.check_rekeys(delta, rekeyed);
        } else {
            self.check_rekeys_with_band(delta, rekeyed);
        }
        placed
    }

    /// Apply a delta's removals: each removes what is live at its index
    /// with a generation not newer than its own. Each segment's parts of
    /// the first `K` kinds are released: past them none holds a place.
    fn apply_removals<const K: usize>(&mut self, delta: &FrameDelta, frame: Frame) {
        if self.band_live != 0 {
            self.apply_removals_with_band(delta, frame);
            return;
        }
        for id in delta.removed() {
            let index = id.index() as usize;
            let Some(segment) = self.table.get_mut(index) else {
                continue;
            };
            if !segment.live || segment.generation > id.generation() {
                continue;
            }
            debug_assert!(
                segment.parts[K..]
                    .iter()
                    .all(|part| part.place == Place::None),
                "a part past the kinds walked"
            );
            segment.kinds = 0;
            for (slot, part) in segment.parts[..K].iter_mut().enumerate() {
                let part = std::mem::take(part);
                Self::release(&mut self.allocs, &mut self.transient, slot, part, frame);
            }
            Self::vacate(
                &mut self.vacated,
                &mut self.vacated_overflow,
                self.table.runs_of(index),
            );
            self.notes.gone(self.table.runs_of(index));
            self.geometry_dirty = true;
            self.table.clear_runs(index);
            self.table.set_live(index, false);
            self.table.rows_mut()[index].order_at = UNSORTED;
            self.order_dirty = true;
        }
    }

    /// Cold twin of [`Self::apply_removals`] when overlay-band segments are
    /// live. Split out so the non-band fast path stays single-call-site and
    /// free of band branches in its inner loop; keep both twins in sync.
    #[cold]
    #[inline(never)]
    fn apply_removals_with_band(&mut self, delta: &FrameDelta, frame: Frame) {
        for id in delta.removed() {
            let index = id.index() as usize;
            let Some(segment) = self.table.get_mut(index) else {
                continue;
            };
            if !segment.live || segment.generation > id.generation() {
                continue;
            }
            let overlay = segment.layer == Layer::Overlay;
            let parts = std::mem::take(&mut segment.parts);
            segment.kinds = 0;
            for (slot, part) in parts.into_iter().enumerate() {
                Self::release(&mut self.allocs, &mut self.transient, slot, part, frame);
            }
            if overlay {
                self.release_emitters(index, frame);
                self.band_live -= 1;
                let band = self.band_mut();
                band.order_dirty = true;
                band.changed = true;
            } else {
                Self::vacate(
                    &mut self.vacated,
                    &mut self.vacated_overflow,
                    self.table.runs_of(index),
                );
                self.notes.gone(self.table.runs_of(index));
                self.geometry_dirty = true;
                self.order_dirty = true;
            }
            self.table.clear_runs(index);
            self.table.set_live(index, false);
            self.table.rows_mut()[index].order_at = UNSORTED;
        }
    }

    /// Place a delta's segment writes: their runs, and a block (or a
    /// transient span) per kind. Transient records are copied here; retained
    /// ones by [`Self::write_records`]. Returns the records the writes
    /// placed in retained blocks.
    ///
    /// A store that holds no series draw walks the chart-free kinds
    /// ([`CHART_FREE`]) until a write brings a series run: that write and
    /// the ones after it walk every kind, in [`Self::place_every_kind`]. The
    /// chart-free loop is inlined here, so a window with no chart pays no
    /// call for the series kind. It pays for it in the test of each run's
    /// kind, which also looks for a series run: a few instructions a run,
    /// fewer than the same test split into a range compare and a cold call
    /// (measured). The segment row's fourth part and the four-wide totals
    /// cost it no instruction a write, only the row's size. A window with a
    /// chart pays one call a frame. Its first chart costs one look for the
    /// write it starts at.
    fn place(&mut self, delta: &FrameDelta, frame: Frame) -> Placed {
        let mut placed = Placed::default();
        // `FrameDelta` holds at most one write per segment index, so an
        // `Overlay -> Base` transition can only occur if an overlay segment
        // was already live when `place` started. Hoisting this flag into a
        // register avoids reloading `band_live` per segment.
        let had_band = self.band_live != 0;
        let writes = delta.segments();
        let rest = if self.holds_series() {
            writes
        } else {
            match self.place_writes::<CHART_FREE>(delta, writes, frame, had_band, &mut placed) {
                None => {
                    #[cfg(any(test, feature = "testing"))]
                    {
                        self.kinds_placed = CHART_FREE as u8;
                    }
                    return placed;
                }
                Some(at) => &writes[at..],
            }
        };
        self.place_every_kind(delta, rest, frame, had_band, &mut placed);
        placed
    }

    /// [`Self::place`] over `writes` and every kind: a store that holds a
    /// series draw, or the writes from the first one that brings one. Kept
    /// out of `place`, so the chart-free loop is the one `place` inlines,
    /// and the per-write steps each loop inlines stay inlined in both
    /// (`place_runs`, `place_one`: `#[inline(always)]`). Not cold: a window
    /// with a chart runs it every frame.
    #[inline(never)]
    fn place_every_kind(
        &mut self,
        delta: &FrameDelta,
        writes: &[SegmentWrite],
        frame: Frame,
        had_band: bool,
        placed: &mut Placed,
    ) {
        let left = self.place_writes::<ALL_KINDS>(delta, writes, frame, had_band, placed);
        debug_assert!(left.is_none(), "every kind walked: every write placed");
        #[cfg(any(test, feature = "testing"))]
        {
            self.kinds_placed = ALL_KINDS as u8;
        }
    }

    /// [`Self::place`] over `writes` and the first `K` kinds. Over
    /// [`CHART_FREE`] it stops at the first write with a series run before
    /// changing anything for it, and returns its place in `writes`. Its two
    /// copies sit in `place` (chart-free) and in
    /// [`Self::place_every_kind`]; the per-write steps it calls are
    /// `#[inline(always)]`, since two call sites stop the compiler from
    /// inlining them on its own.
    #[expect(
        clippy::inline_always,
        reason = "the write loop of `place`, one call site a kind count: outlined, every frame pays a call"
    )]
    #[inline(always)]
    fn place_writes<const K: usize>(
        &mut self,
        delta: &FrameDelta,
        writes: &[SegmentWrite],
        frame: Frame,
        had_band: bool,
        placed: &mut Placed,
    ) -> Option<usize> {
        for write in writes {
            if write.layer == Layer::Overlay {
                self.place_overlay_segment(delta, write, frame, placed);
                continue;
            }
            let runs = delta.runs_of(write);
            let mut totals = [0u32; DRAWN.len()];
            // The kinds the write keeps, and its kept runs. A write of
            // several runs is not read for its kinds: per run or per write,
            // reading them cost more on writes of two kinds than the path
            // over every kind they take anyway.
            let (kinds, kept_runs) = if let [run] = runs {
                // One run, the most common write: its kind is the write's.
                match self.tally::<K>(run) {
                    Some(Kept::Draw(slot)) => {
                        totals[slot] = run.count;
                        (1u8 << slot, 1)
                    }
                    Some(Kept::Barrier) => (0, 1),
                    Some(Kept::Series) => return Some(Self::write_at(writes, write)),
                    None => (0, 0),
                }
            } else {
                let mut kept_runs = 0;
                // Each run classified once, as [`Self::tally`] does, and
                // inline: a call per run costs more on writes of many runs.
                for run in runs {
                    let drawn = slot_in::<K>(run.kind);
                    if drawn.is_none() {
                        if K == CHART_FREE && run.kind == KindId::SeriesDraw {
                            // Nothing of the write is placed yet: it starts
                            // over with every kind, its tally with it.
                            self.untally(runs, run);
                            return Some(Self::write_at(writes, write));
                        }
                        self.stats.unsupported_records += u64::from(run.count);
                    } else if run.row >= self.max_rows {
                        self.stats.row_out_of_range += 1;
                    }
                    if run.count == 0 || run.row >= self.max_rows {
                        continue;
                    }
                    if let Some(slot) = drawn {
                        kept_runs += 1;
                        totals[slot] += run.count;
                    } else if run.kind == KindId::Effect {
                        kept_runs += 1;
                    }
                }
                let kinds = if kept_runs == 0 { 0 } else { EVERY_KIND };
                (kinds, kept_runs)
            };
            let index = write.id.index() as usize;
            if had_band {
                self.drop_if_was_overlay(index, frame);
            }
            self.notes.written(index as u32);
            let segment = self.table.row(index);
            let was_live = segment.live;
            let moved = !was_live || segment.key != write.order_key || segment.layer != write.layer;
            if moved {
                self.order_dirty = true;
                segment.order_at = UNSORTED;
            }
            segment.generation = write.id.generation();
            segment.key = write.order_key;
            segment.layer = write.layer;
            segment.root_row = write.root_row.get();
            segment.clip_group = write.clip_group;
            self.table.set_live(index, true);
            // A rewrite in place with the same kinds and counts keeps its
            // entries' addresses: the encode reads nothing again for it.
            let mut readdress = self.place_runs::<K>(index, runs, kept_runs, moved && was_live);
            // The kinds the segment holds before or after the write. A
            // segment of one kind (quads, or glyphs) written by one run or
            // none is placed with a constant slot, so the write's cost does
            // not grow with the drawn kinds; a kind it neither holds nor
            // writes has nothing to place, count or copy. A segment of
            // several kinds, or a write of several runs that keeps any,
            // takes the path over every kind.
            let kinds = self.table.rows()[index].kinds | kinds;
            readdress |= match kinds {
                0 => false,
                0b001 => self.place_one::<0>(delta, runs, index, totals[0], frame, placed),
                0b010 => self.place_one::<1>(delta, runs, index, totals[1], frame, placed),
                0b100 => self.place_one::<2>(delta, runs, index, totals[2], frame, placed),
                0b1000 if K > CHART_FREE => {
                    self.place_one::<3>(delta, runs, index, totals[3], frame, placed)
                }
                _ => self.place_all::<K>(delta, runs, index, &totals, frame, placed),
            };
            debug_assert_eq!(
                self.table.rows()[index].kinds,
                (0..DRAWN.len()).fold(0, |kinds, slot| {
                    let held = self.table.rows()[index].parts[slot].place != Place::None;
                    kinds | u8::from(held) << slot
                }),
                "a segment's kinds are the parts that hold a place"
            );
            if readdress {
                if self.touched.len() < self.touched.capacity() {
                    self.touched.push(index as u32);
                } else {
                    self.addresses_all = true;
                }
            }
        }
        None
    }

    /// `write`'s place in `writes`, which holds it. Cold: looked up once,
    /// for the write that brings a store's first series run.
    #[cold]
    #[inline(never)]
    fn write_at(writes: &[SegmentWrite], write: &SegmentWrite) -> usize {
        writes
            .iter()
            .position(|other| std::ptr::eq(other, write))
            .expect("the write is one of the writes")
    }

    /// Take back what [`Self::place`]'s loop over a write's runs counted
    /// before `series`, the run it stopped at: the write is tallied again
    /// over every kind.
    #[cold]
    #[inline(never)]
    fn untally(&mut self, runs: &[Run], series: &Run) {
        for run in runs.iter().take_while(|run| !std::ptr::eq(*run, series)) {
            if slot_in::<CHART_FREE>(run.kind).is_none() {
                self.stats.unsupported_records -= u64::from(run.count);
            } else if run.row >= self.max_rows {
                self.stats.row_out_of_range -= 1;
            }
        }
    }

    /// Cold handler for `Overlay -> Base` transitions when an overlay segment
    /// was live at the start of [`Self::place`].
    #[cold]
    #[inline(never)]
    fn drop_if_was_overlay(&mut self, index: usize, frame: Frame) {
        if self
            .table
            .get(index)
            .is_some_and(|segment| segment.live && segment.layer == Layer::Overlay)
        {
            self.release_emitters(index, frame);
            self.band_live -= 1;
            let band = self.band_mut();
            band.order_dirty = true;
            band.changed = true;
            self.table.clear_runs(index);
            self.table.set_live(index, false);
            self.table.rows_mut()[index].order_at = UNSORTED;
        }
    }

    #[cold]
    #[inline(never)]
    fn place_overlay_segment(
        &mut self,
        delta: &FrameDelta,
        write: &SegmentWrite,
        frame: Frame,
        placed: &mut Placed,
    ) {
        let index = write.id.index() as usize;
        let runs = delta.runs_of(write);
        let (totals, kept_runs, emitters_need) = self.tally_overlay_runs(runs);
        let (was_live, was_overlay, old_key) = {
            let segment = self.table.row(index);
            (
                segment.live,
                segment.live && segment.layer == Layer::Overlay,
                segment.key,
            )
        };
        if !was_overlay {
            self.band_live += 1;
            let band = self.band_mut();
            let grows = band.pending_add.len() == band.pending_add.capacity();
            band.pending_add.push(index as u32);
            self.stats.table_grows += u64::from(grows);
        }
        if was_live && !was_overlay {
            Self::vacate(
                &mut self.vacated,
                &mut self.vacated_overflow,
                self.table.runs_of(index),
            );
            self.notes.gone(self.table.runs_of(index));
            self.geometry_dirty = true;
            self.order_dirty = true;
            self.band_mut().order_dirty = true;
            self.table.rows_mut()[index].order_at = UNSORTED;
        } else if !was_live || old_key != write.order_key {
            self.table.rows_mut()[index].order_at = UNSORTED;
            self.band_mut().order_dirty = true;
        }
        let segment = &mut self.table.rows_mut()[index];
        segment.generation = write.id.generation();
        segment.key = write.order_key;
        segment.layer = write.layer;
        segment.root_row = write.root_row.get();
        segment.clip_group = write.clip_group;
        self.table.set_live(index, true);
        self.band_mut().changed = true;
        let mut readdress = self.place_band_runs(index, runs, kept_runs);
        readdress |= self.place_overlay_parts(delta, runs, index, &totals, frame, placed);
        if emitters_need > 0
            || self
                .band
                .as_deref()
                .is_some_and(|b| b.emitter_part(index as u32).is_some())
        {
            readdress |= self.place_emitters(delta, runs, index, emitters_need, frame);
        }
        if readdress {
            self.band_mut().addresses_dirty = true;
        }
    }

    /// Cold twin of [`Self::place_all`] for overlay-band segments. Kept
    /// separate so [`Self::place_all`] remains single-caller inlined into the
    /// hot [`Self::place`] loop; keep both twins in sync. A segment that
    /// neither holds nor writes a series run is placed over the chart-free
    /// kinds (its row's kinds are exactly the parts that hold a place).
    #[cold]
    #[inline(never)]
    fn place_overlay_parts(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        index: usize,
        totals: &[u32; DRAWN.len()],
        frame: Frame,
        placed: &mut Placed,
    ) -> bool {
        let series = SERIES as usize;
        if totals[series] > 0 || self.table.rows()[index].kinds & 1 << series != 0 {
            self.place_overlay_parts_over::<ALL_KINDS>(delta, runs, index, totals, frame, placed)
        } else {
            self.place_overlay_parts_over::<CHART_FREE>(delta, runs, index, totals, frame, placed)
        }
    }

    /// [`Self::place_overlay_parts`] over the first `K` kinds.
    #[inline]
    fn place_overlay_parts_over<const K: usize>(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        index: usize,
        totals: &[u32; DRAWN.len()],
        frame: Frame,
        placed: &mut Placed,
    ) -> bool {
        let mut readdress = false;
        for (slot, &need) in totals[..K].iter().enumerate() {
            readdress |= self.place_part(index, slot, need, frame);
        }
        let parts = self.table.rows()[index].parts;
        for (slot, part) in parts[..K].iter().enumerate() {
            if let Place::Retained(_) = part.place {
                placed.records[slot] += totals[slot];
                if part.fresh_for != frame.fence.open() {
                    placed.stale[slot] += totals[slot];
                }
            }
        }
        for (slot, part) in parts[..K].iter().enumerate() {
            if let Place::Transient { first } = part.place {
                self.copy_transient(delta, runs, slot, first, totals[slot]);
            }
        }
        readdress
    }

    /// Classify the runs of an overlay-band (`Layer::Overlay`) segment write,
    /// admitting [`KindId::Emitter`] alongside drawn kinds and effect barriers.
    #[cold]
    fn tally_overlay_runs(&mut self, runs: &[Run]) -> ([u32; DRAWN.len()], usize, u32) {
        let mut totals = [0u32; DRAWN.len()];
        let mut kept_runs = 0usize;
        let mut emitters_need = 0u32;
        for run in runs {
            if run.kind == KindId::Emitter {
                if run.row >= self.max_rows {
                    self.stats.row_out_of_range += 1;
                    continue;
                }
                if run.count == 0 {
                    continue;
                }
                kept_runs += 1;
                emitters_need += run.count;
                continue;
            }
            if let Some(kept) = self.tally::<ALL_KINDS>(run) {
                kept_runs += 1;
                if let Kept::Draw(slot) = kept {
                    totals[slot] += run.count;
                }
            }
        }
        (totals, kept_runs, emitters_need)
    }

    /// Free the emitter block owned by `index` (if any) and drop it from
    /// `BandStore::emitter_parts`.
    #[cold]
    fn release_emitters(&mut self, index: usize, frame: Frame) {
        let Some(band) = self.band.as_deref_mut() else {
            return;
        };
        let Some((pos, part)) = band.emitter_part(index as u32) else {
            return;
        };
        band.emitter_parts.remove(pos);
        if let Place::Retained(block) = part.place {
            band.emitter_alloc.free(block, frame.reader());
            band.emitter_live = band.emitter_live.saturating_sub(part.used);
            band.list_dirty = true;
            band.schedule.dirty = true;
        }
    }

    /// Place an overlay segment's emitter records in the dedicated emitter
    /// slab, mirroring them into `BandStore::emitter_records`. Returns whether
    /// the block's address changed.
    #[cold]
    fn place_emitters(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        index: usize,
        need: u32,
        frame: Frame,
    ) -> bool {
        let existing = self
            .band
            .as_deref()
            .and_then(|b| b.emitter_part(index as u32));
        if need == 0 {
            if existing.is_some() {
                self.release_emitters(index, frame);
                return true;
            }
            return false;
        }
        if let Some((pos, part)) = existing
            && let Place::Retained(block) = part.place
            && capacity_for(need) == block.capacity
        {
            self.stats.rewrites_in_place += 1;
            let max_rows = self.max_rows;
            let band = self.band_mut();
            band.emitter_parts[pos].1.used = need;
            band.emitter_live = band.emitter_live - part.used + need;
            Self::copy_emitter_shadow(band, delta, runs, max_rows, block.first, need);
            band.placed_emitters += need;
            if part.fresh_for != frame.fence.open() {
                band.placed_emitters_stale += need;
            }
            band.list_dirty = true;
            band.schedule.dirty = true;
            return false;
        }
        if existing.is_some() {
            self.stats.moves += 1;
            self.release_emitters(index, frame);
        }
        let Some((block, fresh)) = self.alloc_or_grow_emitter(need, frame) else {
            self.stats.not_drawn += 1;
            return existing.is_some();
        };
        let new_part = Part {
            place: Place::Retained(block),
            used: need,
            fresh_for: if fresh { frame.fence.open() } else { 0 },
        };
        let max_rows = self.max_rows;
        let band = self.band_mut();
        let pos = band
            .emitter_parts
            .binary_search_by_key(&(index as u32), |&(seg, _)| seg)
            .unwrap_or_else(|p| p);
        // Counted like the other band lists' growth (cold: a new emitter
        // segment past the list's capacity).
        let grows = band.emitter_parts.len() == band.emitter_parts.capacity();
        band.emitter_parts.insert(pos, (index as u32, new_part));
        band.emitter_live += need;
        Self::copy_emitter_shadow(band, delta, runs, max_rows, block.first, need);
        band.placed_emitters += need;
        if !fresh {
            band.placed_emitters_stale += need;
        }
        band.list_dirty = true;
        band.schedule.dirty = true;
        self.stats.table_grows += u64::from(grows);
        true
    }

    #[cold]
    fn alloc_or_grow_emitter(&mut self, need: u32, frame: Frame) -> Option<(alloc::Block, bool)> {
        let max_emitters = self.emitter_cfg.1;
        let band = self.band_mut();
        if let Some(found) = band.emitter_alloc.alloc(need, frame.fence.done) {
            return Some(found);
        }
        let retained = band.emitter_alloc.capacity();
        let wanted = (2 * retained)
            .max(retained + capacity_for(need))
            .min(max_emitters);
        if wanted <= retained {
            return None;
        }
        let keep = band.emitter_grow.map_or(retained, |grow| grow.keep);
        band.emitter_grow = Some(Grow {
            records: wanted,
            keep,
        });
        band.emitter_alloc.grow(wanted);
        band.emitter_records
            .resize(wanted as usize, bytemuck::Zeroable::zeroed());
        band.addresses_dirty = true;
        let found = band.emitter_alloc.alloc(need, frame.fence.done);
        self.stats.slab_grows += 1;
        found
    }

    #[cold]
    fn copy_emitter_shadow(
        band: &mut BandStore,
        delta: &FrameDelta,
        runs: &[Run],
        max_rows: u32,
        first: u32,
        need: u32,
    ) {
        let mut at = first as usize;
        for run in runs {
            if run.kind == KindId::Emitter && run.count > 0 && run.row < max_rows {
                let src: &[EmitterRec] = bytemuck::cast_slice(delta.run_bytes(run));
                band.emitter_records[at..at + src.len()].copy_from_slice(src);
                at += src.len();
            }
        }
        debug_assert_eq!(at, first as usize + need as usize);
    }

    /// Emitter records placed by the most recent [`Self::apply_structure`]
    /// (`(total, stale)`).
    pub(crate) fn take_placed_emitters(&mut self) -> (u32, u32) {
        let Some(band) = self.band.as_deref_mut() else {
            return (0, 0);
        };
        (
            std::mem::take(&mut band.placed_emitters),
            std::mem::take(&mut band.placed_emitters_stale),
        )
    }

    /// The emitter slab growth requested by this apply; taken once.
    pub(crate) fn take_emitter_grow(&mut self) -> Option<Grow> {
        self.band.as_deref_mut()?.emitter_grow.take()
    }

    /// Write a delta's retained emitter records selected by `filter` through
    /// `sink`; returns bytes written.
    #[cold]
    #[inline(never)]
    pub(crate) fn write_emitters(
        &mut self,
        delta: &FrameDelta,
        filter: Filter,
        frame: Frame,
        sink: &mut dyn Sink,
    ) -> u64 {
        let Some(band) = self.band.as_deref() else {
            return 0;
        };
        let size = EMITTER_RECORD_SIZE as u64;
        let max_rows = self.max_rows;
        let mut bytes = 0;
        for write in delta.segments() {
            let Some((_, part)) = band.emitter_part(write.id.index()) else {
                continue;
            };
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
                if run.kind == KindId::Emitter && run.count > 0 && run.row < max_rows {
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

    /// Whether any live overlay segment currently owns emitter records.
    pub(crate) fn has_emitters(&self) -> bool {
        self.band.as_deref().is_some_and(|b| b.emitter_live > 0)
    }

    /// Whether the cached emitter schedule needs refreshing due to structural
    /// emitter changes.
    pub(crate) fn emitter_schedule_dirty(&self) -> bool {
        self.band.as_deref().is_some_and(|b| b.schedule.dirty)
    }

    /// Force the next `update_band` pass to rebuild `BandState::items`.
    pub(crate) fn mark_band_list_dirty(&mut self) {
        if let Some(band) = self.band.as_deref_mut() {
            band.list_dirty = true;
        }
    }

    /// CPU shadow of the emitter slab.
    pub(crate) fn emitter_records(&self) -> &[EmitterRec] {
        self.band
            .as_deref()
            .map_or(&[], |b| b.emitter_records.as_slice())
    }

    /// Synchronize the cached emitter wake/transition schedule at
    /// `(planned_ns, scale)`. Runs in `O(1)` (four comparisons, zero scans) on
    /// steady forward ticks while `planned_ns < next_transition_ns`.
    pub(crate) fn sync_emitter_schedule(&mut self, planned_ns: u64, scale: f32) -> EmitterTick {
        let Some(band) = self.band.as_deref_mut() else {
            return EmitterTick::NONE;
        };
        let scale_bits = scale.to_bits();
        if band.emitter_live == 0 {
            let had_any = band.schedule.any_drawing || band.schedule.dirty;
            band.schedule = EmitterSchedule {
                evaluated_ns: planned_ns,
                scale_bits,
                ..EmitterSchedule::EMPTY
            };
            return EmitterTick {
                items_changed: had_any,
                any_drawing: false,
                needs_rebase: false,
            };
        }
        let s = &mut band.schedule;
        if !s.dirty
            && s.scale_bits == scale_bits
            && planned_ns >= s.evaluated_ns
            && planned_ns < s.next_transition_ns
        {
            s.evaluated_ns = planned_ns;
            return EmitterTick {
                items_changed: false,
                any_drawing: s.any_drawing,
                needs_rebase: planned_ns >= s.next_rebase_ns,
            };
        }
        let mut any_drawing = false;
        let mut oneshot_drawing = false;
        let mut oneshot_future_start_ns: Option<u64> = None;
        let mut loop_min_step_ns: Option<u64> = None;
        let mut loop_future_start_ns: Option<u64> = None;
        let mut next_transition_ns = u64::MAX;
        let mut next_rebase_ns = u64::MAX;
        for &(_, part) in &band.emitter_parts {
            let Place::Retained(block) = part.place else {
                continue;
            };
            let start = block.first as usize;
            let end = start + part.used as usize;
            for rec in &band.emitter_records[start..end] {
                if rec.draw_instances() == 0 || is_invisible_loop(rec, scale) {
                    continue;
                }
                let start_ns = rec.start_time_ns();
                match rec.life_ns() {
                    // A zero life without the loop bit has expired whenever
                    // it is evaluated: no draw, no wake, no transition.
                    Some(0) => {}
                    Some(life_ns) => {
                        let end_ns = start_ns.saturating_add(life_ns);
                        if planned_ns < start_ns {
                            oneshot_future_start_ns = Some(
                                oneshot_future_start_ns.map_or(start_ns, |cur| cur.min(start_ns)),
                            );
                            next_transition_ns = next_transition_ns.min(start_ns);
                        } else if planned_ns < end_ns {
                            any_drawing = true;
                            oneshot_drawing = true;
                            next_transition_ns = next_transition_ns.min(end_ns);
                        }
                    }
                    None => {
                        if let Some(rebase_at) = ambient_next_rebase_ns(rec) {
                            next_rebase_ns = next_rebase_ns.min(rebase_at);
                        }
                        if planned_ns < start_ns {
                            loop_future_start_ns = Some(
                                loop_future_start_ns.map_or(start_ns, |cur| cur.min(start_ns)),
                            );
                            next_transition_ns = next_transition_ns.min(start_ns);
                        } else {
                            any_drawing = true;
                            let step = rec.loop_step_ns(scale);
                            loop_min_step_ns =
                                Some(loop_min_step_ns.map_or(step, |cur| cur.min(step)));
                        }
                    }
                }
            }
        }
        band.schedule = EmitterSchedule {
            dirty: false,
            evaluated_ns: planned_ns,
            scale_bits,
            any_drawing,
            oneshot_drawing,
            oneshot_future_start_ns,
            loop_min_step_ns,
            loop_future_start_ns,
            next_transition_ns,
            next_rebase_ns,
        };
        EmitterTick {
            items_changed: true,
            any_drawing,
            needs_rebase: planned_ns >= next_rebase_ns,
        }
    }

    /// Next host timestamp (nanoseconds) when overlay-band emitters need a
    /// frame (`Some(0)`: every refresh), or `None` when idle or not
    /// `visible`. `O(1)` read of the cached schedule.
    pub(crate) fn emitter_wake_ns(&self, visible: bool) -> Option<u64> {
        if !visible {
            return None;
        }
        let band = self.band.as_deref()?;
        if band.emitter_live == 0 {
            return None;
        }
        let s = &band.schedule;
        let oneshot = if s.oneshot_drawing {
            Some(0)
        } else {
            s.oneshot_future_start_ns
        };
        let step_wake = s
            .loop_min_step_ns
            .map(|step| s.evaluated_ns.saturating_add(step));
        let looping = match (step_wake, s.loop_future_start_ns) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match (oneshot, looping) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Count ambient loops ([`EmitterRec::is_looping`]) whose `start_ns` lags
    /// `planned_ns` past the 60 s rebase threshold.
    #[cold]
    #[inline(never)]
    pub(crate) fn count_ambient_rebases(&self, planned_ns: u64) -> u64 {
        let Some(band) = self.band.as_deref() else {
            return 0;
        };
        if band.emitter_live == 0 {
            return 0;
        }
        let mut count = 0u64;
        for &(_, part) in &band.emitter_parts {
            let Place::Retained(block) = part.place else {
                continue;
            };
            let start = block.first as usize;
            let end = start + part.used as usize;
            for rec in &band.emitter_records[start..end] {
                if ambient_rebased_start(rec, planned_ns).is_some() {
                    count += 1;
                }
            }
        }
        count
    }

    /// Rebase ambient loops ([`EmitterRec::is_looping`]) in the CPU shadow, write the
    /// updated 64-byte records to the GPU emitter slab through `sink`, and
    /// advance the cached `next_rebase_ns` watermark.
    #[cold]
    #[inline(never)]
    pub(crate) fn rebase_ambient_emitters(&mut self, planned_ns: u64, sink: &mut dyn Sink) {
        let Some(band) = self.band.as_deref_mut() else {
            return;
        };
        if band.emitter_live == 0 {
            return;
        }
        let size = EMITTER_RECORD_SIZE as u64;
        let mut next_rebase_ns = u64::MAX;
        for i in 0..band.emitter_parts.len() {
            let part = band.emitter_parts[i].1;
            let Place::Retained(block) = part.place else {
                continue;
            };
            let start = block.first as usize;
            let end = start + part.used as usize;
            for idx in start..end {
                if let Some(next_start) =
                    ambient_rebased_start(&band.emitter_records[idx], planned_ns)
                {
                    band.emitter_records[idx].set_start_time_ns(next_start);
                    sink.write(
                        idx as u64 * size,
                        bytemuck::bytes_of(&band.emitter_records[idx]),
                    );
                }
                if let Some(rebase_at) = ambient_next_rebase_ns(&band.emitter_records[idx]) {
                    next_rebase_ns = next_rebase_ns.min(rebase_at);
                }
            }
        }
        band.schedule.next_rebase_ns = next_rebase_ns;
    }

    /// Cold twin of [`Self::place_runs`] for overlay-band writes: stores kept
    /// runs without touching retained footprints, layering, or damage notes
    /// (keeping [`Self::place_runs`] single-caller inlined in [`Self::place`];
    /// keep both twins in sync). Returns whether any run's kind, count, or
    /// length changed (requiring `band_painter` to refresh).
    #[cold]
    #[inline(never)]
    fn place_band_runs(&mut self, index: usize, runs: &[Run], kept_runs: usize) -> bool {
        let max_rows = self.max_rows;
        let same_len = self.table.runs_of(index).len() == kept_runs;
        // New run slots, for a count that changed: the band's list is
        // walked again. A compaction that moved every segment's runs is
        // seen by both refreshes (`compactions_seen`): the retained list
        // keeps its entries otherwise (F-771).
        if self.table.replace_runs(index, kept_runs) {
            self.band_mut().painter_dirty = true;
        }
        let mut readdress = !same_len;
        let mut flags_changed = 0u8;
        let slots = self.table.runs_of_mut(index);
        let every = kept_runs == runs.len();
        let mut at = 0;
        for run in runs {
            if !every && !is_band_kept(run, max_rows) {
                continue;
            }
            let new = RunInfo {
                bounds: run.bounds,
                count: run.count,
                row: run.row,
                pad: run.pad,
                kind: run.kind,
                flags: run.flags,
                ..RunInfo::default()
            };
            let slot = &mut slots[at];
            // A class flip ([`CLASS_AND_PIPE`]) changes the entry's pipeline
            // or strip, as in [`Self::place_runs`].
            readdress |= slot.kind != new.kind || slot.count != new.count;
            flags_changed |= slot.flags ^ new.flags;
            *slot = new;
            at += 1;
        }
        debug_assert_eq!(at, kept_runs, "the band runs stored are the runs kept");
        readdress || flags_changed & CLASS_AND_PIPE != 0
    }

    /// Whether the store keeps `run`, as [`kept`] decides, with the
    /// records of a kind it does not draw, or a row past the table,
    /// counted. Each run is classified once.
    #[inline]
    fn tally<const K: usize>(&mut self, run: &Run) -> Option<Kept> {
        let drawn = slot_in::<K>(run.kind);
        if K == CHART_FREE && drawn.is_none() && run.kind == KindId::SeriesDraw {
            return Some(Kept::Series);
        }
        if drawn.is_none() {
            self.stats.unsupported_records += u64::from(run.count);
        } else if run.row >= self.max_rows {
            self.stats.row_out_of_range += 1;
        }
        if run.count == 0 || run.row >= self.max_rows {
            return None;
        }
        match drawn {
            Some(slot) => Some(Kept::Draw(slot)),
            None => (run.kind == KindId::Effect).then_some(Kept::Barrier),
        }
    }

    /// [`Self::place`]'s parts for a segment of the kind in `S` or none,
    /// written by one run of that kind or keeping no drawn run: its part
    /// placed, counted and, when transient, filled.
    /// Whether the part's place changed.
    #[expect(
        clippy::inline_always,
        reason = "two call sites a slot (place_writes' two copies): left to the compiler it is outlined, a call a write"
    )]
    #[inline(always)]
    fn place_one<const S: usize>(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        index: usize,
        need: u32,
        frame: Frame,
        placed: &mut Placed,
    ) -> bool {
        #[cfg(test)]
        {
            self.paths.0 += 1;
        }
        let readdress = self.place_part(index, S, need, frame);
        let part = self.table.rows()[index].parts[S];
        match part.place {
            Place::Retained(_) => {
                placed.records[S] += need;
                if part.fresh_for != frame.fence.open() {
                    placed.stale[S] += need;
                }
            }
            Place::Transient { first } => self.copy_transient(delta, runs, S, first, need),
            Place::None => {}
        }
        readdress
    }

    /// [`Self::place`]'s parts for a segment of several kinds, before or
    /// after the write, or a write of several runs that keeps any: each
    /// kind's part
    /// placed, then counted, then the transient ones filled. Whether any
    /// part's place changed.
    #[inline]
    fn place_all<const K: usize>(
        &mut self,
        delta: &FrameDelta,
        runs: &[Run],
        index: usize,
        totals: &[u32; DRAWN.len()],
        frame: Frame,
        placed: &mut Placed,
    ) -> bool {
        #[cfg(test)]
        {
            self.paths.1 += 1;
        }
        let mut readdress = false;
        for (slot, &need) in totals[..K].iter().enumerate() {
            readdress |= self.place_part(index, slot, need, frame);
        }
        // The parts as placed, read once: copying transient records
        // moves no part.
        let parts = self.table.rows()[index].parts;
        for (slot, part) in parts[..K].iter().enumerate() {
            if let Place::Retained(_) = part.place {
                placed.records[slot] += totals[slot];
                if part.fresh_for != frame.fence.open() {
                    placed.stale[slot] += totals[slot];
                }
            }
        }
        for (slot, part) in parts[..K].iter().enumerate() {
            if let Place::Transient { first } = part.place {
                self.copy_transient(delta, runs, slot, first, totals[slot]);
            }
        }
        readdress
    }

    /// Store a write's kept runs. A run that keeps its slot and its shape
    /// ([`RunInfo::same_shape`]) keeps its cached footprint and layer; any
    /// other is stale, and the footprints it had are vacated. `moved`: the
    /// live segment changed its place in painter's order, so all its runs
    /// are. Whether the runs' kinds, counts or classes ([`CLASS`])
    /// changed, which the painter entries read again. `K`: the kinds the
    /// caller walks; over [`CHART_FREE`] no kept run is a series draw, so
    /// the series mode is not compared.
    #[expect(
        clippy::inline_always,
        reason = "two call sites (place_writes' two copies): left to the compiler it is outlined, a call a write"
    )]
    #[inline(always)]
    fn place_runs<const K: usize>(
        &mut self,
        index: usize,
        runs: &[Run],
        kept_runs: usize,
        moved: bool,
    ) -> bool {
        let max_rows = self.max_rows;
        let same_len = self.table.runs_of(index).len() == kept_runs;
        if !same_len || moved {
            Self::vacate(
                &mut self.vacated,
                &mut self.vacated_overflow,
                self.table.runs_of(index),
            );
            self.notes.gone(self.table.runs_of(index));
            self.geometry_dirty = true;
        }
        if self.table.replace_runs(index, kept_runs) {
            // New run slots: the refresh splices the segment's entries (a
            // compaction it made, or a move in order, walks the list).
            self.recounted = true;
            self.note_window(index);
        }
        let (mut stale, mut regroup) = (false, false);
        let mut readdress = !same_len || moved;
        let mut flags_changed = 0u8;
        let mut reshaped = false;
        // The segment's first painter entry: its runs' entries follow in
        // order while it keeps its runs and its place (a splice at the
        // refresh moves the range with it).
        let first_entry = self.table.rows()[index].painter;
        let slots = self.table.runs_of_mut(index);
        // A write that keeps every run checks none of them again.
        let every = kept_runs == runs.len();
        let mut at = 0;
        for run in runs {
            if !every && kept(run, max_rows).is_none() {
                continue;
            }
            let new = RunInfo {
                bounds: run.bounds,
                count: run.count,
                row: run.row,
                pad: run.pad,
                kind: run.kind,
                flags: run.flags,
                ..RunInfo::default()
            };
            let slot = &mut slots[at];
            let flags_diff = slot.flags ^ new.flags;
            readdress |= slot.kind != new.kind || slot.count != new.count;
            flags_changed |= flags_diff;
            if same_len && !moved && slot.same_shape_in::<K>(&new, flags_diff) {
                slot.count = run.count;
                slot.flags = run.flags;
            } else {
                if same_len && !moved {
                    // A kept slot: what it overlapped is checked. A new row
                    // may put it in another container's group; a run that
                    // becomes an effect barrier, or stops being one, leaves
                    // its group or joins one; and a new kind moves the run
                    // to another slot of its group's profile, which the
                    // layering then computes whole. A series run's new
                    // pipeline index moves it to another pipeline, which the lists
                    // cut it out for: they are built again, not patched.
                    regroup |= slot.row != new.row
                        || slot.kind != new.kind
                        || (K > CHART_FREE && flags_diff & Run::SERIES_PIPE != 0);
                    self.notes.gone_one(slot);
                    if slot.container != NO_CONTAINER {
                        if self.vacated.len() < self.vacated.capacity() {
                            self.vacated.push((slot.container, slot.foot));
                        } else {
                            self.vacated_overflow = true;
                        }
                    }
                    reshaped = true;
                }
                *slot = new;
                stale = true;
            }
            at += 1;
        }
        // `kept`, [`Self::tally`] and [`Self::place`]'s loop each hold the
        // rule; a drift between them would leave a stored run stale.
        debug_assert_eq!(at, kept_runs, "the runs stored are the runs kept");
        if reshaped {
            if self.reshaped.len() < self.reshaped.capacity() {
                self.reshaped.push((first_entry, first_entry + at as u32));
            } else {
                self.reshaped_overflow = true;
            }
        }
        if regroup {
            self.note_window(index);
        }
        self.geometry_dirty |= stale;
        self.regroup_since |= regroup;
        readdress || flags_changed & CLASS_AND_PIPE != 0
    }

    /// Note the segment at `index` for the refresh's splice.
    #[inline]
    fn note_window(&mut self, index: usize) {
        if self.noted.len() < self.note_limit {
            self.noted.push(index as u32);
        } else {
            self.noted_overflow = true;
        }
    }

    /// Give the segment at `index` room for `need` records of the kind in
    /// `slot`: its block when the class is unchanged, else a new block, or a
    /// transient span past the budget. Whether the part's place changed.
    #[inline]
    fn place_part(&mut self, index: usize, slot: usize, need: u32, frame: Frame) -> bool {
        let part = self.table.rows()[index].parts[slot];
        match part.place {
            Place::Retained(block) if need > 0 && capacity_for(need) == block.capacity => {
                self.table.rows_mut()[index].parts[slot].used = need;
                self.stats.rewrites_in_place += 1;
                false
            }
            // No records of the kind, before or now.
            Place::None if need == 0 => false,
            _ => self.move_part(index, slot, part, need, frame),
        }
    }

    /// [`Self::place_part`] past its two quick cases: free the part's place
    /// and take a new one. Out of line, so a rewrite in place stays short.
    #[inline(never)]
    fn move_part(
        &mut self,
        index: usize,
        slot: usize,
        part: Part,
        need: u32,
        frame: Frame,
    ) -> bool {
        if part.place != Place::None {
            if need > 0 {
                self.stats.moves += 1;
            }
            Self::release(&mut self.allocs, &mut self.transient, slot, part, frame);
            // Off the table before a pack walks it.
            self.table.rows_mut()[index].parts[slot] = Part::default();
        }
        let mut placed = Part::default();
        if need > 0 {
            // Every series record takes its place here: the window holds a
            // chart from now on, until it is all gone ([`Self::retire`]).
            if slot == SERIES as usize {
                self.chart = true;
            }
            let bytes = u64::from(capacity_for(need)) * SIZES[slot] as u64;
            let retained = if self.budget.admits(self.held(), bytes) {
                self.alloc_or_grow(slot, need, frame)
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
        let segment = &mut self.table.rows_mut()[index];
        segment.parts[slot] = placed;
        if placed.place == Place::None {
            segment.kinds &= !(1 << slot);
        } else {
            segment.kinds |= 1 << slot;
        }
        placed.place != part.place
    }

    /// A block of the kind's retained space, the space grown first when no
    /// block holds `need` records.
    fn alloc_or_grow(
        &mut self,
        slot: usize,
        need: u32,
        frame: Frame,
    ) -> Option<(alloc::Block, bool)> {
        if let Some(found) = self.allocs[slot].alloc(need, frame.fence.done) {
            return Some(found);
        }
        let retained = self.allocs[slot].capacity();
        let region = self.transient[slot].capacity();
        let room = self.max_records[slot].saturating_sub(region);
        // A kind that starts with no retained space (series draws, in a
        // window with no chart yet) is made with room to spare: its next
        // chart then fits without a growth, which waits for the GPU.
        let first = if retained == 0 {
            (2 * capacity_for(need)).max(FIRST_RECORDS)
        } else {
            0
        };
        let wanted = (2 * retained)
            .max(retained + capacity_for(need))
            .max(first)
            .min(room);
        if wanted <= retained {
            return None;
        }
        self.note_grow(slot, wanted + region, retained);
        self.allocs[slot].grow(wanted);
        self.transient[slot].relocate(wanted, region);
        self.addresses_all = true;
        if let Some(band) = self.band.as_deref_mut() {
            band.addresses_dirty = true;
        }
        self.allocs[slot].alloc(need, frame.fence.done)
    }

    /// Note that the kind's slab grows to `records`, from a slab whose
    /// retained space held `retained` records.
    fn note_grow(&mut self, slot: usize, records: u32, retained: u32) {
        self.stats.slab_grows += 1;
        self.grew = true;
        let keep = self.grows[slot].map_or(retained, |grow| grow.keep);
        self.grows[slot] = Some(Grow { records, keep });
    }

    /// Whether a placement asked a slab to grow since the last
    /// [`Self::take_grows`]: an apply with none skips the growth step at
    /// this one test.
    #[inline]
    pub(crate) const fn grew(&self) -> bool {
        self.grew
    }

    /// The slabs to grow before this apply writes any record; taken once.
    pub(crate) fn take_grows(&mut self) -> [Option<Grow>; DRAWN.len()] {
        self.grew = false;
        std::mem::take(&mut self.grows)
    }

    /// A span of the kind's transient region, packed first when needed and
    /// grown when too small, or nothing (counted) past the slab's limit.
    fn place_transient(&mut self, slot: usize, need: u32) -> Part {
        if !self.transient[slot].fits(need) {
            let retained = self.allocs[slot].capacity();
            let region = self.transient[slot].capacity();
            let room = self.max_records[slot].saturating_sub(retained);
            let wanted = (2 * region)
                .max(self.transient[slot].live() + need)
                .min(room);
            if wanted > region {
                self.note_grow(slot, retained + wanted, retained);
                self.transient[slot].relocate(retained, wanted);
                self.addresses_all = true;
                if let Some(band) = self.band.as_deref_mut() {
                    band.addresses_dirty = true;
                }
            }
        }
        let region = &self.transient[slot];
        if !region.fits(need) {
            self.stats.not_drawn += 1;
            // A series run kept with no place still makes a painter entry
            // of the series kind: the store walks every kind until the next
            // FULL delta ([`Self::holds_series`]).
            self.series_unplaced |= slot == SERIES as usize;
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
        self.addresses_all = true;
        if let Some(band) = self.band.as_deref_mut() {
            band.addresses_dirty = true;
        }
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
        let kind = DRAWN[slot];
        let size = SIZES[slot];
        let arena = delta.arena().as_bytes();
        let span = self.transient[slot].span_mut(first, need);
        let mut at = 0;
        for run in runs {
            if run.kind == kind && run.count > 0 && run.row < self.max_rows {
                debug_check_slim(delta, run);
                let start = run.offset as usize;
                let bytes = &arena[start..start + run.count as usize * size];
                span[at..at + bytes.len()].copy_from_slice(bytes);
                at += bytes.len();
            }
        }
        self.stats.record_bytes += at as u64;
    }

    /// Write a delta's retained records of the kind in `slot` that `filter`
    /// selects through `sink`; returns the bytes written.
    #[inline]
    pub(crate) fn write_records<S: Sink + ?Sized>(
        &mut self,
        delta: &FrameDelta,
        slot: usize,
        filter: Filter,
        frame: Frame,
        sink: &mut S,
    ) -> u64 {
        let kind = DRAWN[slot];
        let size = SIZES[slot];
        let size_u64 = size as u64;
        let arena = delta.arena().as_bytes();
        let max_rows = self.max_rows;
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
            let mut at = u64::from(block.first) * size_u64;
            for run in delta.runs_of(write) {
                if run.kind == kind && run.count > 0 && run.row < max_rows {
                    debug_check_slim(delta, run);
                    let start = run.offset as usize;
                    let source = &arena[start..start + run.count as usize * size];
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
    fn apply_order(&mut self, delta: &FrameDelta) {
        if self.band_live != 0 {
            self.apply_order_with_band(delta);
            return;
        }
        for edit in delta.order_edits() {
            if let Some(segment) = self.table.get_mut(edit.id.index() as usize)
                && segment.live
                && segment.generation == edit.id.generation()
                && segment.key != edit.key
            {
                segment.key = edit.key;
                self.moved_in_order(edit.id.index() as usize);
            }
        }
    }

    /// Cold twin of [`Self::apply_order`] when overlay-band segments are live;
    /// split to keep [`Self::apply_order`]'s non-band loop free of band
    /// branches. Keep both twins in sync.
    #[cold]
    #[inline(never)]
    fn apply_order_with_band(&mut self, delta: &FrameDelta) {
        for edit in delta.order_edits() {
            if let Some(segment) = self.table.get_mut(edit.id.index() as usize)
                && segment.live
                && segment.generation == edit.id.generation()
                && segment.key != edit.key
            {
                segment.key = edit.key;
                if segment.layer == Layer::Overlay {
                    segment.order_at = UNSORTED;
                    let band = self.band_mut();
                    band.order_dirty = true;
                    band.changed = true;
                } else {
                    self.moved_in_order(edit.id.index() as usize);
                }
            }
        }
    }

    /// The segment at `index` moved in painter's order: the list is sorted
    /// again, its runs' layers are computed again, what they overlapped is
    /// checked, and where they drew is noted as damage.
    fn moved_in_order(&mut self, index: usize) {
        self.order_dirty = true;
        self.table.rows_mut()[index].order_at = UNSORTED;
        Self::vacate(
            &mut self.vacated,
            &mut self.vacated_overflow,
            self.table.runs_of(index),
        );
        self.notes.gone(self.table.runs_of(index));
        for run in self.table.runs_of_mut(index) {
            run.stale = true;
        }
        self.geometry_dirty = true;
    }

    /// The live segment a rekey or edit applies to: of its generation.
    fn target(&self, edit: &OrderEdit) -> Option<usize> {
        let index = edit.id.index() as usize;
        let segment = self.table.get(index)?;
        (segment.live && segment.generation == edit.id.generation()).then_some(index)
    }

    /// Write a delta's rekeys that keep the order, before anything else of
    /// it: each writes the key of the live segment of its generation, in
    /// the table and in the sorted order, and nothing else. A segment
    /// rekeyed and then re-recorded with that key is then a rewrite in
    /// place. How many keys changed: [`Self::check_rekeys`] takes it once
    /// the delta's removals, writes and order edits are in.
    ///
    /// Non-band fast path; see cold twin [`Self::write_rekeys_with_band`].
    fn write_rekeys(&mut self, delta: &FrameDelta) -> u64 {
        if self.table.live() == 0 {
            // Nothing to rekey: the store is empty, or a FULL delta just
            // emptied it.
            return 0;
        }
        let mut written = 0;
        for rekey in delta.rekeys() {
            let Some(index) = self.target(rekey) else {
                continue;
            };
            let segment = &mut self.table.rows_mut()[index];
            if segment.key == rekey.key {
                continue;
            }
            segment.key = rekey.key;
            written += 1;
            // A segment moved since the last sort has no entry to write
            // (`UNSORTED` is past the end); it is laid out again anyway.
            if let Some(entry) = self.order.get_mut(segment.order_at as usize) {
                debug_assert_eq!(entry.2, index as u32, "order_at names its entry");
                entry.1 = rekey.key;
            }
        }
        written
    }

    /// Cold twin of [`Self::write_rekeys`] when overlay-band segments are
    /// live, updating either `self.order` or `BandStore::order` by layer so
    /// the non-band fast path stays single-call-site and branch-free. Keep
    /// both twins in sync.
    #[cold]
    #[inline(never)]
    fn write_rekeys_with_band(&mut self, delta: &FrameDelta) -> u64 {
        if self.table.live() == 0 {
            if let Some(band) = self.band.as_deref_mut() {
                band.rekeyed = 0;
            }
            return 0;
        }
        let (mut base_written, mut band_written) = (0, 0);
        for rekey in delta.rekeys() {
            let Some(index) = self.target(rekey) else {
                continue;
            };
            let segment = &mut self.table.rows_mut()[index];
            if segment.key == rekey.key {
                continue;
            }
            segment.key = rekey.key;
            let order_at = segment.order_at as usize;
            if segment.layer == Layer::Overlay {
                band_written += 1;
                if let Some(band) = self.band.as_deref_mut()
                    && let Some(entry) = band.order.get_mut(order_at)
                {
                    debug_assert_eq!(entry.1, index as u32, "order_at names its band entry");
                    entry.0 = rekey.key;
                }
            } else {
                base_written += 1;
                if let Some(entry) = self.order.get_mut(order_at) {
                    debug_assert_eq!(entry.2, index as u32, "order_at names its entry");
                    entry.1 = rekey.key;
                }
            }
        }
        if let Some(band) = self.band.as_deref_mut() {
            band.rekeyed = band_written;
        }
        base_written
    }

    /// Check the promise of the rekeys [`Self::write_rekeys`] wrote
    /// (`written` keys changed), once the rest of the delta is in: no sort,
    /// no layering and no damage follow when it holds.
    ///
    /// An entry of the sorted order is current while its segment has not
    /// been removed, moved or placed anew since the last sort: the
    /// segment's `order_at` still points at it. Any other entry is skipped,
    /// since its segment is laid out again anyway. The mark holds until the
    /// next sort: a segment moved away and back has an entry that matches
    /// its key again, but rekeys checked in between were free to cross it.
    /// So the current entries only shrink between sorts, and they always
    /// sort by their own keys: a sort leaves them so, only rekeys write
    /// their keys, rekeys that keep the order keep them so, and a fallback
    /// marks every segment it rekeyed. They still sort after this delta
    /// exactly when each rekeyed entry sorts between its nearest current
    /// neighbours, and then no rekeyed segment crossed one laid out as
    /// before: a respread across the keys of segments this delta removes
    /// or moves keeps the order.
    ///
    /// Each rekey is checked at its index, whatever generation is live
    /// there now: a rekey and then a write of a newer generation with the
    /// rekey's key places no move, and that segment's entry holds the key
    /// the rekey wrote.
    ///
    /// When one does not, every rekey of the delta is applied as an order
    /// edit (marked, laid out again, and sorted with the next refresh): an
    /// inversion has a rekeyed segment in it, though not always one of the
    /// pair found.
    ///
    /// Non-band fast path; see cold twin [`Self::check_rekeys_with_band`].
    fn check_rekeys(&mut self, delta: &FrameDelta, written: u64) {
        if written == 0 {
            return;
        }
        let rekeys = delta.rekeys();
        let kept = rekeys.iter().all(|rekey| {
            let index = rekey.id.index() as usize;
            self.table.get(index).is_none_or(|segment| {
                let at = segment.order_at as usize;
                !self.current(at, index) || self.between_current(at)
            })
        });
        if kept {
            self.stats.rekeys += written;
        } else {
            self.stats.rekey_fallbacks += 1;
            for rekey in rekeys {
                let index = rekey.id.index() as usize;
                if self.table.get(index).is_some_and(|segment| segment.live) {
                    self.moved_in_order(index);
                }
            }
        }
    }

    /// Cold twin of [`Self::check_rekeys`] when overlay-band segments are live
    /// or were rekeyed, enforcing the exact same neighbour-order invariants on
    /// `self.order` and `BandStore::order` independently. Keep both twins in
    /// sync.
    #[cold]
    #[inline(never)]
    fn check_rekeys_with_band(&mut self, delta: &FrameDelta, base_written: u64) {
        let band_written = self
            .band
            .as_deref_mut()
            .map_or(0, |b| std::mem::take(&mut b.rekeyed));
        if base_written == 0 && band_written == 0 {
            return;
        }
        let rekeys = delta.rekeys();
        let base_kept = base_written == 0
            || rekeys.iter().all(|rekey| {
                let index = rekey.id.index() as usize;
                self.table.get(index).is_none_or(|segment| {
                    if segment.layer == Layer::Overlay {
                        return true;
                    }
                    let at = segment.order_at as usize;
                    !self.current(at, index) || self.between_current(at)
                })
            });
        let band_kept = band_written == 0
            || rekeys.iter().all(|rekey| {
                let index = rekey.id.index() as usize;
                self.table.get(index).is_none_or(|segment| {
                    if segment.layer != Layer::Overlay {
                        return true;
                    }
                    let at = segment.order_at as usize;
                    !self.current_band(at, index) || self.between_current_band(at)
                })
            });
        if base_kept && band_kept {
            self.stats.rekeys += base_written + band_written;
        } else {
            self.stats.rekey_fallbacks += 1;
            if !base_kept {
                for rekey in rekeys {
                    let index = rekey.id.index() as usize;
                    if self
                        .table
                        .get(index)
                        .is_some_and(|segment| segment.live && segment.layer != Layer::Overlay)
                    {
                        self.moved_in_order(index);
                    }
                }
            }
            if !band_kept {
                for rekey in rekeys {
                    let index = rekey.id.index() as usize;
                    if self
                        .table
                        .get(index)
                        .is_some_and(|segment| segment.live && segment.layer == Layer::Overlay)
                    {
                        self.table.rows_mut()[index].order_at = UNSORTED;
                        let band = self.band_mut();
                        band.order_dirty = true;
                        band.changed = true;
                    }
                }
            }
        }
    }

    /// Whether the sorted order's entry at `at` exists, names `index` (any
    /// index when `None`), and is current: its segment is live and not
    /// removed, moved or placed anew since the last sort.
    fn current(&self, at: usize, index: impl Into<Option<usize>>) -> bool {
        let Some(&(layer, key, named)) = self.order.get(at) else {
            return false;
        };
        let segment = &self.table.rows()[named as usize];
        let current = index.into().is_none_or(|index| index == named as usize)
            && segment.live
            && segment.order_at == at as u32;
        debug_assert!(
            !current
                || (segment.key, segment.layer) == (key, layer) && segment.layer != Layer::Overlay,
            "a current entry holds its retained segment's key and layer"
        );
        current
    }

    /// Whether the entry at `at` sorts after the nearest current entry
    /// before it and before the nearest current entry after it.
    #[inline]
    fn between_current(&self, at: usize) -> bool {
        let here = sort_key(&self.order[at]);
        let before = (0..at).rev().find(|&q| self.current(q, None));
        let after = (at + 1..self.order.len()).find(|&q| self.current(q, None));
        before.is_none_or(|q| sort_key(&self.order[q]) < here)
            && after.is_none_or(|q| here < sort_key(&self.order[q]))
    }

    /// Whether the band's sorted order entry at `at` is current.
    #[cold]
    fn current_band(&self, at: usize, index: impl Into<Option<usize>>) -> bool {
        let Some(band) = self.band.as_deref() else {
            return false;
        };
        let Some(&(key, named)) = band.order.get(at) else {
            return false;
        };
        let segment = &self.table.rows()[named as usize];
        let current = index.into().is_none_or(|index| index == named as usize)
            && segment.live
            && segment.layer == Layer::Overlay
            && segment.order_at == at as u32;
        debug_assert!(
            !current || segment.key == key,
            "a current band entry holds its segment's key"
        );
        current
    }

    /// Whether the band entry at `at` sorts between its nearest current
    /// neighbours.
    #[cold]
    fn between_current_band(&self, at: usize) -> bool {
        let Some(band) = self.band.as_deref() else {
            return false;
        };
        let here = band.order[at];
        let before = (0..at).rev().find(|&q| self.current_band(q, None));
        let after = (at + 1..band.order.len()).find(|&q| self.current_band(q, None));
        before.is_none_or(|q| band.order[q] < here) && after.is_none_or(|q| here < band.order[q])
    }

    /// Bring the retained and overlay-band painter lists up to date: sorted
    /// and walked again after a structural change, or the entries of the
    /// segments written since read again (those whose addresses changed noted,
    /// [`Self::readdressed`]). What changed in the retained painter list since
    /// the last call.
    pub(crate) fn refresh(&mut self) -> PainterChanges {
        if self.holds_series() {
            self.refresh_over::<ALL_KINDS>()
        } else {
            self.refresh_over::<CHART_FREE>()
        }
    }

    /// [`Self::refresh`] over the first `K` kinds: every kind while the
    /// store holds a series draw ([`Self::holds_series`]).
    fn refresh_over<const K: usize>(&mut self) -> PainterChanges {
        let mut changes = PainterChanges {
            reset: std::mem::take(&mut self.reset_since),
            structure: std::mem::take(&mut self.regroup_since),
            ..PainterChanges::default()
        };
        self.readdressed.clear();
        self.readdressed_overflow = false;
        self.windows.clear();
        self.walked = false;
        if self.order_dirty {
            self.sort();
        }
        // A compaction renumbered every run, and past the noted segments
        // the splice does not know which changed (or would cost more than
        // the walk): both walk the list.
        self.painter_dirty |=
            self.noted_overflow || self.table.compactions != self.compactions_seen;
        if self.painter_dirty {
            self.rebuild::<K>();
            self.walked = true;
            changes.structure = true;
            changes.addresses = true;
        } else {
            if !self.noted.is_empty() {
                // Spliced before the address pass, which reads each
                // segment's entries at its rebased place.
                changes.addresses |= self.splice::<K>();
                changes.structure = true;
            }
            if self.addresses_all {
                for at in 0..self.order.len() {
                    let index = self.order[at].2 as usize;
                    changes.addresses |= self.read_addresses::<K>(index);
                }
            } else {
                for at in 0..self.touched.len() {
                    let index = self.touched[at] as usize;
                    if self.table.rows()[index].live {
                        changes.addresses |= self.read_addresses::<K>(index);
                    }
                }
            }
            #[cfg(debug_assertions)]
            {
                if !self.windows.is_empty() {
                    self.check_painter();
                }
            }
        }
        self.noted.clear();
        self.noted_overflow = false;
        self.recounted = false;
        self.touched.clear();
        self.addresses_all = false;
        if self.band.is_some() {
            self.refresh_band();
        }
        changes
    }

    /// Splice the noted segments' entries into the painter list in place
    /// of a walk (F-771): the entries between them move as a block each,
    /// the noted segments' are read again, and the segments past a window
    /// that changed its count take their new first entry. Every noted
    /// segment is live, in a sorted order (a sort walks the list), and its
    /// entries at the last refresh are its `painter` and `painter_len`.
    /// Whether an entry's first record or count changed: any count did,
    /// or, with every count kept (each window in its place), a window's
    /// entry read differently.
    fn splice<const K: usize>(&mut self) -> bool {
        let rows = self.table.rows();
        self.noted
            .sort_unstable_by_key(|&index| rows[index as usize].order_at);
        self.noted.dedup();
        // The reshaped ranges, as their segments, read before any move:
        // each takes its segment's entries after the splice. A range past
        // the list (none is) leaves the layering to walk every entry.
        let mut lost = false;
        for range in &mut self.reshaped {
            match self.painter.get(range.0 as usize) {
                Some(entry) => *range = (entry.seg, 0),
                None => lost = true,
            }
        }
        if lost {
            self.reshaped.clear();
            self.reshaped_overflow = true;
        }
        // The windows, and the entries drawn full that they drop (read
        // before any move overwrites them).
        let mut shift = 0i64;
        let mut full = i64::from(self.full_entries);
        for &index in &self.noted {
            let segment = &rows[index as usize];
            let (old_start, old_len) = (segment.painter, segment.painter_len);
            let old = &self.painter[old_start as usize..(old_start + old_len) as usize];
            full -= old.iter().filter(|entry| entry.is_full()).count() as i64;
            let new_start = (i64::from(old_start) + shift) as u32;
            let window = Window {
                seg: index,
                old_start,
                old_len,
                new_start,
                new_len: segment.runs.len,
            };
            shift += i64::from(window.new_len) - i64::from(old_len);
            self.windows.push(window);
        }
        let old_total = self.painter.len();
        let new_total = (old_total as i64 + shift) as usize;
        if new_total > old_total {
            self.stats.table_grows += u64::from(new_total > self.painter.capacity());
            self.painter.resize(new_total, PRun::default());
        }
        // The stretch after each window moves by the shift past it: those
        // moving down in painter's order first, from the first, then those
        // moving up, from the last. No stretch lands on one not yet moved.
        let gap = |windows: &[Window], at: usize| {
            let start = windows[at].old_start + windows[at].old_len;
            let end = windows
                .get(at + 1)
                .map_or(old_total as u32, |next| next.old_start);
            (start as usize, end as usize, windows[at].shift())
        };
        for at in 0..self.windows.len() {
            let (start, end, by) = gap(&self.windows, at);
            if by < 0 && start < end {
                let to = (start as i64 + by) as usize;
                self.painter.copy_within(start..end, to);
            }
        }
        for at in (0..self.windows.len()).rev() {
            let (start, end, by) = gap(&self.windows, at);
            if by > 0 && start < end {
                let to = (start as i64 + by) as usize;
                self.painter.copy_within(start..end, to);
            }
        }
        self.painter.truncate(new_total);
        // Each window's entries read again, then its segment and those up
        // to the next window take their places.
        let mut changed = self.recounted;
        for at in 0..self.windows.len() {
            let window = self.windows[at];
            let index = window.seg as usize;
            let bases = self.bases::<K>(index);
            let start = self.table.rows()[index].runs.start;
            let mut offsets = [0u32; DRAWN.len()];
            let entries = &mut self.painter
                [window.new_start as usize..(window.new_start + window.new_len) as usize];
            for (i, (entry, run)) in entries
                .iter_mut()
                .zip(self.table.runs_of(index))
                .enumerate()
            {
                let read = entry_of::<K>(run, &bases, &mut offsets);
                let (slot, first, count, class, pipe) = read;
                full += i64::from(class & PRun::FULL);
                changed |= !reads_as::<K>(entry, read);
                *entry = PRun {
                    first,
                    count,
                    run: start + i as u32,
                    seg: window.seg,
                    slot,
                    pipe,
                    class,
                };
            }
            let rows = self.table.rows_mut();
            let segment = &mut rows[index];
            segment.painter = window.new_start;
            segment.painter_len = window.new_len;
            let by = window.shift();
            if by != 0 {
                let from = segment.order_at as usize + 1;
                let to = self.windows.get(at + 1).map_or(self.order.len(), |next| {
                    rows[next.seg as usize].order_at as usize
                });
                for &(_, _, index) in &self.order[from..to] {
                    let segment = &mut rows[index as usize];
                    segment.painter = (i64::from(segment.painter) + by) as u32;
                }
            }
        }
        self.full_entries = full as u32;
        let rows = self.table.rows();
        for range in &mut self.reshaped {
            let segment = &rows[range.0 as usize];
            *range = (segment.painter, segment.painter + segment.painter_len);
        }
        // The entries the windows read again are not noted one by one: the
        // frame is structural, and the lists are built again.
        self.readdressed_overflow = true;
        #[cfg(feature = "metrics")]
        {
            self.stats.splices += self.windows.len() as u64;
        }
        changed
    }

    /// With debug assertions, after a splice: the painter list, each
    /// segment's first entry and entry count, and the entries drawn full
    /// are what a walk of the list makes (the store's oracle, F-771).
    #[cfg(debug_assertions)]
    fn check_painter(&self) {
        let mut at = 0usize;
        let mut full = 0u32;
        for &(_, _, index) in &self.order {
            let segment = &self.table.rows()[index as usize];
            let len = segment.runs.len as usize;
            assert_eq!(
                (segment.painter as usize, segment.painter_len as usize),
                (at, len),
                "store oracle: segment {index}'s first entry and count after a splice"
            );
            let bases = self.bases::<ALL_KINDS>(index as usize);
            let mut offsets = [0u32; DRAWN.len()];
            for (i, run) in self.table.runs_of(index as usize).iter().enumerate() {
                let (slot, first, count, class, pipe) =
                    entry_of::<ALL_KINDS>(run, &bases, &mut offsets);
                full += u32::from(class & PRun::FULL);
                let want = PRun {
                    first,
                    count,
                    run: segment.runs.start + i as u32,
                    seg: index,
                    slot,
                    pipe,
                    class,
                };
                assert_eq!(
                    self.painter.get(at + i),
                    Some(&want),
                    "store oracle: entry {} (segment {index}, run {i}) after a splice",
                    at + i
                );
            }
            at += len;
        }
        assert_eq!(
            self.painter.len(),
            at,
            "store oracle: the list's length after a splice"
        );
        assert_eq!(
            self.full_entries, full,
            "store oracle: the entries drawn full after a splice"
        );
    }

    /// The windows the last [`Self::refresh`] spliced, in painter's order;
    /// `None` when it walked the list instead.
    #[cfg(test)]
    pub(crate) fn windows(&self) -> Option<&[Window]> {
        (!self.windows.is_empty()).then_some(self.windows.as_slice())
    }

    #[cold]
    #[inline(never)]
    fn refresh_band(&mut self) {
        let Some(band) = self.band.as_deref() else {
            return;
        };
        let order_dirty = band.order_dirty;
        let compactions_changed = band.compactions_seen != self.table.compactions;
        let rebuild =
            order_dirty || band.painter_dirty || band.addresses_dirty || compactions_changed;
        if order_dirty {
            self.sort_band();
        }
        if rebuild {
            self.rebuild_band();
        }
    }

    /// Count a growth of an auxiliary band draw list (`BandState::items`) in
    /// `StoreStats::table_grows`.
    pub(crate) fn count_table_grow(&mut self) {
        self.stats.table_grows += 1;
    }

    /// The retained (`Layer::Base`) painter list as the last [`Self::refresh`]
    /// left it.
    pub(crate) fn painter(&self) -> &[PRun] {
        &self.painter
    }

    /// Whether any live overlay-band segment exists (`0` on non-band windows).
    pub(crate) const fn has_band_segments(&self) -> bool {
        self.band_live != 0
    }

    /// Whether the overlay-band store has ever been initialized on this window.
    pub(crate) const fn has_band_state(&self) -> bool {
        self.band.is_some()
    }

    /// The band painter entry where the overlay segment `id` starts (its
    /// first entry, or where it would be with none), while that occupant
    /// of its index is live in the band: where a modal dim splits the band.
    pub(crate) fn band_entry_of(&self, id: kui_records::SegmentId) -> Option<u32> {
        self.band.as_deref()?;
        let segment = self.table.get(id.index() as usize)?;
        (segment.live && segment.generation == id.generation() && segment.layer == Layer::Overlay)
            .then_some(segment.painter)
    }

    /// The overlay-band (`Layer::Overlay`) painter list as the last
    /// [`Self::refresh`] left it.
    pub(crate) fn band_painter(&self) -> &[PRun] {
        self.band
            .as_deref()
            .map_or(&[], |band| band.painter.as_slice())
    }

    /// Whether `band_painter` was rebuilt since the last call (requiring the
    /// window to rebuild its band draw list).
    pub(crate) fn take_band_list_dirty(&mut self) -> bool {
        self.band
            .as_deref_mut()
            .is_some_and(|band| std::mem::take(&mut band.list_dirty))
    }

    /// Whether any overlay-band segment changed since the last [`Self::drawn`].
    pub(crate) fn band_changed(&self) -> bool {
        self.band.as_deref().is_some_and(|band| band.changed)
    }

    /// Of [`Self::painter`]'s entries, those drawn full ([`PRun::slim`]
    /// false).
    pub(crate) fn full_entries(&self) -> u32 {
        self.full_entries
    }

    /// Whether the store may hold a series draw: its slab has records live,
    /// retained or transient, or a series run was kept with no place since
    /// the last FULL delta. Without one, no painter entry is a series
    /// draw's: the store walks the chart-free kinds ([`CHART_FREE`]), and
    /// the lists do no work for the series kind.
    ///
    /// It stays true past the last series draw in two cases, each walking
    /// every kind (correct, only dearer) until it ends: a series run kept
    /// with no place holds it until the next FULL delta; and a series block
    /// kept out of use when the free queue overflows (a bug guard,
    /// `alloc.rs`'s `free`) counts as live until a reset.
    #[inline]
    pub(crate) fn holds_series(&self) -> bool {
        let slot = SERIES as usize;
        // A window that never held a chart reads one flag.
        self.chart
            && (self.allocs[slot].live_records() > 0
                || self.transient[slot].live() > 0
                || self.series_unplaced)
    }

    /// The drawn kinds the last delta's writes were placed over
    /// ([`Self::place`]). For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn kinds_placed(&self) -> u8 {
        self.kinds_placed
    }

    /// The painter entries whose first record or count the last
    /// [`Self::refresh`] changed, when it walked no list again and noted
    /// them all.
    pub(crate) fn readdressed(&self) -> Option<&[u32]> {
        (!self.readdressed_overflow).then_some(self.readdressed.as_slice())
    }

    /// What the layering reads, as of [`Self::layered`].
    pub(crate) fn layering_input(&mut self) -> LayeringInput<'_> {
        LayeringInput {
            painter: &self.painter,
            runs: self.table.runs_mut(),
            vacated: (!self.vacated_overflow).then_some(self.vacated.as_slice()),
            reshaped: (!self.reshaped_overflow).then_some(self.reshaped.as_slice()),
            geometry: self.geometry_dirty,
            windows: (!self.walked).then_some(self.windows.as_slice()),
        }
    }

    /// Every run's cached footprint and layer is stale: the layering starts
    /// over (an encode-mode switch, after frames it did not see).
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn restale(&mut self) {
        for run in self.table.runs_mut() {
            run.stale = true;
        }
        self.geometry_dirty = true;
    }

    /// The layering has read [`Self::layering_input`]: the vacated list
    /// and the geometry flag start over.
    pub(crate) fn layered(&mut self) {
        self.vacated.clear();
        self.vacated_overflow = false;
        self.reshaped.clear();
        self.reshaped_overflow = false;
        self.geometry_dirty = false;
    }

    /// The bytes the damage notes hold room for. For tests that nothing
    /// grows.
    #[cfg(feature = "testing")]
    pub(crate) fn notes_capacity(&self) -> usize {
        self.notes.gone.capacity() * size_of::<Gone>()
            + self.notes.written.capacity() * size_of::<u32>()
    }

    /// The damage notes since the last drawn frame: the runs gone and the
    /// segments written; `None` when more were noted than the lists hold,
    /// or none were taken.
    pub(crate) fn damage_notes(&self) -> Option<(&[Gone], &[u32])> {
        let notes = &self.notes;
        (notes.on && !notes.overflow).then_some((notes.gone.as_slice(), notes.written.as_slice()))
    }

    /// Take damage notes from now on, or stop: they are taken while the
    /// window holds a picture `render` can damage, so a window drawn only
    /// with `render_full` pays a test a note.
    pub(crate) fn set_noting(&mut self, on: bool) {
        self.notes.on = on;
    }

    /// The runs of the live segment at `index`; none for a segment that is
    /// not live.
    pub(crate) fn live_runs(&self, index: u32) -> &[RunInfo] {
        match self.table.get(index as usize) {
            Some(segment) if segment.live => self.table.runs_of(index as usize),
            _ => &[],
        }
    }

    /// The run table.
    pub(crate) fn runs(&self) -> &[RunInfo] {
        self.table.runs()
    }

    /// A frame drew the store as it is: the damage notes start over.
    pub(crate) fn drawn(&mut self) {
        self.notes.gone.clear();
        self.notes.written.clear();
        self.notes.overflow = false;
        if let Some(band) = self.band.as_deref_mut() {
            band.changed = false;
        }
        if self.chart
            && let Some(ranges) = self.ranges.as_deref_mut()
        {
            ranges.drawn();
        }
    }

    /// Where the segment at `index`'s runs start in each kind's slab.
    fn bases<const K: usize>(&self, index: usize) -> [Option<u32>; DRAWN.len()] {
        let parts = &self.table.rows()[index].parts;
        // Past the first `K` kinds no part holds a place (the store walks
        // every kind while any segment holds a series draw).
        std::array::from_fn(|slot| match parts[slot].place {
            _ if slot >= K => None,
            Place::Retained(block) => Some(block.first),
            Place::Transient { first } => Some(self.transient[slot].base + first),
            Place::None => None,
        })
    }

    /// Read the segment at `index`'s entries' kinds, first records, counts
    /// and classes again (a rewrite that keeps its run count may change a
    /// run's kind), noting those that changed; whether any did.
    fn read_addresses<const K: usize>(&mut self, index: usize) -> bool {
        let bases = self.bases::<K>(index);
        let segment = &self.table.rows()[index];
        let (start, len) = (segment.runs.start as usize, segment.runs.len as usize);
        let at = segment.painter as usize;
        let runs = &self.table.runs()[start..start + len];
        let Some(entries) = self.painter.get_mut(at..at + len) else {
            return false;
        };
        let mut offsets = [0u32; DRAWN.len()];
        let mut changed = false;
        for (i, (entry, run)) in entries.iter_mut().zip(runs).enumerate() {
            let read = entry_of::<K>(run, &bases, &mut offsets);
            if !reads_as::<K>(entry, read) {
                if entry.class != read.3 {
                    cold_path();
                    self.full_entries = self.full_entries + u32::from(read.3 & PRun::FULL)
                        - u32::from(entry.class & PRun::FULL);
                }
                (
                    entry.slot,
                    entry.first,
                    entry.count,
                    entry.class,
                    entry.pipe,
                ) = read;
                changed = true;
                if self.readdressed.len() < self.readdressed.capacity() {
                    self.readdressed.push((at + i) as u32);
                } else {
                    self.readdressed_overflow = true;
                }
            }
        }
        changed
    }

    fn sort(&mut self) {
        self.order_dirty = false;
        self.painter_dirty = true;
        self.stats.sorts += 1;
        self.order.clear();
        // Hoist `band_live == 0` outside the table scan so non-band windows
        // avoid a per-segment layer branch in the hot loop (keep both arms in
        // sync).
        if self.band_live == 0 {
            for (index, segment) in self.table.rows().iter().enumerate() {
                if segment.live {
                    self.order.push((segment.layer, segment.key, index as u32));
                }
            }
        } else {
            for (index, segment) in self.table.rows().iter().enumerate() {
                if segment.live && segment.layer != Layer::Overlay {
                    self.order.push((segment.layer, segment.key, index as u32));
                }
            }
        }
        // Unstable sort allocates nothing; the index breaks key ties.
        self.order.sort_unstable_by_key(sort_key);
        for (at, &(_, _, index)) in self.order.iter().enumerate() {
            self.table.rows_mut()[index as usize].order_at = at as u32;
        }
    }

    /// Walk every live retained segment's runs in painter's order into the
    /// list, over the first `K` kinds.
    fn rebuild<const K: usize>(&mut self) {
        self.painter_dirty = false;
        self.compactions_seen = self.table.compactions;
        self.note_limit = splice_limit(self.order.len(), self.noted.capacity());
        self.stats.rebuilds += 1;
        self.painter.clear();
        let mut full = 0u32;
        for at in 0..self.order.len() {
            let index = self.order[at].2 as usize;
            let bases = self.bases::<K>(index);
            let first_entry = self.painter.len() as u32;
            let segment = &mut self.table.rows_mut()[index];
            segment.painter = first_entry;
            segment.painter_len = segment.runs.len;
            let start = segment.runs.start;
            let mut offsets = [0u32; DRAWN.len()];
            for (i, run) in self.table.runs_of(index).iter().enumerate() {
                let (slot, first, count, class, pipe) = entry_of::<K>(run, &bases, &mut offsets);
                full += u32::from(class & PRun::FULL);
                let grows = self.painter.len() == self.painter.capacity();
                self.stats.table_grows += u64::from(grows);
                self.painter.push(PRun {
                    first,
                    count,
                    run: start + i as u32,
                    seg: index as u32,
                    slot,
                    pipe,
                    class,
                });
            }
        }
        self.full_entries = full;
    }

    /// Sort live overlay-band segments incrementally in `O(band)` by
    /// `(order_key, index)`, never scanning the full segment table.
    #[cold]
    #[inline(never)]
    fn sort_band(&mut self) {
        let Some(band) = self.band.as_deref_mut() else {
            return;
        };
        band.order_dirty = false;
        band.painter_dirty = true;
        let rows = self.table.rows_mut();
        // Retain previously-ordered segments that are still live in Overlay,
        // refreshing keys and marking them seen (`order_at = 0`, distinct from
        // `UNSORTED`) so a remove+reinsert in one delta is never duplicated.
        band.order.retain_mut(|entry| {
            let segment = &mut rows[entry.1 as usize];
            if segment.live && segment.layer == Layer::Overlay {
                entry.0 = segment.key;
                segment.order_at = 0;
                true
            } else {
                false
            }
        });
        for index in band.pending_add.drain(..) {
            let segment = &mut rows[index as usize];
            if segment.live && segment.layer == Layer::Overlay && segment.order_at == UNSORTED {
                segment.order_at = 0;
                let grows = band.order.len() == band.order.capacity();
                self.stats.table_grows += u64::from(grows);
                band.order.push((segment.key, index));
            }
        }
        band.order.sort_unstable();
        for (at, &(_, index)) in band.order.iter().enumerate() {
            rows[index as usize].order_at = at as u32;
        }
        debug_assert_eq!(
            band.order.len(),
            self.band_live as usize,
            "incremental band order matches live overlay segment count"
        );
    }

    /// Walk every live overlay-band segment's runs in painter's order into
    /// `BandStore::painter`: over every kind while the store holds a series
    /// draw ([`Self::holds_series`]), as [`Self::refresh`] does.
    #[cold]
    #[inline(never)]
    fn rebuild_band(&mut self) {
        if self.holds_series() {
            self.rebuild_band_over::<ALL_KINDS>();
        } else {
            self.rebuild_band_over::<CHART_FREE>();
        }
    }

    /// [`Self::rebuild_band`] over the first `K` kinds.
    fn rebuild_band_over<const K: usize>(&mut self) {
        let Some(mut band) = self.band.take() else {
            return;
        };
        band.painter_dirty = false;
        band.addresses_dirty = false;
        band.compactions_seen = self.table.compactions;
        band.list_dirty = true;
        band.painter.clear();
        for at in 0..band.order.len() {
            let index = band.order[at].1 as usize;
            let bases = self.bases::<K>(index);
            let emitter_base =
                band.emitter_part(index as u32)
                    .and_then(|(_, part)| match part.place {
                        Place::Retained(block) => Some(block.first),
                        _ => None,
                    });
            let first_entry = band.painter.len() as u32;
            let segment = &mut self.table.rows_mut()[index];
            segment.painter = first_entry;
            let start = segment.runs.start;
            let mut offsets = [0u32; DRAWN.len()];
            let mut emitter_offset = 0u32;
            for (i, run) in self.table.runs_of(index).iter().enumerate() {
                let (slot, first, count, class, pipe) = if run.kind == KindId::Emitter {
                    let offset = emitter_offset;
                    emitter_offset += run.count;
                    match emitter_base {
                        Some(base) => (EMITTER, base + offset, run.count, PRun::SLIM, 0),
                        None => (EMITTER, 0, 0, PRun::SLIM, 0),
                    }
                } else {
                    entry_of::<K>(run, &bases, &mut offsets)
                };
                let grows = band.painter.len() == band.painter.capacity();
                self.stats.table_grows += u64::from(grows);
                band.painter.push(PRun {
                    first,
                    count,
                    run: start + i as u32,
                    seg: index as u32,
                    slot,
                    pipe,
                    class,
                });
            }
        }
        self.band = Some(band);
    }
}

#[cfg(test)]
mod tests;
