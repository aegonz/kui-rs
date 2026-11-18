//! The frame delta: everything that crosses from the app thread to the
//! drawing thread in one frame.
//!
//! The app thread owns the only CPU copy of every record. At publish it
//! copies the changed segments' runs into a delta's arena; the delta moves
//! through the single-slot mailbox and its pool of shells; the drawing
//! thread copies the arena's bytes into GPU memory and hands the shell
//! back. No `Arc` of records and no draw-order list crosses: order is a
//! sparse `u64` key per segment, and only key edits travel.

use crate::arena::AlignedArena;
use crate::color::PaletteEntry;
use crate::handles::{PropId, SegmentId};
use crate::record::{KindId, Record};
use crate::row::RowLocal;

/// The starting arena budget of one delta shell. Exceeding it is allowed
/// (the arena grows) and reported by [`FrameDelta::arena_over_budget`].
pub const ARENA_BUDGET_BYTES: usize = 4 << 20;

/// "None" in the delta's private index.
const NONE: u32 = u32::MAX;

/// The target present time of a delta, in host-clock nanoseconds: the
/// refresh the frame is built for. The drawing thread reads no clock;
/// animation curves are sampled here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PresentTime {
    /// Host-clock nanoseconds.
    pub host_ns: u64,
}

/// Whole-delta flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct DeltaFlags(u32);

impl DeltaFlags {
    /// No flag.
    pub const EMPTY: Self = Self(0);
    /// A full delta (the answer to a RESYNC): the drawing thread drops
    /// every segment and row it holds and rebuilds from this delta alone.
    pub const FULL: Self = Self(1 << 0);
    /// The delta writes the palette.
    pub const PALETTE: Self = Self(1 << 1);
    /// The row ids were renumbered (a structural frame).
    pub const ROWS_RENUMBERED: Self = Self(1 << 2);

    /// Whether every flag of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Set the flags of `other`.
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// The raw bits.
    pub const fn bits(self) -> u32 {
        self.0
    }
}

impl std::ops::BitOr for DeltaFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// Which layer a segment draws in.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Layer {
    /// The retained content.
    #[default]
    Base = 0,
    /// The overlay band, drawn on the drawable after the composite.
    Overlay = 1,
}

/// What a segment write says besides its records; given when the segment
/// is begun.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SegmentHeader {
    /// The segment.
    pub id: SegmentId,
    /// Its layer.
    pub layer: Layer,
    /// The row its records are drawn with when they name no other.
    pub root_row: u32,
    /// Its painter's order across segments: lower draws first.
    pub order_key: u64,
    /// Its clip group.
    pub clip_group: u32,
}

/// One segment's new contents: its runs, bounds and order key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentWrite {
    /// Painter's order across segments: lower draws first.
    pub order_key: u64,
    /// The union of the records' bounds in local units (x0, y0, x1, y1),
    /// computed by paint as it writes, so the drawing thread never scans
    /// records.
    pub bounds: [f32; 4],
    /// The segment.
    pub id: SegmentId,
    /// The row its records are drawn with when they name no other.
    pub root_row: u32,
    /// Its clip group.
    pub clip_group: u32,
    /// The first of its runs in [`FrameDelta::runs`].
    pub run_start: u32,
    /// How many runs it has; painter's order inside the segment is run
    /// order.
    pub run_count: u32,
    /// Its layer.
    pub layer: Layer,
}

/// A run: consecutive records of one kind inside a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Run {
    /// Where the records start in the delta's arena (a multiple of 16).
    pub offset: u32,
    /// How many records.
    pub count: u32,
    /// Their kind.
    pub kind: KindId,
}

impl Run {
    /// The run's length in bytes.
    pub const fn byte_len(&self) -> usize {
        self.count as usize * self.kind.record_size()
    }
}

/// A new order key for a segment that is not re-recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrderEdit {
    /// The segment.
    pub id: SegmentId,
    /// Its new key.
    pub key: u64,
}

