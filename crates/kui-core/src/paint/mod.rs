//! Paint to records: each painting node's segment is recorded into one
//! scratch buffer, cut off against the store, and published into the
//! frame's delta.
//!
//! - **Segments.** A node paints when it declares a segment at mount
//!   ([`crate::node::MountSpec::segment`]); its segment id is its node id.
//!   A segment that records nothing is removed. Only such a node is
//!   painted: one with no segment draws nothing, so Paint has nothing to do
//!   there and never runs on it (a Paint mark of it is dropped).
//! - **The store** (`store`) is the only CPU copy of the records. Each
//!   painting node owns one chunk, taken at mount from its reserve and
//!   re-sized when it draws past it. A chunk holds kind runs in recording
//!   order: a 16-byte header (kind, count), then the run's records. A run
//!   of a kind whose extent paint gives (glyphs, series draws) keeps its
//!   pad in the header and its bounds in one more block, and a row change
//!   closes it, since the delta takes such a run in one row.
//! - **The cutoff.** After a node's Paint, the scratch is compared with
//!   its chunk, length and bytes. Equal, nothing is queued; otherwise
//!   the scratch is copied into the
//!   chunk and the segment is queued. Only FULL writes an unchanged one.
//! - **Coordinates.** Records are in their root's units: a node's offset
//!   from the nearest segment root above it, the offsets of it and the
//!   nodes between added as whole device pixels (`round(v * s)`) and
//!   divided by the scale once. A root's base is 0. Each root's origin row
//!   carries its own offset from the root above it the same way, parented
//!   to that root's origin row; a table root's carries the device scale.
//! - **Publish**, at the end of a frame (`Painter::publish`), in the
//!   delta's apply order: removals; key edits (a placed label as an order
//!   edit, a kept one as a rekey that keeps the order, both only for
//!   published segments and before the writes, so a rekeyed segment that
//!   is also re-recorded stays in place); the queued writes, replayed from
//!   the store; the origin rows whose value changed; the palette.
//! - **FULL** replays every recorded segment, every origin row and the
//!   whole palette from what the painter holds, without running Paint.
//!   The replay changes nothing, so a test can take it at any time
//!   (`Phases::replay`) and compare it with what the drawing side holds.
//!   It writes every segment from its records, where a FULL publish
//!   pushes the runs it kept (`Painter::replay_keeping`), so the compare
//!   checks those too.

#![forbid(unsafe_code)]

#[cfg(test)]
mod records_tests;
pub(crate) mod slots;
mod store;
#[cfg(test)]
mod tests;
mod verbs;

use std::time::Instant;

use kui_records::{
    AA_PAD_PX, DeltaFlags, Footprint, FrameDelta, GivenBounds, GlyphRec, KindId, Layer, LineRec,
    PaletteEntry, PaletteRangeError, PropId, QuadRec, Record, RowIndex, RowKind, RowLocal, Run,
    SegmentHeader, SegmentId, SegmentRecorder, SeriesDrawRec,
};

use crate::node::{LabelChange, NodeFlags, NodeId, NodeTable, RecordReserve, Unmounted};
use crate::time::{NO_WAKE, PaintTime};
pub use kui_records::{DashEntry, GradientAngle, LineCap, QuadRadii, ShadowShape};
pub use kui_types::CornerRadii;
use slots::LocalSlots;
pub use slots::SlotStats;
use store::{Block, Chunk, Store};
pub use verbs::{Border, Dash, Shadow, Stroke};

/// A bug planted on one painter (`mutants`), so the incremental oracle's
/// tests can show that its checks catch it (`Phases::plant_paint`).
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaintMutant {
    /// The cutoff never fires: an equal re-record is written.
    CutoffNeverFires,
    /// An unmount leaves its published segment on the drawing side.
    UnmountKeepsSegment,
    /// A segment that now records nothing stays on the drawing side.
    EmptyKeepsSegment,
    /// A published segment's new label sends no key edit.
    RelabelDropsEdit,
    /// A moved segment root's origin row is not written.
    MoveSkipsOriginRow,
    /// A FULL replay leaves the palette out.
    FullSkipsPalette,
    /// Publish and replay leave glyph slot assignments out.
    DropSlotAssign,
    /// Publish and replay replace a given-bounds run's bounds with zeros.
    DropGivenBounds,
    /// A FULL publish spoils the kept runs of each chunk it pushes as
    /// kept, just before the push: that push and every later one write
    /// the chunk as an empty segment, until it is written. Kept runs gone
    /// wrong inside a FULL, so the drawing side it builds holds them: of
    /// two replays, only one written from the records differs from it (one
    /// that pushed the kept runs would agree). The oracle's records and
    /// store checks see the empty segment either way.
    KeptRunsSpoil,
}

/// Whether `$mutant` is planted on `$painter`: never, in a build without
/// `mutants`.
macro_rules! planted {
    ($painter:expr, $mutant:ident) => {{
        #[cfg(feature = "mutants")]
        let planted = $painter.mutant == Some(PaintMutant::$mutant);
        #[cfg(not(feature = "mutants"))]
        let planted = false;
        planted
    }};
}

/// A painting node's segment as the painter holds it
/// (`Phases::stored_segment`): for tests that compare it with the drawing
/// side.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSegment {
    /// Its painter's-order key: the node's draw-order label.
    pub key: u64,
    /// Its layer.
    pub layer: Layer,
    /// The origin row its records are drawn with.
    pub root_row: RowIndex,
    /// It is live on the drawing side.
    pub published: bool,
    /// Its records, in recording order: each one's kind and bytes.
    pub records: Vec<(KindId, Vec<u8>)>,
    /// The bounds and pad of each run whose kind does not carry its extent
    /// (glyphs, series draws), in recording order: the union of the
    /// bounds paint gave, and the largest pad it gave floored at
    /// [`kui_records::AA_PAD_PX`], as the delta holds them.
    pub bounds: Vec<([f32; 4], f32)>,
}

/// What the painter did since the window was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaintStats {
    /// Paint calls of painting nodes. Counted only in this crate's
    /// tests: nothing else reads it, so the frame path does not pay for
    /// it.
    #[cfg(test)]
    pub paints: u64,
    /// Paints whose records equalled the stored ones, so nothing was
    /// queued (the cutoff). Counted only in this crate's tests, as
    /// `paints` is.
    #[cfg(test)]
    pub equal: u64,
    /// Paints whose entry kept their spot (a segment root, or a base kept
    /// at the frame's scale), so it was read once and nothing climbed
    /// ([`Painter::paint_kept`]). Counted only in this crate's tests, as
    /// `paints` is.
    #[cfg(test)]
    pub kept: u64,
    /// Runs FULL publishes pushed as they were kept
    /// ([`Painter::write_runs`]); a replay pushes none, as it writes every
    /// chunk. Counted only in this crate's tests, as `paints` is.
    #[cfg(test)]
    pub kept_pushes: u64,
    /// Runs a FULL publish kept from its write of a chunk
    /// ([`Painter::keep_runs`]). Counted only in this crate's tests, as
    /// `paints` is.
    #[cfg(test)]
    pub kept_runs: u64,
    /// Store chunks in use (records and kept runs). Read only in
    /// this crate's tests.
    #[cfg(test)]
    pub chunks: u32,
    /// Segment writes published.
    pub writes: u64,
    /// Segment removals published.
    pub removals: u64,
    /// Order edits published: a published segment's new place.
    pub order_edits: u64,
    /// Rekeys published: a published segment's new key in the same place.
    pub rekeys: u64,
    /// Origin rows written.
    pub origin_writes: u64,
    /// Painting nodes re-painted because they or a non-root above them
    /// moved.
    pub move_rerecords: u64,
    /// Moves Paint looked at: moved nodes that paint or hold a node that
    /// does. A move of a plain subtree is not listed.
    pub moves_listed: u64,
    /// Nodes the move walks visited: each moved non-root's subtree down to
    /// the segment roots below it, past subtrees in which nothing paints,
    /// and once a frame.
    pub move_walked: u64,
    /// Paints that drew past their node's reserve: more record bytes, or
    /// more runs, than it declared.
    pub over_reserve: u64,
    /// Groups drawn by a node that is no segment root, or with a row it
    /// does not own (a debug build stops there): their records were drawn
    /// with the node's other records.
    pub bad_groups: u64,
    /// Times the scratch grew past what it held.
    pub scratch_grows: u64,
    /// Store pages made.
    pub pages: u64,
    /// Chunks given up for a larger class.
    pub chunk_moves: u64,
    /// FULL publishes.
    pub fulls: u64,
}

/// A node's entry in the painter's directory.
#[derive(Debug, Clone, Copy)]
struct Dir {
    /// The node's generation; 0 when no node holds the slot.
    generation: u32,
    /// What it paints, by what it declared at mount.
    paints: Paints,
    /// Its chunk, when it paints and has records or a reserve.
    chunk: Chunk,
    /// Blocks recorded in the chunk.
    len: u32,
    /// The blocks its reserve allows: its records, a header a run, and a
    /// bounds block for each run of a kind whose extent paint gives.
    reserve_blocks: u32,
    /// Its segment is live on the drawing side.
    published: bool,
    /// Its segment waits for publish.
    queued: bool,
    layer: Layer,
    /// The origin row its records are drawn with: its own when it is a
    /// segment root, else its nearest ancestor root's `descendant_row`.
    root_row: RowIndex,
    /// The row its descendants hang from: its [`NodeRef::child_row`] when
    /// declared at mount, else `root_row`.
    descendant_row: RowIndex,
    /// Its own origin row, when it is a segment root.
    origin: Option<PropId>,
    /// The origin row waits for publish.
    origin_queued: bool,
    /// The origin row has been written, with `origin_value`'s bits: the
    /// translation, or the scale twice for a table root.
    origin_written: bool,
    origin_value: [u32; 2],
    /// Its draw-order label.
    key: u64,
    /// Its published segment's key waits for publish.
    key_edit: KeyEdit,
    /// Its records' base ([`Spot::base`]) from its last Paint, when it is
    /// not a segment root: kept while `base_scale` is the frame's scale.
    /// The base is its own offset and those of the non-roots above it, up
    /// to its root, rounded at the scale. A move of any of them forgets it
    /// (`Phases::paint_moves` walks every awake painting node below a moved
    /// non-root, down to the next roots); a sleep does too
    /// ([`Painter::clear`]), as that walk steps over sleeping subtrees; a
    /// scale change does too, by `base_scale`; a mount, a remount included,
    /// starts with none. A node keeps its parent for life, so nothing else
    /// changes it.
    base: [f32; 2],
    /// What its chunk holds besides its records' bytes.
    holds: Holds,
    /// The scale `base` was climbed at; 0, never a scale, when there is
    /// none.
    base_scale: f32,
}

/// What a node paints, by what it declared at mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paints {
    /// No segment: it never paints.
    No,
    /// A segment.
    Plain,
    /// A segment and `NodeFlags::WAKES`: its Paint may ask for a Paint
    /// wake, which is stored after it. Its Paint takes the kept path apart
    /// ([`Painter::paint_kept`]), so a plain one pays nothing for wakes.
    Wakes,
}

/// How a published segment's new key goes out at publish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyEdit {
    /// No new key.
    None,
    /// A rekey: it kept its place.
    Kept,
    /// An order edit: it moved this frame, whatever else relabelled it.
    Placed,
}