/// A local property row and its id, inline (72 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowWrite {
    /// The row's id.
    pub id: PropId,
    /// The row.
    pub row: RowLocal,
}

/// A palette range write: `count` entries from slot `first`, their bytes
/// at `offset` in the arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaletteWrite {
    /// The first slot written.
    pub first: u32,
    /// How many slots.
    pub count: u32,
    /// Where the entries start in the arena (a multiple of 16).
    pub offset: u32,
}

/// A series range write. Reserved: it cannot be built yet, and every delta
/// carries none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RangeWrite {
    _reserved: (),
}

/// A window's new logical size and scale, riding a delta.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceGeometry {
    /// Logical width.
    pub width: f32,
    /// Logical height.
    pub height: f32,
    /// Device pixels per logical unit.
    pub scale: f32,
}

/// A present mode the drawing thread is asked to switch to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresentModeRequest {
    /// Wait for the vertical blank.
    Fifo,
    /// Present at once.
    Immediate,
    /// Replace a queued frame.
    Mailbox,
}

/// One-shot requests riding a delta.
///
/// The drawing thread applies them before it draws. A displaced delta's riders are never lost: the newer delta's
/// own request wins, and a field it leaves empty takes the older one's.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Riders {
    /// A resize.
    pub geometry: Option<SurfaceGeometry>,
    /// A present-mode switch.
    pub present_mode: Option<PresentModeRequest>,
}

impl Riders {
    /// Fold the riders of a displaced, older delta into these.
    pub fn fold_displaced(&mut self, older: &Self) {
        self.geometry = self.geometry.or(older.geometry);
        self.present_mode = self.present_mode.or(older.present_mode);
    }
}

/// The capacities a delta shell starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeltaCapacity {
    /// Arena bytes.
    pub arena_bytes: usize,
    /// Segment writes.
    pub segments: usize,
    /// Runs.
    pub runs: usize,
    /// Removals, order edits, row writes and palette writes, each.
    pub edits: usize,
    /// The largest segment or row index expected, plus one.
    pub ids: usize,
}

impl DeltaCapacity {
    /// The starting budget of one shell: a 4 MB arena.
    pub const STARTING: Self = Self {
        arena_bytes: ARENA_BUDGET_BYTES,
        segments: 4096,
        runs: 4 * 4096,
        edits: 1024,
        ids: 4096,
    };
}

/// One delta's lookup of its own entries by id index, so a later write of
/// the same id and the fold find an earlier entry in O(1). Entries carry
/// the epoch of the delta's contents they belong to, so a reset is O(1).
#[derive(Debug, Default)]
struct Index {
    epoch: u32,
    segments: Vec<SegmentSlot>,
    props: Vec<PropSlot>,
}

#[derive(Debug, Clone, Copy, Default)]
struct SegmentSlot {
    epoch: u32,
    write: u32,
    remove: u32,
    order: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct PropSlot {
    epoch: u32,
    row: u32,
}

const EMPTY_SEGMENT: SegmentSlot = SegmentSlot {
    epoch: 0,
    write: NONE,
    remove: NONE,
    order: NONE,
};

impl Index {
    fn new(ids: usize) -> Self {
        Self {
            epoch: 1,
            segments: Vec::with_capacity(ids),
            props: Vec::with_capacity(ids),
        }
    }

    fn segment(&self, index: u32) -> SegmentSlot {
        match self.segments.get(index as usize) {
            Some(slot) if slot.epoch == self.epoch => *slot,
            _ => EMPTY_SEGMENT,
        }
    }

    fn segment_mut(&mut self, index: u32) -> &mut SegmentSlot {
        let i = index as usize;
        if i >= self.segments.len() {
            self.segments.resize(i + 1, SegmentSlot::default());
        }
        let slot = &mut self.segments[i];
        if slot.epoch != self.epoch {
            *slot = SegmentSlot {
                epoch: self.epoch,
                ..EMPTY_SEGMENT
            };
        }
        slot
    }

    fn prop_row(&self, index: u32) -> u32 {
        match self.props.get(index as usize) {
            Some(slot) if slot.epoch == self.epoch => slot.row,
            _ => NONE,
        }
    }