// The loops that walk the directory every frame read 80-byte entries: a
// field read only at a FULL publish or an unmount goes beside it
// (`Painter::kept`).
const _: () = assert!(size_of::<Dir>() == 80);

impl Dir {
    const EMPTY: Self = Self {
        generation: 0,
        paints: Paints::No,
        chunk: Chunk::NONE,
        len: 0,
        reserve_blocks: 0,
        published: false,
        queued: false,
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        descendant_row: RowIndex::ZERO,
        origin: None,
        origin_queued: false,
        origin_written: false,
        origin_value: [0; 2],
        key: 0,
        key_edit: KeyEdit::None,
        base: [0.0; 2],
        holds: Holds::NOTHING,
        base_scale: 0.0,
    };

    /// It draws nothing: no records, and its published segment, `id`'s,
    /// removed at publish unless `keep` (a planted fault keeps it).
    fn empty(&mut self, id: NodeId, removed: &mut Vec<SegmentId>, keep: bool) {
        self.len = 0;
        self.holds = Holds::NOTHING;
        self.queued = false;
        if std::mem::take(&mut self.published) && !keep {
            removed.push(segment(id));
        }
    }
}

/// What a node's chunk holds besides its records' bytes, a bit each in one
/// byte. A write of the chunk stores the whole byte ([`Holds::written`]):
/// the store that notes its glyph runs also forgets its kept runs, so
/// keeping them costs a write no instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Holds(u8);

impl Holds {
    /// No glyph run, and no kept runs.
    const NOTHING: Self = Self(0);
    /// At least one glyph run: marked for Paint when the window's glyph
    /// slot table resets so no segment keeps stale slots.
    const GLYPHS: u8 = 1;
    /// `Painter::kept` holds the runs its records were pushed as (set at
    /// a FULL publish, [`Painter::keep_runs`]).
    const RUNS: u8 = 2;
    /// The kept runs are spoiled: set only by a planted `KeptRunsSpoil`
    /// (`mutants`), and forgotten with them at a write.
    const SPOILED: u8 = 4;

    /// What a chunk just written holds: its glyph runs, and no kept runs.
    const fn written(glyphs: bool) -> Self {
        if glyphs {
            Self(Self::GLYPHS)
        } else {
            Self::NOTHING
        }
    }

    const fn glyphs(self) -> bool {
        self.0 & Self::GLYPHS != 0
    }

    const fn runs(self) -> bool {
        self.0 & Self::RUNS != 0
    }
}

/// The buffer one Paint call records into: kind runs, each a header block
/// `[kind, count, 0, 0]` and then its records. A run of a kind whose
/// extent paint gives has the header `[kind, count, pad bits, 0]` and
/// then a block of its bounds' bits before its records.
///
/// The records are `blocks[..len]`. `blocks` is kept filled to its
/// capacity (its `Vec` length is its capacity), so a record can be written
/// where it goes, behind one length check ([`Scratch::slot`]), with no
/// copy of it made on the stack first: `fill_rect` and the line verbs do.
/// A verb that builds its quad first copies it in through
/// [`Scratch::push`], out of line, which keeps the verb small enough for a
/// body's paint to inline it. The open run's header leaves its count
/// out until the run closes ([`close`]): its records are the blocks
/// from its first record to `len`.
#[derive(Debug)]
pub(crate) struct Scratch {
    blocks: Vec<Block>,
    /// The blocks recorded: `blocks[..len]`. A `u32`, as a chunk's length
    /// is, so `len` plus a record's blocks never wraps and the compiler
    /// drops the slot's second length check.
    len: u32,
    /// The open run: the last record's.
    open: Option<Open>,
    /// Whether the current recording pushed at least one glyph record.
    has_glyphs: bool,
    /// Times it grew past what it held.
    grows: u64,
    /// Groups a Paint drew off a root or with another's row.
    pub(crate) bad_groups: u64,
    /// Text verb calls in Paint when the window has no text engine.
    pub(crate) textless: u64,
    /// The nodes whose Paint asked for a `Props` run
    /// (`PaintCx::request_props`), until the pass's boundary lists them.
    /// Held here, behind the painter's box, so `Phases` does not grow.
    /// Reserved at creation for one ask a node of the window, from
    /// [`PROPS_ASKS_MIN`] up to [`PROPS_ASKS`] ([`props_asks`]), so the
    /// first asks never allocate inside Paint (fix-check N1, F-519); a
    /// Paint pass with more grows it until they fit, and it keeps that
    /// room.
    pub(crate) props_asks: Vec<NodeId>,
    /// The frame's time, as Paint reads it (`PaintCx::sample_time`).
    pub(crate) time: PaintTime,
    /// The earliest Paint wake the running Paint asked
    /// (`PaintCx::repaint_at`), or [`NO_WAKE`]. Only a `WAKES` node's
    /// Paint writes it, and its store takes it back to none.
    pub(crate) ask: i64,
    /// Asks from a node mounted without `WAKES`, dropped (a debug build
    /// stops at the first).
    pub(crate) dropped_asks: u64,
}

/// The most `Props` asks a window reserves room for: a drifting
/// control's resize or a look swap it caught, or the first resize of a
/// dashboard whose every tile asks ([`Scratch::props_asks`], F-519). A
/// window reserves one a node up to this ([`props_asks`]); at the cap
/// that is 8 KiB of node ids in the painter's scratch and 2 KiB of the
/// phase queue's order, 10 KiB a window (14 KiB in a debug build, whose
/// ids carry a tag: 12 + 2). A Paint pass that asks for more grows both
/// until they fit, and they keep that room (F-742).
const PROPS_ASKS: usize = 1_024;

/// The fewest `Props` asks a window reserves room for, whatever its node
/// count: `Config::nodes` is room, not a limit.
const PROPS_ASKS_MIN: usize = 16;

/// The `Props` asks a window of `nodes` nodes reserves room for: one a
/// node, at least [`PROPS_ASKS_MIN`] and up to [`PROPS_ASKS`]. The
/// painter's scratch holds the asks' nodes, and the phase queue's order
/// one entry an ask.
pub(crate) fn props_asks(nodes: usize) -> usize {
    nodes.clamp(PROPS_ASKS_MIN, PROPS_ASKS)
}

/// A record kind the scratch writes in place ([`Scratch::slot`]): its
/// blocks, cast to it.
pub(crate) trait InPlace: Footprint {
    /// The record `blocks` hold, which are exactly its blocks.
    fn cast(blocks: &mut [Block]) -> &mut Self;
}

impl InPlace for QuadRec {
    #[inline]
    fn cast(blocks: &mut [Block]) -> &mut Self {
        let blocks: &mut [Block; 3] = blocks.try_into().expect("a quad's three blocks");
        bytemuck::cast_mut(blocks)
    }
}

impl InPlace for LineRec {
    #[inline]
    fn cast(blocks: &mut [Block]) -> &mut Self {
        let blocks: &mut [Block; 2] = blocks.try_into().expect("a line's two blocks");
        bytemuck::cast_mut(blocks)
    }
}

impl Scratch {
    /// A scratch for a window of `nodes` nodes ([`props_asks`]).
    fn new(nodes: usize) -> Self {
        Self {
            blocks: Vec::new(),
            len: 0,
            open: None,
            has_glyphs: false,
            grows: 0,
            bad_groups: 0,
            textless: 0,
            props_asks: Vec::with_capacity(props_asks(nodes)),
            // The base the wakes count from: any instant serves (they are
            // signed), read once per window.
            time: PaintTime::new(Instant::now()),
            ask: NO_WAKE,
            dropped_asks: 0,
        }
    }

    fn clear(&mut self) {
        self.len = 0;
        self.open = None;
        self.has_glyphs = false;
    }