    fn set_prop_row(&mut self, index: u32, row: u32) {
        let i = index as usize;
        if i >= self.props.len() {
            self.props.resize(i + 1, PropSlot::default());
        }
        self.props[i] = PropSlot {
            epoch: self.epoch,
            row,
        };
    }

    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            // Once every 2^32 resets: stale stamps could match again.
            self.segments.fill(SegmentSlot::default());
            self.props.fill(PropSlot::default());
            self.epoch = 1;
        }
    }
}

/// Everything that crosses from the app thread to the drawing thread in
/// one frame, with its pooled byte arena.
///
/// **Apply order.** The drawing thread applies a delta's parts in this
/// order: if [`DeltaFlags::FULL`] is set, it first drops every segment and
/// row; then removals (each only if the generation matches the live one),
/// segment writes (a write whose generation differs from the live one
/// replaces it), order edits (each only if the generation matches), local
/// rows, and palette writes in list order. The builder and
/// [`FrameDelta::absorb_displaced`] keep a delta's meaning under that
/// order.
///
/// **Reuse.** [`FrameDelta::reset`] keeps every capacity; a reset delta
/// refilled with the same shape allocates nothing.
#[derive(Debug)]
pub struct FrameDelta {
    /// The window's publication sequence; the newest delta has the highest.
    pub seq: u64,
    /// The refresh this frame is built for.
    pub target: PresentTime,
    /// Whole-delta flags. Writing the palette sets
    /// [`DeltaFlags::PALETTE`].
    pub flags: DeltaFlags,
    /// One-shot requests.
    pub riders: Riders,
    pub(crate) bytes: AlignedArena,
    pub(crate) segments: Vec<SegmentWrite>,
    pub(crate) runs: Vec<Run>,
    pub(crate) removed: Vec<SegmentId>,
    /// For each removal, the previous removal of the same index, or NONE.
    removed_prev: Vec<u32>,
    pub(crate) order: Vec<OrderEdit>,
    pub(crate) rows: Vec<RowWrite>,
    pub(crate) palette: Vec<PaletteWrite>,
    ranges: Vec<RangeWrite>,
    index: Index,
}

impl Default for FrameDelta {
    fn default() -> Self {
        Self::new()
    }
}

/// A palette write past the last slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteRangeError {
    /// The first slot asked for.
    pub first: u16,
    /// How many entries.
    pub count: usize,
}

impl std::fmt::Display for PaletteRangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "palette write of {} entries from slot {} passes slot 65535",
            self.count, self.first
        )
    }
}

impl std::error::Error for PaletteRangeError {}

impl FrameDelta {
    /// An empty delta with no capacity.
    pub fn new() -> Self {
        Self {
            seq: 0,
            target: PresentTime::default(),
            flags: DeltaFlags::EMPTY,
            riders: Riders::default(),
            bytes: AlignedArena::default(),
            segments: Vec::new(),
            runs: Vec::new(),
            removed: Vec::new(),
            removed_prev: Vec::new(),
            order: Vec::new(),
            rows: Vec::new(),
            palette: Vec::new(),
            ranges: Vec::new(),
            index: Index::new(0),
        }
    }

    /// An empty delta with room for `capacity`.
    pub fn with_capacity(capacity: DeltaCapacity) -> Self {
        Self {
            bytes: AlignedArena::with_capacity(capacity.arena_bytes),
            segments: Vec::with_capacity(capacity.segments),
            runs: Vec::with_capacity(capacity.runs),
            removed: Vec::with_capacity(capacity.edits),
            removed_prev: Vec::with_capacity(capacity.edits),
            order: Vec::with_capacity(capacity.edits),
            rows: Vec::with_capacity(capacity.edits),
            palette: Vec::with_capacity(capacity.edits),
            index: Index::new(capacity.ids),
            ..Self::new()
        }
    }