    /// Room for `len` blocks: grown, and counted, when it holds fewer. It
    /// grows as a `Vec` does, and is filled to its new capacity.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, len: usize) {
        assert!(
            u32::try_from(len).is_ok(),
            "a Paint recorded {len} blocks, past what a chunk holds"
        );
        self.grows += 1;
        self.blocks.reserve(len - self.blocks.len());
        self.blocks.resize(self.blocks.capacity(), Block::default());
    }

    /// Room for `blocks` blocks, counted when that grows it.
    fn reserve(&mut self, blocks: usize) {
        if blocks > self.blocks.len() {
            self.grow(blocks);
        }
    }

    /// The records, their open run closed.
    fn records(&mut self) -> &[Block] {
        let blocks = &mut self.blocks[..self.len as usize];
        close(blocks, self.open);
        blocks
    }

    /// The place of one more `R` record, at the end of the open run when
    /// it is of `R`'s kind and in a new run otherwise. Only kinds that
    /// carry their extent: a glyph or a series draw goes through
    /// [`Self::push_given`]. The caller writes the whole record there.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn slot<R: InPlace>(&mut self) -> &mut R {
        const { assert!(R::SIZE % 16 == 0 && align_of::<R>() == 16) };
        let at = self.len as usize;
        let end = at + R::SIZE / 16;
        let room = self.blocks.len();
        if matches!(self.open, Some(Open { kind, .. }) if kind == R::KIND) {
            if end <= room {
                self.len = end as u32;
                return R::cast(&mut self.blocks[at..end]);
            }
        } else if end < room {
            let blocks = self.blocks.as_mut_slice();
            close(&mut blocks[..at], self.open);
            blocks[at] = Block([R::KIND as u32, 0, 0, 0]);
            self.open = Some(Open::new(at, R::KIND, 0));
            self.len = end as u32 + 1;
            return R::cast(&mut blocks[at + 1..=end]);
        }
        self.grow_slot()
    }

    /// Append `record`: [`Self::slot`] behind a call, so a verb that builds
    /// its record before it pushes it stays small enough for a body's paint
    /// to inline it.
    #[inline(never)]
    pub(crate) fn push<R: InPlace>(&mut self, record: &R) {
        *self.slot() = *record;
    }

    /// [`Self::slot`] past the room: the scratch grown, then the slot.
    #[cold]
    #[inline(never)]
    fn grow_slot<R: InPlace>(&mut self) -> &mut R {
        self.grow(self.len as usize + 1 + R::SIZE / 16);
        self.slot()
    }

    /// Append `record`, a kind whose extent paint gives, drawing within
    /// `bounds` (in its row's units) grown by `pad` device pixels. It joins
    /// the open run when that run has its kind and its row, which takes
    /// the union of the bounds and the larger pad; otherwise it opens one.
    /// The pad is kept floored at [`AA_PAD_PX`], as the delta floors it,
    /// so a pad below the fringe (or NaN) changes nothing the cutoff sees.
    pub(crate) fn push_given<R: GivenBounds>(&mut self, record: &R, bounds: [f32; 4], pad: f32) {
        const { assert!(R::SIZE % 16 == 0 && align_of::<R>() == 16) };
        let records: &[Block] = bytemuck::cast_slice(std::slice::from_ref(record));
        let at = self.open_given(R::KIND, record.row(), bounds, pad, records.len(), 0);
        let end = at + records.len();
        self.blocks[at..end].copy_from_slice(records);
        self.len = end as u32;
        if R::KIND == KindId::Glyph {
            self.has_glyphs = true;
        }
    }

    /// Append a batch of `count` glyph records in `row` with run `bounds` and
    /// `pad` (floored at [`AA_PAD_PX`]), updating the run header and bounds
    /// once for the whole call instead of once per glyph. `flags` is the
    /// batch's class: [`Run::SLIM`] when none of its glyphs comes from a
    /// colour face (the plain glyph pipeline draws it), else 0; a batch
    /// that joins the open run leaves it the flags both have.
    pub(crate) fn push_glyph_run(
        &mut self,
        row: RowIndex,
        bounds: [f32; 4],
        pad: f32,
        count: usize,
        glyphs: impl Iterator<Item = GlyphRec>,
        flags: u8,
    ) {
        const { assert!(GlyphRec::SIZE == 32 && align_of::<GlyphRec>() == 16) };
        if count == 0 {
            return;
        }
        let per = GlyphRec::SIZE / 16;
        let at = self.open_given(KindId::Glyph, row.get(), bounds, pad, count * per, flags);
        let mut written = 0;
        for (place, glyph) in self.blocks[at..at + count * per]
            .chunks_exact_mut(per)
            .zip(glyphs)
        {
            place.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(&glyph)));
            written += 1;
        }
        debug_assert_eq!(
            written, count,
            "push_glyph_run iterator length must match count"
        );
        self.len = (at + written * per) as u32;
        self.has_glyphs = true;
    }

    /// Append one series draw: `draw` once per chunk, chunks 0 to
    /// `chunks - 1`, as a run of its own within `bounds` grown by `pad`,
    /// whose flags are `draw`'s run class ([`SeriesDrawRec::run_class`]).
    /// A series never joins the open run: each is its own run (a damaged
    /// frame can then trim one series to the chunks a rect meets), and a
    /// line run never takes an area run's class, which would draw both in
    /// the general pipeline.
    pub(crate) fn push_series(
        &mut self,
        draw: &SeriesDrawRec,
        chunks: u32,
        bounds: [f32; 4],
        pad: f32,
    ) {
        const { assert!(SeriesDrawRec::SIZE == 48 && align_of::<SeriesDrawRec>() == 16) };
        if chunks == 0 {
            return;
        }
        let per = SeriesDrawRec::SIZE / 16;
        let blocks = chunks as usize * per;
        // Close the open run first, so `open_given` starts a run of its own.
        let len = self.len as usize;
        close(&mut self.blocks[..len], self.open.take());
        let at = self.open_given(
            KindId::SeriesDraw,
            draw.row(),
            bounds,
            pad,
            blocks,
            draw.run_class(),
        );
        for (chunk, place) in (0..chunks).zip(self.blocks[at..at + blocks].chunks_exact_mut(per)) {
            let mut record = *draw;
            record.chunk = chunk;
            place.copy_from_slice(bytemuck::cast_slice(std::slice::from_ref(&record)));
        }
        self.len = (at + blocks) as u32;
    }

    /// Room for `blocks` more blocks of `kind`, whose extent paint gives,
    /// in `row`, drawing within `bounds` grown by `pad` (floored at
    /// [`AA_PAD_PX`], as the delta floors it, so a pad below the fringe or
    /// NaN changes nothing the cutoff sees): the open run when it has the
    /// kind and the row, its bounds and pad joined and its flags ANDed with
    /// `flags` (the header's word 3), else a new run with `flags`. Returns
    /// where the records go; `len` is left for the caller.
    fn open_given(
        &mut self,
        kind: KindId,
        row: u32,
        bounds: [f32; 4],
        pad: f32,
        blocks: usize,
        flags: u8,
    ) -> usize {
        let pad = pad.max(AA_PAD_PX);
        let joins = matches!(
            self.open,
            Some(Open { kind: open, row: open_row, .. }) if open == kind && open_row == row
        );
        let at = self.len as usize;
        let end = at + blocks + if joins { 0 } else { 2 };
        if end > self.blocks.len() {
            self.grow(end);
        }
        if let (true, Some(Open { at: open, .. })) = (joins, self.open) {
            let [header, held, ..] = &mut self.blocks[open as usize..] else {
                unreachable!("a given run holds its header and bounds blocks")
            };
            header.0[2] = f32::from_bits(header.0[2]).max(pad).to_bits();
            header.0[3] &= u32::from(flags);
            held.0 = union(held.0.map(f32::from_bits), bounds).map(f32::to_bits);
            return at;
        }
        close(&mut self.blocks[..at], self.open);
        self.blocks[at] = Block([kind as u32, 0, pad.to_bits(), u32::from(flags)]);
        self.blocks[at + 1] = Block(bounds.map(f32::to_bits));
        self.open = Some(Open::new(at, kind, row));
        at + 2
    }

    /// Whether nothing is recorded.
    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Write `open`'s count into its header in `blocks`, which end where the
/// run does: the blocks from its first record on, over a record's blocks.
#[inline]
fn close(blocks: &mut [Block], open: Option<Open>) {
    if let Some(Open { at, first, per, .. }) = open {
        let span = blocks.len() as u32 - first;
        debug_assert_eq!(span % u32::from(per), 0, "a run ends where a record does");
        blocks[at as usize].0[1] = span / u32::from(per);
    }
}

/// The scratch's open run: its header's index, its first record's (past
/// the header, and the bounds block of a kind whose extent paint gives),
/// for a kind whose extent paint gives its row, its kind, and its kind's
/// blocks a record ([`close`] takes its count from those).
///
/// The row is a bare `u32`, 0 for a kind that carries its extent: no kind
/// is pushed both ways, so the kind tells which runs have a row. An
/// `Option` there would take over `Option<Open>`'s niche from the kind,
/// and every [`Scratch::slot`] would test it before the kind (3
/// instructions a record).
#[derive(Debug, Clone, Copy)]
struct Open {
    at: u32,
    first: u32,
    row: u32,
    kind: KindId,
    per: u8,
}

impl Open {
    /// The run whose header is at `at`.
    #[inline]
    fn new(at: usize, kind: KindId, row: u32) -> Self {
        let given = matches!(kind, KindId::Glyph | KindId::SeriesDraw);
        Self {
            at: at as u32,
            first: (at + 1 + usize::from(given)) as u32,
            row,
            kind,
            per: blocks_of(kind) as u8,
        }
    }
}

/// The smallest box holding `a` and `b`.
fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// `id`'s entry in `dir`, when it holds `id`'s generation.
fn entry_in(dir: &[Dir], id: NodeId) -> Option<&Dir> {
    dir.get(id.index() as usize)
        .filter(|dir| dir.generation == id.generation() && dir.generation != 0)
}

/// [`entry_in`], to change.
fn entry_in_mut(dir: &mut [Dir], id: NodeId) -> Option<&mut Dir> {
    dir.get_mut(id.index() as usize)
        .filter(|dir| dir.generation == id.generation() && dir.generation != 0)
}

/// Blocks a reserve's records and run headers fill, with the bounds block
/// of each run whose extent paint gives.
fn reserve_blocks(reserve: RecordReserve) -> u32 {
    reserve
        .record_bytes()
        .div_ceil(16)
        .saturating_add(reserve.runs())
        .saturating_add(reserve.given_runs())
}

/// A record kind's size in blocks.
fn blocks_of(kind: KindId) -> usize {
    match kind {
        KindId::Quad => QuadRec::SIZE / 16,
        KindId::Line => LineRec::SIZE / 16,
        KindId::Glyph => GlyphRec::SIZE / 16,
        KindId::SeriesDraw => SeriesDrawRec::SIZE / 16,
        _ => unreachable!("paint records no {kind:?}"),
    }
}

/// The kind a run header names.
fn kind_of(kind: u32) -> KindId {
    const QUAD: u32 = KindId::Quad as u32;
    const LINE: u32 = KindId::Line as u32;
    const GLYPH: u32 = KindId::Glyph as u32;
    const SERIES: u32 = KindId::SeriesDraw as u32;
    match kind {
        QUAD => KindId::Quad,
        LINE => KindId::Line,
        GLYPH => KindId::Glyph,
        SERIES => KindId::SeriesDraw,
        _ => unreachable!("paint records no kind {kind}"),
    }
}

/// One stored run: its kind, and for a kind that does not carry its
/// extent its bounds and pad as stored (the union of the bounds paint gave
/// and the largest pad, floored at the fringe) with its flags (its class,
/// [`Run::SLIM`]); and its records' blocks. Only such a kind reads its
/// header's flags word: a quad's flags come from its records.
#[derive(Debug, Clone, Copy)]
struct StoredRun<'a> {
    kind: KindId,
    given: Option<([f32; 4], f32, u8)>,
    blocks: &'a [Block],
}

impl StoredRun<'_> {
    fn push_into(&self, recorder: &mut SegmentRecorder<'_>) {
        const ONE_ROW: &str = "a stored run of given bounds has one row";
        let blocks = self.blocks;
        match (self.kind, self.given) {
            (KindId::Quad, None) => recorder.push::<QuadRec>(bytemuck::cast_slice(blocks)),
            (KindId::Line, None) => recorder.push::<LineRec>(bytemuck::cast_slice(blocks)),
            (KindId::Glyph, Some((bounds, pad, flags))) => recorder
                .push_with_bounds_flagged::<GlyphRec>(
                    bytemuck::cast_slice(blocks),
                    bounds,
                    pad,
                    flags,
                )
                .expect(ONE_ROW),
            (KindId::SeriesDraw, Some((bounds, pad, flags))) => recorder
                .push_with_bounds_flagged::<SeriesDrawRec>(
                    bytemuck::cast_slice(blocks),
                    bounds,
                    pad,
                    flags,
                )
                .expect(ONE_ROW),
            (kind, _) => unreachable!("paint records no {kind:?} run"),
        }
    }
}

/// A chunk's kind runs, in recording order.
fn runs(mut blocks: &[Block]) -> impl Iterator<Item = StoredRun<'_>> {
    std::iter::from_fn(move || {
        let [header, rest @ ..] = blocks else {
            return None;
        };
        let [kind, count, ..] = header.0;
        let kind = kind_of(kind);
        let (given, rest) = match kind {
            KindId::Glyph | KindId::SeriesDraw => {
                let [bounds, rest @ ..] = rest else {
                    unreachable!("a run of given bounds holds its bounds block")
                };
                let [_, _, pad, flags] = header.0;
                (
                    Some((
                        bounds.0.map(f32::from_bits),
                        f32::from_bits(pad),
                        flags as u8,
                    )),
                    rest,
                )
            }
            _ => (None, rest),
        };
        let (run, next) = rest.split_at(count as usize * blocks_of(kind));
        blocks = next;
        Some(StoredRun {
            kind,
            given,
            blocks: run,
        })
    })
}

/// A run a write pushed, kept as two blocks ([`Painter::keep_runs`]):
/// its bounds' bits, then its pad's bits, its count, its row, and one
/// word of its kind, its flags, `skip` (the blocks before its first record
/// in the chunk, past the run before it: the stored run's header, and its
/// bounds block for a kind whose extent paint gives, when the run starts
/// a stored run; 0 for a stored run's next row) and `per` (its kind's
/// blocks a record).
fn kept_blocks(run: &Run, skip: u32, per: u32) -> [Block; 2] {
    debug_assert!(skip <= 2 && per <= 4, "skip {skip}, per {per}");
    [
        Block(run.bounds.map(f32::to_bits)),
        Block([
            run.pad.to_bits(),
            run.count,
            run.row,
            u32::from(run.kind as u8) | u32::from(run.flags) << 8 | skip << 16 | per << 24,
        ]),
    ]
}