    /// Empty the delta for reuse, keeping every capacity.
    pub fn reset(&mut self) {
        self.seq = 0;
        self.target = PresentTime::default();
        self.flags = DeltaFlags::EMPTY;
        self.riders = Riders::default();
        self.bytes.clear();
        self.segments.clear();
        self.runs.clear();
        self.removed.clear();
        self.removed_prev.clear();
        self.order.clear();
        self.rows.clear();
        self.palette.clear();
        self.ranges.clear();
        self.index.reset();
    }

    /// Begin writing a segment's new contents. Push its runs on the
    /// recorder, then [`SegmentRecorder::finish`] it. A write replaces an
    /// earlier write of the same index in this delta, and an earlier order
    /// edit of it.
    pub fn begin_segment(&mut self, header: SegmentHeader) -> SegmentRecorder<'_> {
        SegmentRecorder {
            run_start: self.runs.len() as u32,
            byte_start: self.bytes.len(),
            delta: self,
            header,
            finished: false,
        }
    }

    /// Remove a segment. Drops an earlier write and order edit of the same
    /// id in this delta.
    pub fn remove_segment(&mut self, id: SegmentId) {
        let slot = self.index.segment(id.index());
        if slot.write != NONE && self.segments[slot.write as usize].id == id {
            self.drop_write(slot.write);
        }
        if slot.order != NONE && self.order[slot.order as usize].id == id {
            self.drop_order_edit(slot.order);
        }
        if !self.removes(id) {
            self.push_remove(id);
        }
    }

    /// Give a segment that is not re-recorded a new order key. A write of
    /// the same id in this delta takes the key in place.
    pub fn set_order_key(&mut self, id: SegmentId, key: u64) {
        let slot = self.index.segment(id.index());
        if slot.write != NONE && self.segments[slot.write as usize].id == id {
            self.segments[slot.write as usize].order_key = key;
        } else if slot.order != NONE {
            // Of two edits of one index, the later generation's is the
            // live occupant's; the earlier one's edit is a no-op.
            let pending = &mut self.order[slot.order as usize];
            if not_older(id, pending.id) {
                *pending = OrderEdit { id, key };
            }
        } else {
            self.push_order_edit(OrderEdit { id, key });
        }
    }

    /// Write a local property row, replacing an earlier write of the same
    /// index in this delta.
    pub fn write_row(&mut self, id: PropId, row: RowLocal) {
        let at = self.index.prop_row(id.index());
        if at != NONE {
            self.rows[at as usize] = RowWrite { id, row };
        } else {
            self.push_row(RowWrite { id, row });
        }
    }

    /// Write `entries` into the palette from slot `first`, and set
    /// [`DeltaFlags::PALETTE`].
    pub fn write_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        if first as usize + entries.len() > 1 << 16 {
            return Err(PaletteRangeError {
                first,
                count: entries.len(),
            });
        }
        if !entries.is_empty() {
            let offset = self.bytes.push(entries);
            self.palette.push(PaletteWrite {
                first: first as u32,
                count: entries.len() as u32,
                offset,
            });
            self.flags.insert(DeltaFlags::PALETTE);
        }
        Ok(())
    }

    /// The segment writes, in no particular order (each index at most once).
    pub fn segments(&self) -> &[SegmentWrite] {
        &self.segments
    }

    /// Every run; a segment's are [`FrameDelta::runs_of`].
    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    /// A segment write's runs, in painter's order.
    pub fn runs_of(&self, write: &SegmentWrite) -> &[Run] {
        let start = write.run_start as usize;
        &self.runs[start..start + write.run_count as usize]
    }

    /// A run's record bytes, as the GPU reads them.
    pub fn run_bytes(&self, run: &Run) -> &[u8] {
        let start = run.offset as usize;
        &self.bytes.as_bytes()[start..start + run.byte_len()]
    }

    /// A run's records as `R`; `None` if the run holds another kind.
    pub fn run_records<R: Record>(&self, run: &Run) -> Option<&[R]> {
        (run.kind == R::KIND).then(|| bytemuck::cast_slice(self.run_bytes(run)))
    }

    /// The removed segments.
    pub fn removed(&self) -> &[SegmentId] {
        &self.removed
    }

    /// The order-key edits (each index at most once).
    pub fn order_edits(&self) -> &[OrderEdit] {
        &self.order
    }

    /// The local row writes (each index at most once).
    pub fn rows(&self) -> &[RowWrite] {
        &self.rows
    }

    /// The palette writes, applied in this order.
    pub fn palette_writes(&self) -> &[PaletteWrite] {
        &self.palette
    }

    /// A palette write's entries.
    pub fn palette_entries(&self, write: &PaletteWrite) -> &[PaletteEntry] {
        let start = write.offset as usize;
        bytemuck::cast_slice(&self.bytes.as_bytes()[start..start + write.count as usize * 16])
    }

    /// The series range writes (always empty for now).
    pub fn ranges(&self) -> &[RangeWrite] {
        &self.ranges
    }

    /// The arena.
    pub fn arena(&self) -> &AlignedArena {
        &self.bytes
    }

    /// Whether the arena holds more than [`ARENA_BUDGET_BYTES`].
    pub fn arena_over_budget(&self) -> bool {
        self.bytes.len() as usize > ARENA_BUDGET_BYTES
    }

    /// Whether the delta changes nothing.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
            && self.removed.is_empty()
            && self.order.is_empty()
            && self.rows.is_empty()
            && self.palette.is_empty()
            && self.flags == DeltaFlags::EMPTY
            && self.riders == Riders::default()
    }

    /// Whether this delta removes exactly `id`.
    pub(crate) fn removes(&self, id: SegmentId) -> bool {
        let mut at = self.index.segment(id.index()).remove;
        while at != NONE {
            if self.removed[at as usize] == id {
                return true;
            }
            at = self.removed_prev[at as usize];
        }
        false
    }

    /// Whether this delta writes the segment index `index` (any generation).
    pub(crate) fn writes_index(&self, index: u32) -> bool {
        self.index.segment(index).write != NONE
    }

    /// The position of this delta's order edit of `index`, if any.
    pub(crate) fn order_edit_of(&self, index: u32) -> Option<usize> {
        let at = self.index.segment(index).order;
        (at != NONE).then_some(at as usize)
    }

    /// Whether this delta writes the row index `index`.
    pub(crate) fn writes_row(&self, index: u32) -> bool {
        self.index.prop_row(index) != NONE
    }

    pub(crate) fn push_write(&mut self, write: SegmentWrite) {
        let at = self.segments.len() as u32;
        self.segments.push(write);
        self.index.segment_mut(write.id.index()).write = at;
    }

    pub(crate) fn push_remove(&mut self, id: SegmentId) {
        let at = self.removed.len() as u32;
        let slot = self.index.segment_mut(id.index());
        let prev = slot.remove;
        slot.remove = at;
        self.removed.push(id);
        self.removed_prev.push(prev);
    }

    pub(crate) fn push_order_edit(&mut self, edit: OrderEdit) {
        let at = self.order.len() as u32;
        self.order.push(edit);
        self.index.segment_mut(edit.id.index()).order = at;
    }

    pub(crate) fn push_row(&mut self, write: RowWrite) {
        let at = self.rows.len() as u32;
        self.rows.push(write);
        self.index.set_prop_row(write.id.index(), at);
    }

    /// Drop the write at `at`; its runs and bytes stay as garbage until
    /// the reset.
    fn drop_write(&mut self, at: u32) {
        let dropped = self.segments.swap_remove(at as usize);
        self.index.segment_mut(dropped.id.index()).write = NONE;
        if let Some(moved) = self.segments.get(at as usize) {
            let index = moved.id.index();
            self.index.segment_mut(index).write = at;
        }
    }

    fn drop_order_edit(&mut self, at: u32) {
        let dropped = self.order.swap_remove(at as usize);
        self.index.segment_mut(dropped.id.index()).order = NONE;
        if let Some(moved) = self.order.get(at as usize) {
            let index = moved.id.index();
            self.index.segment_mut(index).order = at;
        }
    }
}

/// Whether `id`'s generation is the same as `other`'s or later, in serial
/// number order (so a generation that wrapped past `u32::MAX` is still
/// later).
pub(crate) const fn not_older(id: SegmentId, other: SegmentId) -> bool {
    (id.generation().wrapping_sub(other.generation()) as i32) >= 0
}

/// Writes one segment's runs into a delta. Dropped without
/// [`SegmentRecorder::finish`], it takes its runs and bytes back out.
#[must_use = "a segment is written only when it is finished"]
pub struct SegmentRecorder<'a> {
    delta: &'a mut FrameDelta,
    header: SegmentHeader,
    run_start: u32,
    byte_start: u32,
    finished: bool,
}

impl SegmentRecorder<'_> {
    /// Append `records` as a run, copying their bytes into the arena at a
    /// 16-aligned offset. Records of the same kind as the previous run
    /// extend it.
    pub fn push<R: Record>(&mut self, records: &[R]) {
        if records.is_empty() {
            return;
        }
        let delta = &mut *self.delta;
        let offset = delta.bytes.push(records);
        let count = records.len() as u32;
        if delta.runs.len() as u32 > self.run_start
            && let Some(last) = delta.runs.last_mut()
            && last.kind == R::KIND
        {
            debug_assert_eq!(last.offset as usize + last.byte_len(), offset as usize);
            last.count += count;
        } else {
            delta.runs.push(Run {
                offset,
                count,
                kind: R::KIND,
            });
        }
    }

    /// Finish the segment with the union of its records' local `bounds`.
    pub fn finish(mut self, bounds: [f32; 4]) {
        self.finished = true;
        let delta = &mut *self.delta;
        let header = self.header;
        let slot = delta.index.segment(header.id.index());
        if slot.write != NONE {
            delta.drop_write(slot.write);
        }
        let slot = delta.index.segment(header.id.index());
        if slot.order != NONE {
            delta.drop_order_edit(slot.order);
        }
        delta.push_write(SegmentWrite {
            order_key: header.order_key,
            bounds,
            id: header.id,
            root_row: header.root_row,
            clip_group: header.clip_group,
            run_start: self.run_start,
            run_count: delta.runs.len() as u32 - self.run_start,
            layer: header.layer,
        });
    }
}