/// The run [`kept_blocks`] kept, at offset 0, with the blocks before its
/// records and its records' blocks.
#[inline]
fn kept_of(kept: &[Block]) -> (Run, usize, usize) {
    let [bounds, Block([pad, count, row, word])] = kept else {
        unreachable!("a kept run is two blocks")
    };
    let run = Run {
        bounds: bounds.0.map(f32::from_bits),
        offset: 0,
        count: *count,
        row: *row,
        pad: f32::from_bits(*pad),
        kind: kind_of(word & 0xff),
        flags: (word >> 8) as u8,
    };
    let skip = ((word >> 16) & 0xff) as usize;
    (run, skip, (*count * (word >> 24)) as usize)
}

fn segment(id: NodeId) -> SegmentId {
    SegmentId::new(id.index(), id.generation()).expect("node indices are below 2^24")
}

fn row_index(row: PropId) -> RowIndex {
    RowIndex::new(row.index()).expect("row indices are below 2^24")
}

/// Where a node's records go: its base offset in its root's units, the
/// row they are drawn with, and whether it is a root.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spot {
    pub(crate) base: [f32; 2],
    pub(crate) row: RowIndex,
    pub(crate) root: bool,
}

/// `from`'s base: [`climb`]'s sum, in `from`'s root's units.
fn base_at(table: &NodeTable, rects: &[[f32; 4]], scale: f32, from: NodeId) -> [f32; 2] {
    let (sum, _) = climb(table, rects, scale, from);
    [sum[0] / scale, sum[1] / scale]
}

/// The sum, in whole device pixels, of the offsets of `from` and its
/// ancestors up to the first segment root among them (not counted), and
/// that root. Every table root is a segment root, so a consistent table
/// always reaches one; a table a planted bug broke (the incremental
/// oracle's) ends the climb where its chain does, for the checks to
/// report.
fn climb(table: &NodeTable, rects: &[[f32; 4]], scale: f32, from: NodeId) -> ([f32; 2], NodeId) {
    let mut sum = [0.0f32; 2];
    let mut at = from;
    while let Some(node) = table.node(at) {
        if node.flags().contains(NodeFlags::ORIGIN) {
            break;
        }
        let rect = rects[at.index() as usize];
        sum[0] += (rect[0] * scale).round();
        sum[1] += (rect[1] * scale).round();
        let Some(parent) = node.parent() else {
            break;
        };
        at = parent;
    }
    (sum, at)
}

/// The painter: the store, the directory, the scratch and what waits for
/// publish.
#[derive(Debug)]
pub(crate) struct Painter {
    store: Store,
    dir: Vec<Dir>,
    pub(crate) scratch: Scratch,
    /// Segments to write, by node id (an entry whose node is gone is
    /// skipped). Publish empties it, and a node joins it at most once a
    /// frame, when it paints, so it holds at most the live painting nodes.
    queue: Vec<NodeId>,
    /// Published segments to remove.
    removed: Vec<SegmentId>,
    /// Property and origin rows freed on unmount, to remove on the drawing side.
    removed_rows: Vec<PropId>,
    /// Published segments whose key changed, each once a frame (its
    /// entry's `key_edit` says how), so it holds at most the live
    /// painting nodes.
    keys: Vec<NodeId>,
    /// Origin rows to write, by node id. A root joins it at mount, so roots
    /// mounted and unmounted between two publishes leave entries behind:
    /// those are dropped before it grows.
    origins: Vec<NodeId>,
    palette: Vec<PaletteEntry>,
    /// The palette's slots written since the last publish, [first, end).
    palette_dirty: Option<(u32, u32)>,
    /// The scale the table roots' origin rows were last queued for.
    scale: f32,
    /// Each entry's kept runs, by its index in `dir`: a chunk of two
    /// blocks for each run its records were last pushed as, in run order,
    /// while its `holds` says so ([`Painter::keep_runs`]). Beside `dir`,
    /// not in it: only a FULL publish and an unmount read it, and `Dir`
    /// stays 80 bytes for the loops that walk it every frame.
    /// Grown by a FULL publish only.
    kept: Vec<Chunk>,
    /// Live nodes without `sleep::ASLEEP`. Kept inside the boxed `Painter`
    /// so `Tree` and `Phases` stay their pinned size.
    awake: u32,
    /// Highest `awake` seen since the window was made.
    awake_high_water: u32,
    /// Awake count the frame lists are fitted to (`Config::shown_nodes()`
    /// initially; raised in `Phases::fit_awake_room` when `awake_high_water`
    /// passes it).
    fitted_awake: u32,
    stats: PaintStats,
    /// Runs a FULL publish pushed as they were kept. Counted only in
    /// this crate's tests, in a cell, as [`Self::write_runs`] holds `&self`
    /// beside the entry and the kept runs it borrows.
    #[cfg(test)]
    kept_pushes: std::cell::Cell<u64>,
    #[cfg(feature = "mutants")]
    mutant: Option<PaintMutant>,
}

impl Painter {
    /// A painter reserved for `kept` table slots and `shown` awake nodes.
    pub(crate) fn new(kept: usize, shown: usize) -> Self {
        Self {
            store: Store::new(),
            dir: Vec::with_capacity(kept),
            scratch: Scratch::new(shown),
            queue: Vec::with_capacity(shown),
            removed: Vec::with_capacity(shown),
            removed_rows: Vec::with_capacity(kept),
            keys: Vec::with_capacity(shown),
            origins: Vec::with_capacity(shown),
            palette: Vec::new(),
            palette_dirty: None,
            scale: 0.0,
            kept: Vec::new(),
            awake: 0,
            awake_high_water: 0,
            fitted_awake: u32::try_from(shown).unwrap_or(u32::MAX),
            stats: PaintStats::default(),
            #[cfg(test)]
            kept_pushes: std::cell::Cell::new(0),
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// Count `count` live nodes becoming awake; returns whether
    /// `awake_high_water` passed `fitted_awake`, so the frame lists get room
    /// before the next Measure ([`crate::phase::Phases`]'s `fit_awake_room`).
    #[inline]
    pub(crate) fn note_awake_added(&mut self, count: u32) -> bool {
        self.awake = self.awake.checked_add(count).expect("awake count fits u32");
        if self.awake > self.awake_high_water {
            self.awake_high_water = self.awake;
        }
        self.awake_high_water > self.fitted_awake
    }

    /// Count `count` live awake nodes sleeping or unmounting. A miscount
    /// (none is known) stops at 0 in a release build: a wrapped count
    /// would ask the frame lists for room for billions of nodes.
    #[inline]
    pub(crate) fn note_awake_removed(&mut self, count: u32) {
        debug_assert!(
            self.awake >= count,
            "awake underflow: {} < {count}",
            self.awake
        );
        self.awake = self.awake.saturating_sub(count);
    }

    #[cfg(any(test, debug_assertions))]
    #[inline]
    pub(crate) const fn awake(&self) -> u32 {
        self.awake
    }

    #[inline]
    pub(crate) const fn awake_high_water(&self) -> u32 {
        self.awake_high_water
    }

    /// Plant `mutant` (`mutants`).
    #[cfg(feature = "mutants")]
    pub(crate) const fn plant(&mut self, mutant: PaintMutant) {
        self.mutant = Some(mutant);
    }

    /// Room for `slots` kept table slots in `removed_rows`, at the end of a
    /// frame that mounted: unmounting a whole sleeping page pushes its freed
    /// rows here without allocating.
    pub(crate) fn fit_kept(&mut self, slots: usize) {
        use crate::phase::reserve_to;
        reserve_to(&mut self.removed_rows, slots);
    }

    /// Room for `awake` nodes in the lists a frame fills at most once per
    /// awake node (the segments and keys to write, the origin rows, the
    /// segments to remove: every published node was awake at the previous
    /// publish boundary) and for their `Props` asks ([`props_asks`]), when
    /// the awake high-water passes the room they have (F-746,
    /// `Phases::fit_awake_room`): a window grows them before the Measure of
    /// the frame that shows the nodes, not in a later resize, crossing or
    /// unmount. A reserve that grows a list doubles it.
    pub(crate) fn fit_awake(&mut self, awake: usize) {
        use crate::phase::reserve_to;
        reserve_to(&mut self.queue, awake);
        reserve_to(&mut self.keys, awake);
        reserve_to(&mut self.origins, awake);
        reserve_to(&mut self.removed, awake);
        reserve_to(&mut self.scratch.props_asks, props_asks(awake));
        self.fitted_awake = self
            .fitted_awake
            .max(u32::try_from(awake).unwrap_or(u32::MAX));
    }

    /// The length and capacity of each list [`Self::fit_awake`] and
    /// [`Self::fit_kept`] size (F-746's growth test): the segments and keys
    /// to write, the origin rows, the segments and rows to remove.
    #[cfg(test)]
    pub(crate) fn room(&self) -> [(usize, usize); 5] {
        [
            (self.queue.len(), self.queue.capacity()),
            (self.keys.len(), self.keys.capacity()),
            (self.origins.len(), self.origins.capacity()),
            (self.removed.len(), self.removed.capacity()),
            (self.removed_rows.len(), self.removed_rows.capacity()),
        ]
    }

    pub(crate) fn stats(&self) -> PaintStats {
        PaintStats {
            scratch_grows: self.scratch.grows,
            bad_groups: self.scratch.bad_groups,
            pages: self.store.pages() as u64,
            #[cfg(test)]
            kept_pushes: self.kept_pushes.get(),
            #[cfg(test)]
            chunks: self.store.live(),
            ..self.stats
        }
    }

    fn entry(&self, id: NodeId) -> Option<&Dir> {
        entry_in(&self.dir, id)
    }

    fn entry_mut(&mut self, id: NodeId) -> Option<&mut Dir> {
        entry_in_mut(&mut self.dir, id)
    }

    /// A chunk of `blocks` blocks.
    fn alloc(&mut self, blocks: u32) -> Chunk {
        self.store.alloc(blocks).0
    }

    /// `id` was just mounted in `table`: its entry, its chunk from its
    /// reserve (unless mounted asleep, where its first Paint after waking
    /// takes one), and its origin row queued when it is a root. The scratch
    /// grows to the largest reserve.
    pub(crate) fn mount(&mut self, id: NodeId, table: &NodeTable, asleep: bool) {
        let node = table.node(id).expect("a node just mounted");
        let flags = node.flags();
        let index = id.index() as usize;
        if self.dir.len() <= index {
            self.dir.resize(index + 1, Dir::EMPTY);
        }
        let origin = node.origin_row();
        let root_row = match (origin, node.parent()) {
            (Some(row), _) => row_index(row),
            (None, Some(parent)) => self.dir[parent.index() as usize].descendant_row,
            (None, None) => unreachable!("a table root is a segment root"),
        };
        let descendant_row = node.child_row().map_or(root_row, row_index);
        let paints = flags.contains(NodeFlags::PAINTS);
        let reserve = node.reserve();
        let chunk = match reserve_blocks(reserve) {
            0 => Chunk::NONE,
            blocks if paints && !asleep => self.alloc(blocks),
            _ => Chunk::NONE,
        };
        self.dir[index] = Dir {
            generation: id.generation(),
            paints: match (paints, flags.contains(NodeFlags::WAKES)) {
                (false, _) => Paints::No,
                (true, false) => Paints::Plain,
                (true, true) => Paints::Wakes,
            },
            chunk,
            reserve_blocks: reserve_blocks(reserve),
            layer: if flags.contains(NodeFlags::OVERLAY) {
                Layer::Overlay
            } else {
                Layer::Base
            },
            root_row,
            descendant_row,
            origin,
            ..Dir::EMPTY
        };
        if origin.is_some() {
            self.queue_origin(id);
        }
        self.scratch
            .reserve(reserve_blocks(table.largest_reserve()) as usize);
    }

    /// `gone` was unmounted: its published segment and freed rows are
    /// removed at publish, and its chunk is free. Returns whether it
    /// painted with `NodeFlags::WAKES` (it held a Paint wake entry).
    pub(crate) fn unmount(&mut self, gone: &Unmounted) -> bool {
        let Some(dir) = self.entry_mut(gone.id) else {
            return false;
        };
        let (published, origin_written, chunk) = (dir.published, dir.origin_written, dir.chunk);
        let wakes = dir.paints == Paints::Wakes;
        *dir = Dir::EMPTY;
        if published && !planted!(self, UnmountKeepsSegment) {
            self.removed.push(segment(gone.id));
        }
        if origin_written && let Some(origin) = gone.origin {
            self.removed_rows.push(origin);
        }
        for row in gone.rows.iter() {
            self.removed_rows.push(row);
        }
        self.store.free(chunk);
        if let Some(kept) = self.kept.get_mut(gone.id.index() as usize) {
            self.store.free(std::mem::replace(kept, Chunk::NONE));
        }
        wakes
    }

    /// `id`'s reserve is now `reserve`: its chunk takes the class the
    /// reserve needs, never smaller than what it holds (unless `asleep`, in
    /// which case its chunk stays free until it wakes and paints).
    pub(crate) fn set_reserve(
        &mut self,
        id: NodeId,
        reserve: RecordReserve,
        table: &NodeTable,
        asleep: bool,
    ) {
        let Some(&dir) = self.entry(id) else {
            return;
        };
        let index = id.index() as usize;
        self.dir[index].reserve_blocks = reserve_blocks(reserve);
        let blocks = reserve_blocks(reserve).max(dir.len);
        let class = store::class_for(blocks);
        if !asleep
            && dir.paints != Paints::No
            && blocks > 0
            && (!dir.chunk.is_some() || class != store::class_for(dir.chunk.blocks()))
        {
            let (old, new) = (dir.chunk, self.alloc(blocks));
            for at in 0..dir.len as usize {
                let block = self.store.get(old, dir.len)[at];
                self.store.get_mut(new)[at] = block;
            }
            self.store.free(old);
            self.dir[index].chunk = new;
        }
        self.scratch
            .reserve(reserve_blocks(table.largest_reserve()) as usize);
    }

    /// `id`'s draw-order label is now `key`. A published segment's key is
    /// sent at publish: as a rekey when it kept its place.
    pub(crate) fn relabel(&mut self, id: NodeId, key: u64, change: LabelChange) {
        let drop_edit = planted!(self, RelabelDropsEdit);
        let Some(dir) = self.entry_mut(id) else {
            return;
        };
        dir.key = key;
        if dir.published && !drop_edit {
            let first = dir.key_edit == KeyEdit::None;
            if dir.key_edit != KeyEdit::Placed {
                dir.key_edit = match change {
                    LabelChange::Placed => KeyEdit::Placed,
                    LabelChange::Kept => KeyEdit::Kept,
                };
            }
            if first {
                self.keys.push(id);
            }
        }
    }

    /// A painting node was marked to re-paint for a move.
    pub(crate) const fn count_move_rerecord(&mut self) {
        self.stats.move_rerecords += 1;
    }

    /// Paint looked at a move.
    pub(crate) const fn count_move_listed(&mut self) {
        self.stats.moves_listed += 1;
    }

    /// A move walk visited `nodes` nodes.
    pub(crate) const fn count_move_walk(&mut self, nodes: usize) {
        self.stats.move_walked += nodes as u64;
    }

    /// A moved segment root: write its origin row at publish (when its
    /// value changed).
    pub(crate) fn queue_moved_origin(&mut self, id: NodeId) {
        if !planted!(self, MoveSkipsOriginRow) {
            self.queue_origin(id);
        }
    }

    /// Write `id`'s origin row at publish (when its value changed).
    pub(crate) fn queue_origin(&mut self, id: NodeId) {
        if let Some(dir) = self.entry_mut(id)
            && dir.origin.is_some()
            && !dir.origin_queued
        {
            dir.origin_queued = true;
            if self.origins.len() == self.origins.capacity() {
                // Roots mounted and unmounted since the last publish left
                // entries behind: drop them before the list grows.
                let dir = &self.dir;
                self.origins
                    .retain(|&id| entry_in(dir, id).is_some_and(|dir| dir.origin_queued));
            }
            self.origins.push(id);
        }
    }

    /// Where `id`'s records go. Only a node that declared a segment is
    /// painted, so `id` has one. A non-root's base is the one kept from
    /// its last Paint at `scale` (`Dir::base`); without one it climbs,
    /// and keeps what it found. A `recheck` always climbs and keeps
    /// nothing.
    pub(crate) fn spot(
        &mut self,
        id: NodeId,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        recheck: bool,
    ) -> Spot {
        let Some(dir) = self.entry_mut(id) else {
            // No entry: only a planted table's stale id is painted so.
            return Spot {
                base: base_at(table, rects, scale, id),
                row: Dir::EMPTY.root_row,
                root: false,
            };
        };
        let (row, root) = (dir.root_row, dir.origin.is_some());
        let base = if root {
            [0.0; 2]
        } else if dir.base_scale == scale && !recheck {
            dir.base
        } else {
            let base = base_at(table, rects, scale, id);
            if !recheck {
                dir.base = base;
                dir.base_scale = scale;
            }
            base
        };
        Spot { base, row, root }
    }

    /// Keep `base` as `id`'s base at `scale`, as its Paint would: for the
    /// recheck's tests, which give it one no climb finds.
    #[cfg(test)]
    pub(crate) fn keep_base_for_test(&mut self, id: NodeId, base: [f32; 2], scale: f32) {
        let dir = self.entry_mut(id).expect("a painting node");
        dir.base = base;
        dir.base_scale = scale;
    }

    /// `id` draws nothing until its next Paint: it holds no records, its
    /// published segment is removed at publish, its kept base is forgotten
    /// so that the next Paint climbs for its spot afresh, and its record and
    /// kept-run chunks return to the store's free lists. Nothing for a node
    /// that paints none.
    pub(crate) fn clear(&mut self, id: NodeId) {
        let keep = planted!(self, EmptyKeepsSegment);
        let Some(dir) = entry_in_mut(&mut self.dir, id) else {
            return;
        };
        dir.base_scale = 0.0;
        dir.empty(id, &mut self.removed, keep);
        let chunk = std::mem::replace(&mut dir.chunk, Chunk::NONE);
        self.store.free(chunk);
        if let Some(kept) = self.kept.get_mut(id.index() as usize) {
            self.store.free(std::mem::replace(kept, Chunk::NONE));
        }
    }

    /// Whether `id` currently holds a store chunk for its records or kept
    /// runs (checked on sleeping nodes by `check_sleep`).
    #[cfg(any(test, debug_assertions))]
    pub(crate) fn has_chunk(&self, id: NodeId) -> bool {
        let index = id.index() as usize;
        self.entry(id).is_some_and(|dir| {
            dir.chunk.is_some() || self.kept.get(index).copied().is_some_and(Chunk::is_some)
        })
    }

    /// Forget `id`'s kept base: it or a non-root above it moved.
    pub(crate) fn forget_base(&mut self, id: NodeId) {
        if let Some(dir) = self.entry_mut(id) {
            dir.base_scale = 0.0;
        }
    }

    /// Whether `id` keeps a base at `scale` that a climb now does not find
    /// (`Phases::recheck_paint`).
    pub(crate) fn kept_base_differs(
        &self,
        id: NodeId,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
    ) -> bool {
        self.entry(id).is_some_and(|dir| {
            dir.origin.is_none()
                && dir.base_scale == scale
                && dir.base != base_at(table, rects, scale, id)
        })
    }

    /// Whether `id` is a segment root whose origin row, after a frame's
    /// publish, does not hold what its layout gives now: still queued,
    /// never written, or written with another value (the sleep tests' check
    /// that a wake leaves no stale row).
    #[cfg(test)]
    pub(crate) fn origin_differs(
        &self,
        id: NodeId,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
    ) -> bool {
        let Some(dir) = self.entry(id) else {
            return false;
        };
        self.origin_local(id, table, rects, scale)
            .is_some_and(|(_, _, value)| {
                dir.origin_queued || !dir.origin_written || dir.origin_value != value
            })
    }

    /// The Paint of `id` when its entry keeps everything its spot needs: a
    /// segment root, or a node whose base is kept at `scale`. `paint`
    /// records into the scratch at that spot, and the records are cut off
    /// against the store ([`Self::finish`]'s work) with the entry read
    /// once, before the call, its place kept across it. `WAKES` picks the
    /// entries it takes: those painting with `NodeFlags::WAKES`, or the
    /// plain ones. Returns `false`, with nothing called, when `id` has no
    /// such entry or keeps no base at `scale`: the caller asks
    /// [`Self::paints_wakes`] on a plain call, or climbs ([`Self::spot`])
    /// and finishes.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn paint_kept<const WAKES: bool>(
        &mut self,
        id: NodeId,
        scale: f32,
        paint: impl FnOnce(Spot, &mut Scratch),
    ) -> bool {
        let takes = if WAKES { Paints::Wakes } else { Paints::Plain };
        let Some(dir) = self.dir.get(id.index() as usize).filter(|dir| {
            dir.generation == id.generation()
                && dir.generation != 0
                && dir.paints == takes
                && (dir.origin.is_some() || dir.base_scale == scale)
        }) else {
            return false;
        };
        #[cfg(test)]
        {
            self.stats.kept += 1;
        }
        let root = dir.origin.is_some();
        paint(
            Spot {
                base: if root { [0.0; 2] } else { dir.base },
                row: dir.root_row,
                root,
            },
            &mut self.scratch,
        );
        let (stored, stored_len, reserve) = (dir.chunk, dir.len, dir.reserve_blocks);
        self.cut_off(id, stored, stored_len, reserve);
        true
    }

    /// Whether `id`'s entry paints with `NodeFlags::WAKES` (its Paint
    /// stores an ask after it).
    pub(crate) fn paints_wakes(&self, id: NodeId) -> bool {
        (self.dir.get(id.index() as usize))
            .is_some_and(|dir| dir.generation == id.generation() && dir.paints == Paints::Wakes)
    }

    /// `id`'s Paint returned: cut its records off against the store, and
    /// queue its segment when they differ. Only a node that declared a
    /// segment is painted, and only a live one (its Paint pass looked it
    /// up in the table), so its entry is read by index, with no second
    /// generation check: a debug build checks. A build without debug
    /// assertions drops the records if the entry ever does not paint.
    pub(crate) fn finish(&mut self, id: NodeId) {
        let Some(dir) = (self.dir.get(id.index() as usize)).filter(|dir| dir.paints != Paints::No)
        else {
            self.scratch.clear();
            return;
        };
        debug_assert_eq!(
            dir.generation,
            id.generation(),
            "{id:?} is finished on another node's entry"
        );
        let (stored, stored_len, reserve) = (dir.chunk, dir.len, dir.reserve_blocks);
        self.cut_off(id, stored, stored_len, reserve);
    }

    /// The scratch's records for `id`, whose entry stores `stored_len`
    /// blocks in `stored` and reserves `reserve`: nothing when they equal
    /// what is stored, else stored and its segment queued.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn cut_off(&mut self, id: NodeId, stored: Chunk, stored_len: u32, reserve: u32) {
        #[cfg(test)]
        {
            self.stats.paints += 1;
        }
        let len = self.scratch.len;
        if len == 0 && stored_len == 0 && !planted!(self, CutoffNeverFires) {
            #[cfg(test)]
            {
                self.stats.equal += 1;
            }
            debug_assert!(self.scratch.open.is_none() && !self.scratch.has_glyphs);
            return;
        }
        if len > reserve {
            self.stats.over_reserve += 1;
        }
        let records = self.scratch.records();
        if !planted!(self, CutoffNeverFires)
            && stored_len == len
            && blocks_equal(self.store.get(stored, stored_len), records)
        {
            #[cfg(test)]
            {
                self.stats.equal += 1;
            }
            self.scratch.clear();
            return;
        }
        let index = id.index() as usize;
        if len == 0 {
            let keep = planted!(self, EmptyKeepsSegment);
            self.dir[index].empty(id, &mut self.removed, keep);
            return;
        }
        let mut chunk = stored;
        if len > chunk.blocks() {
            let need = if chunk.is_some() {
                self.stats.chunk_moves += 1;
                self.store.free(chunk);
                len
            } else {
                // Re-acquiring a chunk after waking restores the node's reserve.
                len.max(reserve)
            };
            chunk = self.alloc(need);
        }
        let has_glyphs = self.scratch.has_glyphs;
        self.store.get_mut(chunk)[..len as usize]
            .copy_from_slice(&self.scratch.blocks[..len as usize]);
        self.scratch.clear();
        let dir = &mut self.dir[index];
        dir.chunk = chunk;
        dir.len = len;
        dir.holds = Holds::written(has_glyphs);
        if !dir.queued {
            dir.queued = true;
            self.queue.push(id);
        }
    }