impl Drop for SegmentRecorder<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.delta.runs.truncate(self.run_start as usize);
            self.delta.bytes.truncate(self.byte_start);
        }
    }
}

const _: () = {
    assert!(size_of::<SegmentWrite>() == 56);
    assert!(size_of::<RowWrite>() == 72);
    assert!(size_of::<Run>() == 12);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LineRec, Paint, QuadRec, RowKind};

    fn header(index: u32, generation: u32, order_key: u64) -> SegmentHeader {
        SegmentHeader {
            id: SegmentId::new(index, generation),
            layer: Layer::Base,
            root_row: 0,
            order_key,
            clip_group: 0,
        }
    }

    fn quad(tag: u32) -> QuadRec {
        QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), tag)
    }

    #[test]
    fn runs_of_one_kind_merge_and_kinds_alternate() {
        let mut delta = FrameDelta::new();
        let mut seg = delta.begin_segment(header(0, 0, 1));
        seg.push(&[quad(1)]);
        seg.push(&[quad(2), quad(3)]);
        seg.push(&[LineRec::default(); 4]);
        seg.push::<QuadRec>(&[]);
        seg.push(&[quad(4)]);
        seg.finish([0.0, 0.0, 1.0, 1.0]);
        let write = delta.segments()[0];
        let runs = delta.runs_of(&write);
        let shape: Vec<_> = runs
            .iter()
            .map(|run| (run.kind, run.count, run.offset))
            .collect();
        assert_eq!(
            shape,
            [
                (KindId::Quad, 3, 0),
                (KindId::Line, 4, 144),
                (KindId::Quad, 1, 272)
            ]
        );
        let rows: Vec<u32> = delta
            .run_records::<QuadRec>(&runs[0])
            .unwrap()
            .iter()
            .map(|q| q.row)
            .collect();
        assert_eq!(rows, [1, 2, 3]);
        assert!(delta.run_records::<LineRec>(&runs[0]).is_none());
    }

    #[test]
    fn a_rewrite_in_the_same_delta_replaces_the_first() {
        let mut delta = FrameDelta::new();
        for tag in [1, 2] {
            let mut seg = delta.begin_segment(header(5, 0, tag.into()));
            seg.push(&[quad(tag)]);
            seg.finish([0.0; 4]);
        }
        assert_eq!(delta.segments().len(), 1);
        let write = delta.segments()[0];
        assert_eq!(write.order_key, 2);
        assert_eq!(
            delta
                .run_records::<QuadRec>(&delta.runs_of(&write)[0])
                .unwrap()[0]
                .row,
            2
        );
    }

    #[test]
    fn remove_after_write_drops_the_write_and_order_keys_land_in_writes() {
        let mut delta = FrameDelta::new();
        for index in 0..3 {
            let mut seg = delta.begin_segment(header(index, 0, 0));
            seg.push(&[quad(index)]);
            seg.finish([0.0; 4]);
        }
        delta.remove_segment(SegmentId::new(0, 0));
        delta.remove_segment(SegmentId::new(0, 0));
        delta.set_order_key(SegmentId::new(2, 0), 9);
        delta.set_order_key(SegmentId::new(7, 0), 3);
        delta.set_order_key(SegmentId::new(7, 0), 4);
        let mut written: Vec<_> = delta
            .segments()
            .iter()
            .map(|w| (w.id.index(), w.order_key))
            .collect();
        written.sort_unstable();
        assert_eq!(written, [(1, 0), (2, 9)]);
        assert_eq!(
            delta.removed(),
            [SegmentId::new(0, 0)],
            "removals are not repeated"
        );
        assert_eq!(
            delta.order_edits(),
            [OrderEdit {
                id: SegmentId::new(7, 0),
                key: 4
            }]
        );
        // A later write of index 7 takes over its pending edit.
        let seg = delta.begin_segment(header(7, 0, 11));
        seg.finish([0.0; 4]);
        assert!(delta.order_edits().is_empty());
    }

    #[test]
    fn an_unfinished_segment_takes_its_bytes_back() {
        let mut delta = FrameDelta::new();
        let mut seg = delta.begin_segment(header(0, 0, 0));
        seg.push(&[quad(1)]);
        drop(seg);
        assert!(delta.runs().is_empty() && delta.arena().is_empty() && delta.segments().is_empty());
    }

    #[test]
    fn rows_and_palette_writes() {
        let mut delta = FrameDelta::new();
        delta.write_row(
            PropId::new(3, 0),
            RowLocal::new(crate::NO_PARENT, RowKind::Scroll),
        );
        delta.write_row(PropId::new(3, 0), RowLocal::new(1, RowKind::Scroll));
        assert_eq!(delta.rows().len(), 1);
        assert_eq!(delta.rows()[0].row.parent, 1);
        let entries = [PaletteEntry { rgba: [0.5; 4] }; 2];
        delta.write_palette(u16::MAX - 1, &entries).expect("fits");
        assert!(delta.flags.contains(DeltaFlags::PALETTE));
        assert_eq!(delta.palette_entries(&delta.palette_writes()[0]), entries);
        assert_eq!(
            delta.write_palette(u16::MAX, &entries),
            Err(PaletteRangeError {
                first: u16::MAX,
                count: 2
            })
        );
    }

    #[test]
    fn reset_empties_and_forgets_the_index() {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let seg = delta.begin_segment(header(4, 0, 0));
        seg.finish([0.0; 4]);
        delta.remove_segment(SegmentId::new(9, 1));
        delta.reset();
        assert!(delta.is_empty());
        assert!(!delta.writes_index(4) && !delta.removes(SegmentId::new(9, 1)));
        assert!(delta.arena().capacity() >= ARENA_BUDGET_BYTES);
    }
}