    /// Current length of the palette mirror (in slots).
    pub(crate) const fn palette_len(&self) -> usize {
        self.palette.len()
    }

    /// Copy the current on-screen palette mirror slots `[first, first + dst.len())`
    /// into `dst` (filling uninitialized slots beyond the mirror with zero
    /// entries). Allocates nothing.
    pub(crate) fn copy_palette_into(&self, first: u16, dst: &mut [PaletteEntry]) {
        let start = usize::from(first);
        let available = self.palette.len().saturating_sub(start).min(dst.len());
        if available > 0 {
            dst[..available].copy_from_slice(&self.palette[start..start + available]);
        }
        if available < dst.len() {
            dst[available..].fill(PaletteEntry::default());
        }
    }

    /// Interpolate `from` -> `to` in linear premultiplied RGBA using
    /// `a + (b - a) * e` (with `e = factor.clamp(0.0, 1.0)`), writing directly
    /// into the palette mirror at `[first, first + from.len())` and marking
    /// that range dirty. Zero scratch buffers, zero copies.
    pub(crate) fn lerp_palette(
        &mut self,
        first: u16,
        from: &[PaletteEntry],
        to: &[PaletteEntry],
        factor: f32,
    ) {
        debug_assert_eq!(from.len(), to.len());
        if from.is_empty() {
            return;
        }
        let start = u32::from(first);
        let end = start + from.len() as u32;
        debug_assert!(end <= 1 << 16);
        if self.palette.len() < end as usize {
            self.palette.resize(end as usize, PaletteEntry::default());
        }
        let e = factor.clamp(0.0, 1.0);
        let dst = &mut self.palette[start as usize..end as usize];
        for ((out, a), b) in dst.iter_mut().zip(from).zip(to) {
            for c in 0..4 {
                out.rgba[c] = a.rgba[c] + (b.rgba[c] - a.rgba[c]) * e;
            }
        }
        self.palette_dirty = Some(match self.palette_dirty {
            Some((lo, hi)) => (lo.min(start), hi.max(end)),
            None => (start, end),
        });
    }

    /// Set palette slots from `first`.
    pub(crate) fn set_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        if usize::from(first) + entries.len() > 1 << 16 {
            return Err(PaletteRangeError {
                first,
                count: entries.len(),
            });
        }
        // Both below 2^17 now.
        let (start, end) = (u32::from(first), u32::from(first) + entries.len() as u32);
        if entries.is_empty() {
            return Ok(());
        }
        let grew = self.palette.len() < end as usize;
        if !grew && palette_equal(&self.palette[start as usize..end as usize], entries) {
            return Ok(());
        }
        if grew {
            self.palette.resize(end as usize, PaletteEntry::default());
        }
        self.palette[start as usize..end as usize].copy_from_slice(entries);
        self.palette_dirty = Some(match self.palette_dirty {
            Some((lo, hi)) => (lo.min(start), hi.max(end)),
            None => (start, end),
        });
        Ok(())
    }

    /// Whether publish has something to send that no lane's work will
    /// queue: a palette write, a removal, or a segment, key or origin row
    /// queued. O(1).
    pub(crate) fn has_pending(&self) -> bool {
        self.palette_dirty.is_some()
            || !self.removed.is_empty()
            || !self.removed_rows.is_empty()
            || !self.queue.is_empty()
            || !self.keys.is_empty()
            || !self.origins.is_empty()
    }

    /// The segments whose key edit waits for publish.
    #[cfg(test)]
    pub(crate) const fn keyed(&self) -> usize {
        self.keys.len()
    }

    /// Whether `id` holds records.
    pub(crate) fn has_records(&self, id: NodeId) -> bool {
        self.entry(id).is_some_and(|dir| dir.len > 0)
    }

    /// What `id`'s last Paint drew of the series range of index `range`: its
    /// widest line, in device pixels (0 for an area with none), and the row
    /// of its plot (one range draws under one). `None`: its stored records
    /// hold no draw that names it. A series draw is a run of its own
    /// ([`Scratch::push_series`]), so each run's first record answers for
    /// it. One walk over the node's runs, for a range that looks too dense.
    /// A band fill, once a verb draws one, also reads the range its record
    /// names as `lower`.
    #[cold]
    #[inline(never)]
    pub(crate) fn drawn_range(&self, id: NodeId, range: u32) -> Option<(f32, u32)> {
        let dir = self.entry(id)?;
        runs(self.store.get(dir.chunk, dir.len))
            .filter(|run| run.kind == KindId::SeriesDraw)
            .filter_map(|run| bytemuck::cast_slice::<Block, SeriesDrawRec>(run.blocks).first())
            .filter(|draw| draw.range == range)
            .map(|draw| (draw.width, draw.row()))
            .reduce(|(widest, _), (width, row)| (widest.max(width), row))
    }

    /// Call `f` for every live node whose stored segment holds glyph records:
    /// used when the window's glyph slot table resets.
    pub(crate) fn for_each_glyph_node(
        &self,
        table: &mut NodeTable,
        mut f: impl FnMut(&mut NodeTable, NodeId),
    ) {
        for (index, dir) in self.dir.iter().enumerate() {
            if dir.generation != 0
                && dir.holds.glyphs()
                && let Some(id) = table.id_at(index as u32)
                && id.generation() == dir.generation
            {
                f(table, id);
            }
        }
    }

    /// Text verb calls in Paint when the window has no text engine.
    pub(crate) const fn textless_paints(&self) -> u64 {
        self.scratch.textless
    }

    /// Write what waits into `delta` (see the module doc); with `full`,
    /// everything the painter holds, and the delta is marked FULL. Returns
    /// whether it looked: false when nothing waited, so it wrote nothing.
    #[inline]
    pub(crate) fn publish(
        &mut self,
        delta: &mut FrameDelta,
        full: bool,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        slots: Option<&mut LocalSlots>,
    ) -> bool {
        let slots_pending = slots.as_deref().is_some_and(LocalSlots::has_pending);
        if !full && scale == self.scale && !self.has_pending() && !slots_pending {
            // Most frames: nothing waits.
            return false;
        }
        self.publish_waiting(delta, full, table, rects, scale, slots);
        true
    }

    /// [`Self::publish`] when something waits: out of line, so the frame
    /// that inlines the check keeps none of this.
    #[inline(never)]
    fn publish_waiting(
        &mut self,
        delta: &mut FrameDelta,
        full: bool,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        slots: Option<&mut LocalSlots>,
    ) {
        if scale != self.scale {
            self.scale = scale;
            // Every segment root's translation is rounded at the scale, a
            // root no Place moved included (one kept unmeasured where it
            // was): each origin row is written again where its value
            // changed.
            for index in 0..self.dir.len() {
                if self.dir[index].origin.is_some()
                    && let Some(id) = table.id_at(index as u32)
                {
                    self.queue_origin(id);
                }
            }
        }
        if full {
            self.publish_full(delta, table, rects, scale, slots);
            return;
        }
        if let Some(slots) = slots {
            slots.publish(delta, false, planted!(self, DropSlotAssign));
        }
        for id in self.removed.drain(..) {
            delta.remove_segment(id);
            self.stats.removals += 1;
        }
        for id in self.removed_rows.drain(..) {
            delta.remove_row(id);
        }
        let mut keys = std::mem::take(&mut self.keys);
        for &id in &keys {
            let Some(dir) = self.entry_mut(id) else {
                continue;
            };
            let edit = std::mem::replace(&mut dir.key_edit, KeyEdit::None);
            let (published, key) = (dir.published, dir.key);
            match edit {
                _ if !published => {}
                KeyEdit::None => {}
                KeyEdit::Kept => {
                    delta.rekey_keeping_order(segment(id), key);
                    self.stats.rekeys += 1;
                }
                KeyEdit::Placed => {
                    delta.set_order_key(segment(id), key);
                    self.stats.order_edits += 1;
                }
            }
        }
        keys.clear();
        self.keys = keys;
        let mut queue = std::mem::take(&mut self.queue);
        for &id in &queue {
            if let Some(dir) = self.entry_mut(id)
                && std::mem::take(&mut dir.queued)
            {
                dir.published = true;
                let dir = *dir;
                self.write(delta, id, &dir);
                self.stats.writes += 1;
            }
        }
        queue.clear();
        self.queue = queue;
        let mut origins = std::mem::take(&mut self.origins);
        for &id in &origins {
            if let Some(dir) = self.entry_mut(id)
                && std::mem::take(&mut dir.origin_queued)
            {
                self.write_origin(delta, id, table, rects, scale);
            }
        }
        origins.clear();
        self.origins = origins;
        if let Some((lo, hi)) = self.palette_dirty.take() {
            delta
                .write_palette(lo as u16, &self.palette[lo as usize..hi as usize])
                .expect("the mirror's slots fit the palette");
        }
    }

    /// A FULL publish: the replay, and the painter's state as if each
    /// write had been sent (every recorded segment published, every origin
    /// row written, nothing queued). Out of line: inlined into the
    /// publish, the kept runs' replay cost the incremental publish
    /// (core/paint_wake_move_all +0.25 % in an `ab compare`).
    #[inline(never)]
    fn publish_full(
        &mut self,
        delta: &mut FrameDelta,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        mut slots: Option<&mut LocalSlots>,
    ) {
        self.stats.fulls += 1;
        self.removed.clear();
        self.removed_rows.clear();
        self.keys.clear();
        self.queue.clear();
        self.origins.clear();
        self.palette_dirty = None;
        if let Some(slots) = slots.as_deref_mut() {
            slots.clear_pending();
        }
        self.replay_keeping(delta, table, rects, scale, slots.as_deref());
        for index in 0..self.dir.len() {
            if self.dir[index].generation == 0 {
                continue;
            }
            let id = table.id_at(index as u32);
            let origin = id.and_then(|id| self.origin_local(id, table, rects, scale));
            let dir = &mut self.dir[index];
            dir.queued = false;
            dir.origin_queued = false;
            dir.key_edit = KeyEdit::None;
            dir.published = dir.paints != Paints::No && dir.len > 0;
            if dir.published && id.is_some() {
                self.stats.writes += 1;
            }
            if let Some((_, _, value)) = origin {
                dir.origin_written = true;
                dir.origin_value = value;
                self.stats.origin_writes += 1;
            }
        }
    }

    /// [`Self::replay`] for a FULL publish, which also keeps the runs of
    /// each recorded chunk whose runs are not kept, for the FULL publishes
    /// after it: a kept chunk is pushed as its records' bytes and its kept
    /// runs, with no walk of its run headers, no work over each record
    /// and no join test ([`Self::write_runs`],
    /// [`SegmentRecorder::push_finished`]). A chunk's runs are the ones its
    /// write pushes ([`Self::keep_runs`]). A chunk keeps them until it is
    /// written ([`Painter::cut_off`], through [`Holds::written`]); a chunk
    /// moved to another class ([`Painter::set_reserve`]) keeps the same
    /// records at the same places, so its runs stay kept.
    ///
    /// A FULL publish may allocate here: the side table grows to a
    /// directory that grew (after mounts), and a chunk whose runs outgrew
    /// its kept runs' chunk takes a larger one, from a new store page when
    /// its class has none free. A FULL with nothing written since the
    /// last, and no mount, allocates nothing.
    fn replay_keeping(
        &mut self,
        delta: &mut FrameDelta,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        slots: Option<&LocalSlots>,
    ) {
        if self.kept.len() < self.dir.len() {
            self.kept.resize(self.dir.len(), Chunk::NONE);
        }
        delta.flags.insert(DeltaFlags::FULL);
        if let Some(slots) = slots {
            slots.replay(delta, planted!(self, DropSlotAssign));
        }
        for index in 0..self.dir.len() {
            if planted!(self, KeptRunsSpoil) && self.dir[index].holds.runs() {
                self.dir[index].holds.0 |= Holds::SPOILED;
            }
            let dir = &self.dir[index];
            if dir.generation == 0 {
                continue;
            }
            let Some(id) = table.id_at(index as u32) else {
                continue;
            };
            if dir.paints != Paints::No && dir.len > 0 {
                if dir.holds.runs() {
                    let kept = self.kept[index];
                    self.write_runs(delta, id, dir, self.store.get(kept, kept.blocks()));
                } else {
                    let dir = *dir;
                    let first = delta.runs().len();
                    self.write(delta, id, &dir);
                    self.keep_runs(index, &dir, &delta.runs()[first..]);
                }
            }
            if let Some((origin, row, _)) = self.origin_local(id, table, rects, scale) {
                delta.write_row(origin, row);
            }
        }
        if !self.palette.is_empty() && !planted!(self, FullSkipsPalette) {
            delta
                .write_palette(0, &self.palette)
                .expect("the mirror's slots fit the palette");
        }
    }

    /// Keep the runs the chunk of `dir`, at `index`, was just pushed as,
    /// `written` (the recorder worked their footprints out over the records
    /// as it copied them), each with where its records lie in the chunk: a
    /// stored run is pushed as one run, or, of records of more than one
    /// row, as a run a row. No two stored runs next to each other share a
    /// kind and a row (the scratch opens a run when the kind, or a given
    /// run's row, changes), so the recorder joins none of them, and
    /// `written` holds one run or more for each stored run, in order.
    /// Staged in the scratch, idle at publish, then copied to the entry's
    /// kept runs' chunk, which grows when the runs outgrew it. Out of line:
    /// it runs only for a chunk a FULL writes with no runs kept, beside the
    /// kept chunks' pushes of the same loop.
    ///
    /// The walk is checked in release builds too (a few compares a stored
    /// run, at a FULL only): kept runs out of step with the chunk would
    /// replay its records misplaced, so a broken step stops here instead.
    /// A stored run holds a record (a caller of
    /// [`Scratch::push_glyph_run`] passes its iterator's length), so each
    /// one keeps a run that steps past its header.
    #[inline(never)]
    fn keep_runs(&mut self, index: usize, dir: &Dir, written: &[Run]) {
        const PUSHED: &str = "a stored run is pushed as one run or a run a row";
        debug_assert!(self.scratch.is_empty(), "the scratch is idle at publish");
        // Two blocks a pushed run, each of which holds one record or more
        // of two blocks or more: a chunk's kept runs fit in the blocks it
        // holds, and the scratch held those when it recorded them, so this
        // grows nothing.
        self.scratch.reserve(dir.len as usize);
        let stage = &mut self.scratch.blocks;
        let mut staged = 0;
        let mut written = written.iter();
        for run in runs(self.store.get(dir.chunk, dir.len)) {
            let per = blocks_of(run.kind) as u32;
            let count = (run.blocks.len() / per as usize) as u32;
            assert!(count > 0, "a stored run holds a record");
            // Its header, and the bounds block of a given run.
            let mut skip = 1 + u32::from(run.given.is_some());
            let mut rows = 0;
            while rows < count {
                let pushed = written.next().expect(PUSHED);
                assert_eq!(pushed.kind, run.kind, "{PUSHED}");
                stage[staged..staged + 2].copy_from_slice(&kept_blocks(pushed, skip, per));
                staged += 2;
                skip = 0;
                rows += pushed.count;
                #[cfg(test)]
                {
                    self.stats.kept_runs += 1;
                }
            }
            assert_eq!(rows, count, "{PUSHED}");
        }
        assert!(written.as_slice().is_empty(), "{PUSHED}");
        let need = staged as u32;
        let mut kept = self.kept[index];
        if need > kept.blocks() {
            self.store.free(kept);
            kept = self.alloc(need);
        }
        if need > 0 {
            self.store.get_mut(kept)[..staged].copy_from_slice(&self.scratch.blocks[..staged]);
        }
        self.kept[index] = kept;
        self.dir[index].holds.0 |= Holds::RUNS;
    }

    /// Everything the painter holds, as a FULL delta: every live glyph slot
    /// assignment, every recorded segment, every origin row from the layout
    /// now and the whole palette. It changes nothing. A FULL publish
    /// replays through [`Self::replay_keeping`], which writes the same and
    /// keeps runs.
    ///
    /// The reference a FULL publish is checked against (the incremental
    /// oracle's replay check, the paint tests): every chunk is written from
    /// its records ([`Self::write`]), never pushed as its kept runs, so a
    /// kept run out of step with its chunk cannot look right on both
    /// sides. In every build: only tests and the benches' first frames
    /// replay, and no timing row runs it.
    pub(crate) fn replay(
        &self,
        delta: &mut FrameDelta,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
        slots: Option<&LocalSlots>,
    ) {
        delta.flags.insert(DeltaFlags::FULL);
        if let Some(slots) = slots {
            slots.replay(delta, planted!(self, DropSlotAssign));
        }
        for (index, dir) in self.dir.iter().enumerate() {
            if dir.generation == 0 {
                continue;
            }
            let Some(id) = table.id_at(index as u32) else {
                continue;
            };
            if dir.paints != Paints::No && dir.len > 0 {
                self.write(delta, id, dir);
            }
            if let Some((origin, row, _)) = self.origin_local(id, table, rects, scale) {
                delta.write_row(origin, row);
            }
        }
        if !self.palette.is_empty() && !planted!(self, FullSkipsPalette) {
            delta
                .write_palette(0, &self.palette)
                .expect("the mirror's slots fit the palette");
        }
    }

    /// Replay `id`'s chunk as a segment write. Inlined into its callers,
    /// the publish's queue, the writes of a chunk whose runs are not kept
    /// ([`Self::replay_keeping`]) and [`Self::replay`]'s every write: with
    /// two callers LLVM kept it out of line, and the publish paid a call a
    /// write (core/paint_tick +0.46 %).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn write(&self, delta: &mut FrameDelta, id: NodeId, dir: &Dir) {
        let drop_bounds = planted!(self, DropGivenBounds);
        let mut recorder = delta.begin_segment(SegmentHeader {
            id: segment(id),
            layer: dir.layer,
            root_row: dir.root_row,
            order_key: dir.key,
            clip_group: 0,
        });
        for mut run in runs(self.store.get(dir.chunk, dir.len)) {
            if drop_bounds && let Some((_, pad, flags)) = run.given {
                run.given = Some(([0.0; 4], pad, flags));
            }
            run.push_into(&mut recorder);
        }
        recorder.finish();
    }

    /// [`Self::write`] for a chunk whose runs are `kept`: each kept run is
    /// pushed as it was, with its records' bytes from the chunk
    /// ([`SegmentRecorder::push_finished`]), walking the kept runs alone:
    /// each one's `skip` steps past the stored run's header (and bounds
    /// block), so no header is read. The kept runs cover the chunk's
    /// blocks ([`Self::keep_runs`] checks its walk, and
    /// [`SegmentRecorder::push_finished`] each run's length). They are the
    /// runs the chunk's write pushed, so a planted `DropGivenBounds` (the
    /// `mutants` feature) reaches the kept runs of the chunks written after
    /// it is planted; a chunk kept before replays its own bounds until it
    /// is written again. A planted `KeptRunsSpoil` reaches the kept runs
    /// alone. Inlined into its caller, [`Self::replay_keeping`]: out
    /// of line, the push of kept footprints it replaced cost a FULL publish
    /// a call a chunk (core/paint_full +0.08 %); not measured apart for
    /// this one.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn write_runs(&self, delta: &mut FrameDelta, id: NodeId, dir: &Dir, kept: &[Block]) {
        const COVER: &str = "a chunk's kept runs cover its records";
        let records = self.store.get(dir.chunk, dir.len);
        let mut recorder = delta.begin_segment(SegmentHeader {
            id: segment(id),
            layer: dir.layer,
            root_row: dir.root_row,
            order_key: dir.key,
            clip_group: 0,
        });
        let mut kept = kept.chunks_exact(2);
        let mut at = if planted!(self, KeptRunsSpoil) && dir.holds.0 & Holds::SPOILED != 0 {
            records.len()
        } else {
            0
        };
        while at < records.len() {
            let (run, skip, blocks) = kept_of(kept.next().expect(COVER));
            at += skip;
            #[cfg(test)]
            self.kept_pushes.set(self.kept_pushes.get() + 1);
            recorder.push_finished(&records[at..at + blocks], run);
            at += blocks;
        }
        debug_assert_eq!(at, records.len(), "{COVER}");
        recorder.finish();
    }

    /// `id`'s origin row, the row it holds from the layout now, and its
    /// value's bits (the translation, or the scale twice for a table
    /// root), when `id` is a segment root.
    fn origin_local(
        &self,
        id: NodeId,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
    ) -> Option<(PropId, RowLocal, [u32; 2])> {
        let origin = self.entry(id)?.origin?;
        let (row, value) = match table.node(id)?.parent() {
            None => (
                RowLocal::new(None, RowKind::Affine).with_affine([
                    [scale, 0.0],
                    [0.0, scale],
                    [0.0, 0.0],
                ]),
                [scale.to_bits(); 2],
            ),
            Some(parent) => {
                let (sum, root) = climb(table, rects, scale, parent);
                let own = rects[id.index() as usize];
                let dx = ((own[0] * scale).round() + sum[0]) / scale;
                let dy = ((own[1] * scale).round() + sum[1]) / scale;
                let above = self
                    .dir
                    .get(root.index() as usize)
                    .filter(|dir| dir.origin.is_some())
                    .map(|dir| dir.descendant_row);
                (
                    RowLocal::new(above, RowKind::Affine).with_translation(dx, dy),
                    [dx.to_bits(), dy.to_bits()],
                )
            }
        };
        Some((origin, row, value))
    }

    /// Write `id`'s origin row when its value changed since the last
    /// write.
    fn write_origin(
        &mut self,
        delta: &mut FrameDelta,
        id: NodeId,
        table: &NodeTable,
        rects: &[[f32; 4]],
        scale: f32,
    ) {
        let Some((origin, row, value)) = self.origin_local(id, table, rects, scale) else {
            return;
        };
        let dir = &mut self.dir[id.index() as usize];
        if dir.origin_written && dir.origin_value == value {
            return;
        }
        dir.origin_written = true;
        dir.origin_value = value;
        delta.write_row(origin, row);
        self.stats.origin_writes += 1;
    }

    /// `id`'s segment as the painter holds it, when it declared one.
    pub(crate) fn stored(&self, id: NodeId) -> Option<StoredSegment> {
        let dir = self.entry(id).filter(|dir| dir.paints != Paints::No)?;
        let (mut records, mut bounds) = (Vec::new(), Vec::new());
        for run in runs(self.store.get(dir.chunk, dir.len)) {
            records.extend(
                run.blocks
                    .chunks(blocks_of(run.kind))
                    .map(|record| (run.kind, bytemuck::cast_slice(record).to_vec())),
            );
            bounds.extend(run.given.map(|(bounds, pad, _)| (bounds, pad)));
        }
        Some(StoredSegment {
            key: dir.key,
            layer: dir.layer,
            root_row: dir.root_row,
            published: dir.published,
            records,
            bounds,
        })
    }

    /// Whether the scratch holds what `id`'s chunk holds (nothing, for a
    /// node with no segment, which the recheck skips); the scratch is
    /// cleared.
    pub(crate) fn recheck(&mut self, id: NodeId) -> bool {
        let equal = match entry_in(&self.dir, id) {
            Some(dir) if dir.paints != Paints::No => {
                let stored = self.store.get(dir.chunk, dir.len);
                let scratch = self.scratch.records();
                stored.len() == scratch.len() && blocks_equal(stored, scratch)
            }
            _ => self.scratch.is_empty(),
        };
        self.scratch.clear();
        equal
    }
}

/// Whether two `Block` slices hold the same bytes (false when their
/// lengths differ).
///
/// Small widget chrome segments (`< 16` blocks) stay inline as a 1-block loop
/// so differing segments exit on their first changed block with zero call
/// overhead. Larger segments (`>= 16` blocks, e.g. chart chunks) dispatch to
/// [`blocks_equal_simd`], keeping `cut_off` small enough to inline cleanly.
#[allow(clippy::inline_always)]
#[inline(always)]
fn blocks_equal(a: &[Block], b: &[Block]) -> bool {
    if a.len() >= 16 {
        return blocks_equal_simd(a, b);
    }
    a == b
}

/// [`blocks_equal`] for larger segments (`>= 16` blocks): four blocks (64
/// bytes) at a time, XORed and ORed lane-wise, with no early exit inside a
/// chunk, so the compiler can keep each chunk in vector registers; no
/// out-of-line `bcmp` call. False when the lengths differ.
///
/// On aarch64 a chunk is two 32-byte loads a side, four `cmeq.4s` and one
/// `umaxv`. A `bcmp` of the same bytes measured slower (`core/paint_equal`
/// +10.6 %, `core/paint_tick` +5.8 % instructions a frame).
#[inline(never)]
fn blocks_equal_simd(a: &[Block], b: &[Block]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut ac = a.chunks_exact(4);
    let mut bc = b.chunks_exact(4);
    for (ax, bx) in (&mut ac).zip(&mut bc) {
        let mut diff = [0_u32; 4];
        for i in 0..4 {
            diff[0] |= ax[i].0[0] ^ bx[i].0[0];
            diff[1] |= ax[i].0[1] ^ bx[i].0[1];
            diff[2] |= ax[i].0[2] ^ bx[i].0[2];
            diff[3] |= ax[i].0[3] ^ bx[i].0[3];
        }
        if (diff[0] | diff[1] | diff[2] | diff[3]) != 0 {
            return false;
        }
    }
    ac.remainder() == bc.remainder()
}

/// Whether two `PaletteEntry` slices hold the same bits (false when their
/// lengths differ).
///
/// An entry has a block's size and alignment, so this is [`blocks_equal`]
/// over the same bytes: a scheme switch's 105 entries take the four-block
/// loop. One entry at a time cost more than the write it skips
/// (`core/palette_equal`: 1,544 instructions a frame, against 1,129 this
/// way and 1,423 for the old copy).
#[inline]
fn palette_equal(a: &[PaletteEntry], b: &[PaletteEntry]) -> bool {
    blocks_equal(bytemuck::cast_slice(a), bytemuck::cast_slice(b))
}

#[cfg(test)]
mod palette_dedup_tests {
    use super::*;
    use kui_records::DeltaCapacity;

    const CAP: DeltaCapacity = DeltaCapacity {
        arena_bytes: 16 << 10,
        segments: 16,
        runs: 16,
        edits: 16,
        ids: 64,
    };

    #[test]
    fn equal_palette_write_emits_empty_incremental_delta_but_full_still_emits() {
        let table = NodeTable::new();
        let mut painter = Painter::new(16, 16);
        let mut delta = FrameDelta::with_capacity(CAP);

        let a = PaletteEntry {
            rgba: [0.25, 0.5, 0.75, 1.0],
        };
        let b = PaletteEntry {
            rgba: [1.0, 0.0, 0.0, 1.0],
        };
        let c = PaletteEntry {
            rgba: [0.0, 1.0, 0.0, 1.0],
        };

        // First write grows palette and emits an incremental write.
        painter.set_palette(0, &[a, b]).expect("initial write");
        assert!(painter.has_pending());
        assert!(painter.publish(&mut delta, false, &table, &[], 1.0, None));
        assert_eq!(delta.palette_writes().len(), 1);
        assert_eq!(delta.palette_entries(&delta.palette_writes()[0]), &[a, b]);
        delta.reset();

        // Redundant equal write (full range and subrange) skips dirtying and emits nothing.
        painter.set_palette(0, &[a, b]).expect("equal full");
        painter.set_palette(1, &[b]).expect("equal subrange");
        assert!(!painter.has_pending());
        assert!(!painter.publish(&mut delta, false, &table, &[], 1.0, None));
        assert!(delta.palette_writes().is_empty());

        // Writing default entries past the current length still marks dirty so the
        // renderer grows its palette buffer.
        painter
            .set_palette(2, &[PaletteEntry::default()])
            .expect("grow with default");
        assert!(painter.has_pending());
        assert!(painter.publish(&mut delta, false, &table, &[], 1.0, None));
        assert_eq!(delta.palette_writes().len(), 1);
        assert_eq!(
            (
                delta.palette_writes()[0].first,
                delta.palette_writes()[0].count
            ),
            (2, 1)
        );
        delta.reset();

        // Repeating that default write at an already-allocated slot skips.
        painter
            .set_palette(2, &[PaletteEntry::default()])
            .expect("equal default");
        assert!(!painter.has_pending());
        assert!(!painter.publish(&mut delta, false, &table, &[], 1.0, None));

        // Unequal write emits normally.
        painter.set_palette(1, &[c]).expect("changed slot");
        assert!(painter.has_pending());
        assert!(painter.publish(&mut delta, false, &table, &[], 1.0, None));
        assert_eq!(delta.palette_writes().len(), 1);
        assert_eq!(delta.palette_entries(&delta.palette_writes()[0]), &[c]);
        delta.reset();

        // Full resync always emits the whole palette even when palette_dirty is None.
        assert!(!painter.has_pending());
        assert!(painter.publish(&mut delta, true, &table, &[], 1.0, None));
        assert_eq!(delta.palette_writes().len(), 1);
        assert_eq!(
            delta.palette_entries(&delta.palette_writes()[0]),
            &[a, c, PaletteEntry::default()]
        );
    }

    #[test]
    fn blocks_equal_matches_exact_bytes_across_small_and_large_segments() {
        // Every length across the inline/out-of-line split and the 4-block
        // chunks' remainders, a bit flipped at every position and lane (so
        // every block of a chunk, not only its first and last).
        for len in (0_usize..=40).chain([63, 64, 65]) {
            let a: Vec<Block> = (0..len)
                .map(|i| Block([i as u32, i as u32 ^ 0x5a5a, 0xdead_beef, !i as u32]))
                .collect();
            let mut b = a.clone();
            assert!(blocks_equal(&a, &b), "len={len} equal");
            assert!(blocks_equal_simd(&a, &b), "len={len} equal (simd)");
            for pos in 0..len {
                for lane in 0..4 {
                    for bit in [0, 31] {
                        b[pos].0[lane] ^= 1 << bit;
                        assert!(
                            !blocks_equal(&a, &b),
                            "len={len} pos={pos} lane={lane} bit={bit} must differ"
                        );
                        assert!(!blocks_equal_simd(&a, &b), "len={len} pos={pos} (simd)");
                        b[pos].0[lane] ^= 1 << bit;
                    }
                }
            }
        }
    }

    #[test]
    fn blocks_equal_is_false_for_unequal_lengths() {
        let long: Vec<Block> = (0..40_u32).map(|i| Block([i; 4])).collect();
        for (la, lb) in [
            (20, 16),
            (16, 20),
            (24, 16),
            (40, 36),
            (17, 3),
            (3, 17),
            (0, 16),
        ] {
            let (a, b) = (&long[..la], &long[..lb]);
            assert!(!blocks_equal(a, b), "{la} against {lb}");
            assert!(!blocks_equal_simd(a, b), "{la} against {lb} (simd)");
        }
    }

    #[test]
    fn palette_equal_sees_one_flipped_bit_in_any_entry_and_lane() {
        for len in [1, 3, 4, 15, 16, 17, 105] {
            let a: Vec<PaletteEntry> = (0..len)
                .map(|i| PaletteEntry {
                    rgba: [i as f32 / 128.0, 0.5, 0.25, 1.0],
                })
                .collect();
            assert!(palette_equal(&a, &a.clone()), "{len}");
            for i in 0..len {
                for lane in 0..4 {
                    let mut b = a.clone();
                    let bits = b[i].rgba[lane].to_bits() ^ 1;
                    b[i].rgba[lane] = f32::from_bits(bits);
                    assert!(!palette_equal(&a, &b), "{len}: entry {i} lane {lane}");
                }
            }
            // -0.0 and 0.0 are equal floats but different bits: still a write.
            let mut zero = a.clone();
            zero[len - 1].rgba[1] = 0.0;
            let mut negative = zero.clone();
            negative[len - 1].rgba[1] = -0.0;
            assert!(!palette_equal(&zero, &negative), "{len}: -0.0");
        }
    }
}
