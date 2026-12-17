//! The frame delta: everything that crosses from the app thread to the
//! drawing thread in one frame.
//!
//! The app thread owns the only CPU copy of every record. At publish it
//! copies the changed segments' runs into a delta's arena; the delta moves
//! through the single-slot mailbox and its pool of shells; the drawing
//! thread copies the arena's bytes into GPU memory and hands the shell
//! back. No `Arc` of records and no draw-order list crosses: order is a
//! sparse `u64` key per segment, and only key edits travel.

use bytemuck::Pod;

use crate::arena::AlignedArena;
use crate::color::PaletteEntry;
use crate::footprint::{AA_PAD_PX, Fold, Footprint, GivenBounds, RunFootprint, union};
use crate::handles::{GLYPH_SLOTS, PropId, RangeId, RowIndex, SegmentId, SlotRef};
use crate::record::{KindId, Record};
use crate::row::RowLocal;
use crate::slots::{GlyphKeyBits, SlotAssign, SlotAssignError};

/// The arena budget of one delta shell. A delta built past it grows (and
/// [`FrameDelta::arena_over_budget`] reports it); the fold's default
/// budget is this too.
pub const ARENA_BUDGET_BYTES: usize = 4 << 20;

/// "None" in the delta's private index.
const NONE: u32 = u32::MAX;

/// The target present time of a delta, in host-clock nanoseconds.
///
/// The time the frame is expected on the glass: on a paced window the
/// pacer's estimate, its target refresh plus the display's floor. The
/// drawing thread reads no clock; animation curves are sampled here.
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
    /// A full delta (the answer to a RESYNC or an overflow): the drawing
    /// thread drops every segment and row it holds, and its slot table,
    /// and rebuilds from this delta alone. Every FULL delta writes the
    /// whole live palette and assigns every live glyph slot, so nothing
    /// from before it is needed.
    pub const FULL: Self = Self(1 << 0);
    /// The delta writes the palette.
    pub const PALETTE: Self = Self(1 << 1);
    /// The row ids were renumbered (a structural frame).
    pub const ROWS_RENUMBERED: Self = Self(1 << 2);
    /// Folding would have passed the accumulated delta's arena budget or a
    /// pooled capacity, so its changes were dropped. The protocol:
    /// - an overflowed delta carries riders only;
    /// - the drawing thread applies its riders, draws and presents no new
    ///   content from it (it keeps its last picture), counts the frame and
    ///   requests a RESYNC through its back-channel;
    /// - the app thread, told by every fold into the delta
    ///   ([`crate::FoldReport::overflowed`]), makes its next publication a
    ///   [`DeltaFlags::FULL`] delta, which writes the whole palette and
    ///   assigns every live glyph slot like every FULL delta. Absorbing it
    ///   clears this flag.
    pub const OVERFLOWED: Self = Self(1 << 3);
    /// The window's whole slot table is dropped before this delta's slot
    /// assignments apply, so every slot draws nothing until it is assigned
    /// again. [`FrameDelta::reset_slots`] sets it and drops the assignments
    /// made before it. A FULL delta drops the table whether or not this is
    /// set ([`DeltaFlags::resets_slots`]).
    pub const SLOTS_RESET: Self = Self(1 << 4);

    /// Whether every flag of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Set the flags of `other`.
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear the flags of `other`.
    pub const fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// The raw bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether the drawing thread drops the slot table before the delta's
    /// assignments: [`DeltaFlags::FULL`] or [`DeltaFlags::SLOTS_RESET`].
    pub const fn resets_slots(self) -> bool {
        self.0 & (Self::FULL.0 | Self::SLOTS_RESET.0) != 0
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
    /// The row the segment's order and clip group hang from: the node's
    /// own row. Each run names the row its records are drawn with.
    pub root_row: RowIndex,
    /// Its painter's order across segments: lower draws first.
    pub order_key: u64,
    /// Its clip group.
    pub clip_group: u32,
}

/// One segment's new contents: its runs and order key. Its footprint is
/// its runs' footprints; a segment with no runs has none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentWrite {
    /// Painter's order across segments: lower draws first.
    pub order_key: u64,
    /// The segment.
    pub id: SegmentId,
    /// The row the segment's order and clip group hang from.
    pub root_row: RowIndex,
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

/// A run: consecutive records of one kind and one row inside a segment,
/// with the footprint paint computed as it wrote them.
///
/// The run's footprint is `bounds`, transformed by `row`'s world affine,
/// grown by `pad` device pixels. Every record of the run names `row`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run {
    /// The union of the records' local boxes, x0, y0, x1, y1 in `row`'s
    /// local units.
    pub bounds: [f32; 4],
    /// Where the records start in the delta's arena (a multiple of 16).
    pub offset: u32,
    /// How many records.
    pub count: u32,
    /// The resolved-row index every record of the run is drawn with.
    pub row: u32,
    /// How far past the transformed `bounds` the records draw, in device
    /// pixels: the largest pixel-fixed reach plus 1 px of anti-aliasing.
    pub pad: f32,
    /// Their kind.
    pub kind: KindId,
    /// What every record of the run has in common ([`Run::SNAPPED_PLAIN`],
    /// [`Run::WIDE`], [`Run::SLIM`], [`Run::SERIES_LINE`],
    /// [`Run::SERIES_AREA`], [`Run::NO_INSET`]), set by the recorder from the
    /// records it copies, so the drawing thread never reads them. A run that
    /// extends another keeps the bits both have. The renderer trusts them: a
    /// run built by hand leaves them 0 unless every one of its records has
    /// the bit.
    pub flags: u8,
}

impl Run {
    /// Every record is a plain quad (variant 0, no radii, a fill and an
    /// inset border at most) with [`crate::flags::SNAP`] set. Under a row
    /// of whole quarter turns such a quad's pixels lie inside its rect with
    /// each corner snapped to whole device pixels, so two of them on one
    /// row that share only an edge share no pixel.
    pub const SNAPPED_PLAIN: u8 = 1 << 0;
    /// With [`Run::SNAPPED_PLAIN`]: every record's rect spans at least
    /// [`Run::WIDE_SPAN`] local units on each axis, so a run of several
    /// records holds no hairline (a snapped quad under a device pixel
    /// across keeps the pixel its centre lies in, which can lie outside
    /// the run's snapped box).
    pub const WIDE: u8 = 1 << 1;
    /// The span, in local units, every record of a [`Run::WIDE`] run has on
    /// each axis.
    pub const WIDE_SPAN: f32 = 2.0;
    /// Every record draws with its kind's slim pipeline.
    ///
    /// - A quad run: every record is a quad that the renderer's slim quad
    ///   pipeline draws, a variant-0 rect without
    ///   [`QUAD_GRADIENT`](crate::flags::QUAD_GRADIENT) (a flat fill, with
    ///   a border or none) or an outer shadow without it. Inset shadows,
    ///   gradients and the reserved variant 3 are full
    ///   ([`QUAD_FULL`](crate::flags::QUAD_FULL)). The recorder sets it
    ///   from the records.
    /// - A glyph run: no glyph comes from a colour face, so every slot it
    ///   shows is coverage and the plain glyph pipeline draws it. The
    ///   recorder takes it from the caller
    ///   ([`SegmentRecorder::push_with_bounds_flagged`]): only the text
    ///   engine knows a glyph's face. A slim glyph run that shows an RGBA
    ///   slot anyway draws a blank glyph there, never garbage.
    ///
    /// A run without the flag is drawn by its kind's full pipeline (for
    /// glyphs, the colour pipeline), which draws every record, so a
    /// hand-built run that leaves it 0 is drawn right.
    pub const SLIM: u8 = 1 << 2;
    /// A series-draw run: every record is a line
    /// ([`SeriesDrawRec::run_class`](crate::SeriesDrawRec::run_class)),
    /// which the renderer draws with its line pipeline.
    pub const SERIES_LINE: u8 = 1 << 3;
    /// A series-draw run: every record is an area with no line on top,
    /// which the renderer draws with its area pipeline.
    ///
    /// A series run with neither bit (or both) is drawn by the pipeline of
    /// an area with a line on top, which draws every record by its own
    /// flags, so a hand-built run that leaves them 0 is drawn right.
    pub const SERIES_AREA: u8 = 1 << 4;
    /// A quad run: no record is an inset shadow (nor the reserved variant
    /// 3, which draws nothing). The recorder sets it from the records.
    ///
    /// The renderer draws a full quad draw that holds an inset shadow with
    /// a 10-vertex strip per record, so an inset's untouched interior gets
    /// no fragments; a draw of runs that all have the bit keeps the
    /// 4-vertex strip and pays none of that strip's vertex work. Either
    /// strip gives the same pixels, so a hand-built run that leaves it 0
    /// is drawn right.
    pub const NO_INSET: u8 = 1 << 5;
    /// The bits that choose a series run's pipeline index.
    pub const SERIES_PIPE: u8 = Self::SERIES_LINE | Self::SERIES_AREA;
    /// The bits a run of given bounds carries from its caller
    /// ([`SegmentRecorder::push_with_bounds_flagged`]).
    pub const GIVEN: u8 = Self::SLIM | Self::SERIES_PIPE;

    /// The run's length in bytes.
    pub const fn byte_len(&self) -> usize {
        self.count as usize * self.kind.record_size()
    }
}

/// A new order key for a segment that is not re-recorded: an order edit
/// ([`FrameDelta::set_order_key`]) or a rekey that keeps the order
/// ([`FrameDelta::rekey_keeping_order`]).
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

/// A series range's whole write: its points, the base's y and the plot row
/// they are drawn under.
///
/// A point is x and y as `f32`, after the plot's base is taken off. The
/// points are at `offset` in the arena, `count` of them, in the space of
/// `room` points that the write found there: a later write of the same
/// range in this delta (or in a fold) reuses that space when it fits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeWrite {
    /// The range.
    pub id: RangeId,
    /// The plot row: its clip box is the plot's box, and its affine maps
    /// the points to the screen.
    pub plot: PropId,
    /// The plot base's y, in data units, which the shader takes off a
    /// baseline and a gradient's positions.
    pub base_y: f32,
    /// How many points.
    pub count: u32,
    /// Where the points start in the arena (a multiple of 16).
    pub offset: u32,
    /// How many points the space at `offset` holds.
    room: u32,
    /// Whether the range's node draws in the overlay band, so the write
    /// marks the band to be drawn again.
    pub in_band: bool,
}

impl RangeWrite {
    /// The bytes of `count` points.
    pub const fn bytes(&self) -> usize {
        self.count as usize * size_of::<[f32; 2]>()
    }
}

/// The most points one series range holds: the drawing thread's points
/// slab at its largest (128 MiB of points).
pub const RANGE_MAX_POINTS: u32 = 1 << 24;

/// The points of a whole range write past [`RANGE_MAX_POINTS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeTooLong {
    /// How many points were given.
    pub count: usize,
}

impl std::fmt::Display for RangeTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a range of {} points passes {RANGE_MAX_POINTS}",
            self.count
        )
    }
}

impl std::error::Error for RangeTooLong {}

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

/// How much a modal pop-up dims what is under it ([`FrameDelta::set_base_dim`]).
///
/// The composite draws the retained picture and the clear colour at
/// `1 - amount` of their colour, and so does every overlay-band item
/// before the modal's first segment; the modal and what the band draws
/// after it are not dimmed. A renderer keeps the last value it was given,
/// across FULL deltas too.
///
/// The writer's duties: send it only when it changes (a rider makes a
/// delta non-empty, so a resting sheet that sends it each frame costs a
/// frame each frame); send it again whenever the modal root's first
/// segment changes, and its end (0) or the next modal in the delta that
/// removes that segment (until then the band under it is drawn undimmed
/// while the base stays dim); send it again with a FULL delta whose table
/// it points into; and count the frame that carries it as a shown change
/// (it changes the picture even when nothing else in the delta does).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BaseDim {
    /// From 0 (no dim) to 1 (black), in linear light: the colour is
    /// multiplied as the renderer blends (an sRGB target blends linear
    /// values), so 0.4 takes a mid grey from 50 % to about 39 % in sRGB
    /// terms, where a 40 % black scrim blended in gamma space gives 30 %.
    pub amount: f32,
    /// The topmost modal root's first segment in the overlay band (it may
    /// hold no runs). With none, or one the band does not hold live (this
    /// occupant of its index), no band item is dimmed.
    pub modal: Option<SegmentId>,
}

/// One-shot requests riding a delta.
///
/// The drawing thread applies them before it draws. Folding never loses
/// one: the newer delta's own request wins, and a field it leaves empty
/// keeps the accumulated one's.
///
/// There is no present-mode request: every present waits for the
/// vertical blank, on every display, so no mode is ever switched to.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Riders {
    /// A resize.
    pub geometry: Option<SurfaceGeometry>,
    /// A new modal dim.
    pub base_dim: Option<BaseDim>,
}

impl Riders {
    /// Take the requests of a newer delta, keeping these where it has
    /// none.
    pub fn absorb_newer(&mut self, newer: &Self) {
        self.geometry = newer.geometry.or(self.geometry);
        self.base_dim = newer.base_dim.or(self.base_dim);
    }
}

/// The capacities a delta shell starts with.
///
/// The slot assignment list is not here: every shell
/// [`FrameDelta::with_capacity`] makes holds [`GLYPH_SLOTS`] assignments,
/// one per glyph slot, which is the most a delta can carry (each index at
/// most once). So a FULL delta's whole map never grows a list or
/// overflows a fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeltaCapacity {
    /// Arena bytes.
    pub arena_bytes: usize,
    /// Segment writes.
    pub segments: usize,
    /// Runs. An accumulated delta keeps superseded runs as garbage, so
    /// this bounds how many it holds before the vector grows.
    pub runs: usize,
    /// Removals, order edits, row writes, palette writes, range writes and
    /// range frees, each. The range lists take theirs on the shell's first
    /// range write or free, so a window with no chart reserves none.
    pub edits: usize,
    /// The largest segment, row or range index expected, plus one: the
    /// private index's length (its range part taken with the range lists),
    /// and the rekey list's, since an index has at most one rekey.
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
///
/// Its memory is proportional to the largest index the delta has seen
/// (20 bytes per segment index, 8 per row index), which the 24-bit index
/// limit of the handles bounds.
#[derive(Debug)]
struct Index {
    epoch: u32,
    segments: Vec<SegmentSlot>,
    props: Vec<PropSlot>,
    /// Range indexes' entries: a write and a free, as a row's.
    ranges: Vec<PropSlot>,
    /// One past the largest segment index entered since the reset.
    segment_bound: usize,
    /// One past the largest row index entered since the reset.
    prop_bound: usize,
    /// One past the largest range index entered since the reset.
    range_bound: usize,
}

/// A segment index's entries in one delta. Each is a position in its
/// list, or `NONE`; an index has at most one of each, and never both an
/// order edit and a rekey.
#[derive(Debug, Clone, Copy)]
struct SegmentSlot {
    epoch: u32,
    write: u32,
    remove: u32,
    order: u32,
    rekey: u32,
}

#[derive(Debug, Clone, Copy)]
struct PropSlot {
    epoch: u32,
    write: u32,
    remove: u32,
}

/// Stamped with epoch 0, which a live index never has.
const STALE_SEGMENT: SegmentSlot = SegmentSlot {
    epoch: 0,
    write: NONE,
    remove: NONE,
    order: NONE,
    rekey: NONE,
};

const STALE_PROP: PropSlot = PropSlot {
    epoch: 0,
    write: NONE,
    remove: NONE,
};

impl Index {
    fn new(ids: usize) -> Self {
        Self {
            epoch: 1,
            segments: Vec::with_capacity(ids),
            props: Vec::with_capacity(ids),
            // Taken with the range lists, on the first range write or free.
            ranges: Vec::new(),
            segment_bound: 0,
            prop_bound: 0,
            range_bound: 0,
        }
    }

    fn range(&self, index: u32) -> PropSlot {
        match self.ranges.get(index as usize) {
            Some(slot) if slot.epoch == self.epoch => *slot,
            _ => STALE_PROP,
        }
    }

    fn range_mut(&mut self, index: u32) -> &mut PropSlot {
        let i = index as usize;
        self.range_bound = self.range_bound.max(i + 1);
        if i >= self.ranges.len() {
            self.ranges.resize(i + 1, STALE_PROP);
        }
        let slot = &mut self.ranges[i];
        if slot.epoch != self.epoch {
            *slot = PropSlot {
                epoch: self.epoch,
                ..STALE_PROP
            };
        }
        slot
    }

    fn segment(&self, index: u32) -> SegmentSlot {
        match self.segments.get(index as usize) {
            Some(slot) if slot.epoch == self.epoch => *slot,
            _ => STALE_SEGMENT,
        }
    }

    fn segment_mut(&mut self, index: u32) -> &mut SegmentSlot {
        let i = index as usize;
        self.segment_bound = self.segment_bound.max(i + 1);
        if i >= self.segments.len() {
            self.segments.resize(i + 1, STALE_SEGMENT);
        }
        let slot = &mut self.segments[i];
        if slot.epoch != self.epoch {
            *slot = SegmentSlot {
                epoch: self.epoch,
                ..STALE_SEGMENT
            };
        }
        slot
    }

    fn prop(&self, index: u32) -> PropSlot {
        match self.props.get(index as usize) {
            Some(slot) if slot.epoch == self.epoch => *slot,
            _ => STALE_PROP,
        }
    }

    fn prop_mut(&mut self, index: u32) -> &mut PropSlot {
        let i = index as usize;
        self.prop_bound = self.prop_bound.max(i + 1);
        if i >= self.props.len() {
            self.props.resize(i + 1, STALE_PROP);
        }
        let slot = &mut self.props[i];
        if slot.epoch != self.epoch {
            *slot = PropSlot {
                epoch: self.epoch,
                ..STALE_PROP
            };
        }
        slot
    }

    /// Whether entering every index `other` entered needs no growth.
    fn holds(&self, other: &Self) -> bool {
        other.segment_bound <= self.segments.capacity()
            && other.prop_bound <= self.props.capacity()
            && other.range_bound <= self.ranges.capacity()
    }

    #[inline]
    fn reset(&mut self) {
        self.segment_bound = 0;
        self.prop_bound = 0;
        self.range_bound = 0;
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.restamp();
        }
    }

    /// Once every 2^32 resets: stale stamps could match again. Out of
    /// line, so the per-frame reset stays small enough to inline.
    #[cold]
    #[inline(never)]
    fn restamp(&mut self) {
        self.segments.fill(STALE_SEGMENT);
        self.props.fill(STALE_PROP);
        self.ranges.fill(STALE_PROP);
        self.epoch = 1;
    }
}

/// The slot assignment list's lookup by slot index, so a later assignment
/// of the same index replaces the earlier one in place. It has its own
/// epoch, so a slot reset is O(1) and leaves the segment and row index
/// alone. Once it is used it covers every glyph slot: 8 bytes each.
#[derive(Debug)]
struct SlotIndex {
    epoch: u32,
    positions: Vec<SlotPosition>,
}

/// Where a slot index's assignment is in the list, or `NONE`.
#[derive(Debug, Clone, Copy)]
struct SlotPosition {
    epoch: u32,
    at: u32,
}

/// Stamped with epoch 0, which a live slot index never has.
const STALE_POSITION: SlotPosition = SlotPosition { epoch: 0, at: NONE };

impl SlotIndex {
    /// An index with room for every glyph slot if `reserve`, else none.
    fn new(reserve: bool) -> Self {
        let mut positions = Vec::new();
        if reserve {
            positions.resize(GLYPH_SLOTS as usize, STALE_POSITION);
        }
        Self {
            epoch: 1,
            positions,
        }
    }

    fn get(&self, index: u32) -> u32 {
        match self.positions.get(index as usize) {
            Some(position) if position.epoch == self.epoch => position.at,
            _ => NONE,
        }
    }

    fn set(&mut self, index: u32, at: u32) {
        if self.positions.len() < GLYPH_SLOTS as usize {
            self.positions.resize(GLYPH_SLOTS as usize, STALE_POSITION);
        }
        self.positions[index as usize] = SlotPosition {
            epoch: self.epoch,
            at,
        };
    }

    /// Whether every glyph slot can be entered without growth.
    fn holds_every_slot(&self) -> bool {
        self.positions.len() >= GLYPH_SLOTS as usize
    }

    #[inline]
    fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.restamp();
        }
    }

    /// Once every 2^32 resets: stale stamps could match again. Out of
    /// line, as [`Index::restamp`].
    #[cold]
    #[inline(never)]
    fn restamp(&mut self) {
        self.positions.fill(STALE_POSITION);
        self.epoch = 1;
    }
}

/// Everything that crosses from the app thread to the drawing thread in
/// one frame, with its pooled byte arena.
///
/// **Apply order.** The drawing thread applies a delta's parts in this
/// order. If [`DeltaFlags::OVERFLOWED`] is set, it applies only the
/// riders, requests a RESYNC and stops (the flag's doc has the protocol).
/// If [`DeltaFlags::FULL`] is set, it first drops every segment, every
/// row, every range and its slot table (the delta writes the whole palette,
/// writes every live range whole and assigns every live glyph slot). Then:
/// 1. rekeys that keep the order: each applies only if the live
///    generation equals its own. No rekey survives in a delta beside a
///    removal that covers it, so rekeys and removals write the same keys
///    in either order; rekeys go first so that a segment rekeyed and then
///    re-recorded in one delta reaches its write with the key the write
///    carries. The drawing thread checks that they keep the order once
///    the rest of the delta is in;
/// 2. removals: a removal of (index, g) removes whatever is live at that
///    index with a generation not newer than g;
/// 3. segment writes: a write replaces whatever is live at its index;
/// 4. order edits: each applies only if the live generation equals its
///    own;
/// 5. row removals (each removes whatever is live at its index with a
///    generation not newer than its own), then local row writes (each
///    applies unless a newer generation or a removal of the same generation
///    is already at that index);
/// 6. palette writes, in list order;
/// 7. slot assignments: if [`DeltaFlags::SLOTS_RESET`] is set, the whole
///    slot table is dropped first; then each assignment sets its slot
///    (each index at most once);
/// 8. range frees (each frees whatever is live at its index with a
///    generation not newer than its own), then range writes (each applies
///    unless a newer generation or a free of the same generation is
///    already at that index), as rows do. A write replaces the range's
///    points whole.
///
/// Building a delta by a sequence of calls means the same as applying
/// those calls one by one in that order, and so does
/// [`FrameDelta::absorb_newer`]. That holds for the app's own use of its
/// id spaces: a generation is never reused, and an index is rewritten only
/// with its live generation or a newer one.
///
/// **Reuse.** [`FrameDelta::reset`] keeps every capacity; a reset delta
/// refilled with the same shape allocates nothing.
#[derive(Debug)]
pub struct FrameDelta {
    /// The window's publication sequence; the newest delta has the highest.
    pub seq: u64,
    /// The time this frame is expected on the glass ([`PresentTime`]).
    pub target: PresentTime,
    /// Whole-delta flags. Writing the palette sets
    /// [`DeltaFlags::PALETTE`], and [`FrameDelta::reset_slots`] sets
    /// [`DeltaFlags::SLOTS_RESET`]; add flags with
    /// [`DeltaFlags::insert`], as assigning the field drops those.
    pub flags: DeltaFlags,
    /// One-shot requests.
    pub riders: Riders,
    pub(crate) bytes: AlignedArena,
    pub(crate) segments: Vec<SegmentWrite>,
    pub(crate) runs: Vec<Run>,
    pub(crate) removed: Vec<SegmentId>,
    pub(crate) order: Vec<OrderEdit>,
    pub(crate) rekeys: Vec<OrderEdit>,
    pub(crate) rows: Vec<RowWrite>,
    pub(crate) removed_rows: Vec<PropId>,
    pub(crate) palette: Vec<PaletteWrite>,
    pub(crate) ranges: Vec<RangeWrite>,
    pub(crate) freed_ranges: Vec<RangeId>,
    pub(crate) slots: Vec<SlotAssign>,
    index: Index,
    slot_index: SlotIndex,
    /// The range lists' room (range writes and frees, and range indexes)
    /// the shell takes on its first range write or free.
    range_room: RangeRoom,
}

/// The room a shell's range lists take when it first writes or frees a
/// range ([`DeltaCapacity::edits`] and [`DeltaCapacity::ids`]).
#[derive(Debug, Clone, Copy, Default)]
struct RangeRoom {
    edits: usize,
    ids: usize,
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

/// Records given as one run that name more than one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MixedRows {
    /// The first record's row.
    pub first: u32,
    /// The first other row found.
    pub other: u32,
}

impl std::fmt::Display for MixedRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "records of one run name rows {} and {}",
            self.first, self.other
        )
    }
}

impl std::error::Error for MixedRows {}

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
            order: Vec::new(),
            rekeys: Vec::new(),
            rows: Vec::new(),
            removed_rows: Vec::new(),
            palette: Vec::new(),
            ranges: Vec::new(),
            freed_ranges: Vec::new(),
            slots: Vec::new(),
            index: Index::new(0),
            slot_index: SlotIndex::new(false),
            range_room: RangeRoom::default(),
        }
    }

    /// An empty delta with room for `capacity`, and for an assignment of
    /// every glyph slot ([`GLYPH_SLOTS`]). The range lists take their room
    /// on the first range write or free: a window with no chart reserves
    /// none.
    pub fn with_capacity(capacity: DeltaCapacity) -> Self {
        Self {
            bytes: AlignedArena::with_capacity(capacity.arena_bytes),
            segments: Vec::with_capacity(capacity.segments),
            runs: Vec::with_capacity(capacity.runs),
            removed: Vec::with_capacity(capacity.edits),
            order: Vec::with_capacity(capacity.edits),
            rekeys: Vec::with_capacity(capacity.ids),
            rows: Vec::with_capacity(capacity.edits),
            removed_rows: Vec::with_capacity(capacity.edits),
            palette: Vec::with_capacity(capacity.edits),
            slots: Vec::with_capacity(GLYPH_SLOTS as usize),
            index: Index::new(capacity.ids),
            slot_index: SlotIndex::new(true),
            range_room: RangeRoom {
                edits: capacity.edits,
                ids: capacity.ids,
            },
            ..Self::new()
        }
    }

    /// Empty the delta for reuse, keeping every capacity. Inline: an app
    /// resets a delta every frame, and the reset is a handful of stores.
    #[inline]
    pub fn reset(&mut self) {
        self.seq = 0;
        self.target = PresentTime::default();
        self.flags = DeltaFlags::EMPTY;
        self.riders = Riders::default();
        self.clear_changes();
        self.palette.clear();
        self.bytes.clear();
    }

    /// Drop every segment, run, removal, order edit, rekey, row, range
    /// write and free, and slot assignment, keeping the palette writes and
    /// the arena.
    #[inline]
    pub(crate) fn clear_changes(&mut self) {
        self.segments.clear();
        self.runs.clear();
        self.removed.clear();
        self.order.clear();
        self.rekeys.clear();
        self.rows.clear();
        self.removed_rows.clear();
        if self.has_range_changes() {
            self.ranges.clear();
            self.freed_ranges.clear();
        }
        self.index.reset();
        self.clear_slots();
    }

    /// Take the range lists' room ([`DeltaCapacity::edits`] and
    /// [`DeltaCapacity::ids`]) if this shell has not yet; after that, a
    /// no-op. The first range write or free takes it. A window with live
    /// ranges also takes it on every delta it builds, so a shell it built
    /// on a frame that wrote no range still has room to fold a newer
    /// delta's: a fold never grows a list, and a shell with no range room
    /// overflows a fold that carries range changes.
    #[inline]
    pub fn take_range_room(&mut self) {
        // The first call reserves both lists: one compare covers both.
        if self.ranges.capacity() == 0 {
            self.reserve_range_room();
        }
    }

    #[cold]
    fn reserve_range_room(&mut self) {
        let RangeRoom { edits, ids } = self.range_room;
        self.ranges.reserve_exact(edits);
        self.freed_ranges.reserve_exact(edits);
        self.index.ranges.reserve_exact(ids);
    }

    /// Drop every slot assignment.
    #[inline]
    pub(crate) fn clear_slots(&mut self) {
        self.slots.clear();
        self.slot_index.reset();
    }

    /// Begin writing a segment's new contents. Push its runs on the
    /// recorder, then [`SegmentRecorder::finish`] it. A write replaces an
    /// earlier write of the same index in this delta, and an earlier order
    /// edit of it. It keeps an earlier rekey of it, which is applied
    /// before the write: a segment rekeyed and then re-recorded with the
    /// same key reaches the drawing thread as a rewrite in place, not a
    /// move.
    pub fn begin_segment(&mut self, header: SegmentHeader) -> SegmentRecorder<'_> {
        SegmentRecorder {
            run_start: self.runs.len() as u32,
            byte_start: self.bytes.len(),
            delta: self,
            header,
            finished: false,
        }
    }

    /// Remove whatever is live at `id`'s index with a generation not newer
    /// than `id`'s. Drops this delta's write, order edit and rekey of the
    /// index when their generation is not newer either; an index keeps one
    /// removal, of the newest generation asked for.
    pub fn remove_segment(&mut self, id: SegmentId) {
        let slot = self.index.segment(id.index());
        if slot.write != NONE
            && self.segments[slot.write as usize].id.generation() <= id.generation()
        {
            self.drop_write(slot.write);
        }
        if slot.order != NONE && self.order[slot.order as usize].id.generation() <= id.generation()
        {
            self.drop_order_edit(slot.order);
        }
        if slot.rekey != NONE && self.rekeys[slot.rekey as usize].id.generation() <= id.generation()
        {
            self.drop_rekey(slot.rekey);
        }
        if slot.remove == NONE {
            let at = self.removed.len() as u32;
            self.removed.push(id);
            self.index.segment_mut(id.index()).remove = at;
        } else {
            let pending = &mut self.removed[slot.remove as usize];
            if pending.generation() < id.generation() {
                *pending = id;
            }
        }
    }

    /// Give a segment that is not re-recorded a new order key. A write of
    /// the same id in this delta takes the key in place. An edit that can
    /// match nothing live is dropped: one of another generation than this
    /// delta's write, or of a generation this delta removes. It replaces a
    /// rekey of the index, unless that rekey's generation is newer, with a
    /// write of the same id or without one.
    pub fn set_order_key(&mut self, id: SegmentId, key: u64) {
        let slot = self.index.segment(id.index());
        if slot.write != NONE {
            let write = &mut self.segments[slot.write as usize];
            if write.id == id {
                write.order_key = key;
                // The write moves the segment to `key`: a rekey left
                // beside it would set a key the write then moves away
                // from, and make a write back at the live key a move.
                if slot.rekey != NONE
                    && self.rekeys[slot.rekey as usize].id.generation() <= id.generation()
                {
                    self.drop_rekey(slot.rekey);
                }
            }
            return;
        }
        if slot.remove != NONE && id.generation() <= self.removed[slot.remove as usize].generation()
        {
            // The removal took every generation up to its own.
            return;
        }
        if slot.rekey != NONE {
            if self.rekeys[slot.rekey as usize].id.generation() > id.generation() {
                // This edit names a segment the rekeyed one replaced.
                return;
            }
            self.drop_rekey(slot.rekey);
        }
        if slot.order != NONE {
            // Of two edits of one index, only the later generation's can
            // match the live occupant: the earlier one names a segment
            // already replaced.
            let pending = &mut self.order[slot.order as usize];
            if pending.id.generation() <= id.generation() {
                *pending = OrderEdit { id, key };
            }
        } else {
            let at = self.order.len() as u32;
            self.order.push(OrderEdit { id, key });
            self.index.segment_mut(id.index()).order = at;
        }
    }

    /// Give a segment that is not re-recorded a new order key that keeps
    /// its place in painter's order: once every rekey of this delta is
    /// applied, the live segments sort as they did before. A respread of
    /// draw-order labels gives such keys, often for many unmoved segments
    /// at once, so rekeys have their own list, sized by
    /// [`DeltaCapacity::ids`] rather than by the edit lists.
    ///
    /// The drawing thread writes the keys and nothing else: it sorts
    /// nothing, lays out nothing again and damages nothing. It checks the
    /// promise against its sorted order, and a delta whose rekeys break it
    /// has them applied as order edits.
    ///
    /// A write of the same id in this delta takes the key in place, as
    /// with [`Self::set_order_key`], and the rekey is kept beside it: the
    /// rekey applies first, so the write is a rewrite in place when the key
    /// keeps the order. A write after a rekey keeps the rekey too. An
    /// order edit of the same id takes the key instead: the segment moves
    /// in that delta anyway. A rekey that can match nothing live is
    /// dropped.
    pub fn rekey_keeping_order(&mut self, id: SegmentId, key: u64) {
        let slot = self.index.segment(id.index());
        if slot.write != NONE {
            let write = &mut self.segments[slot.write as usize];
            if write.id != id {
                return;
            }
            write.order_key = key;
        }
        if slot.remove != NONE && id.generation() <= self.removed[slot.remove as usize].generation()
        {
            return;
        }
        if slot.order != NONE {
            let pending = self.order[slot.order as usize];
            if pending.id.generation() == id.generation() {
                self.order[slot.order as usize].key = key;
                return;
            }
            if pending.id.generation() > id.generation() {
                return;
            }
            // The edit names a segment this one replaced.
            self.drop_order_edit(slot.order);
        }
        if slot.rekey != NONE {
            let pending = &mut self.rekeys[slot.rekey as usize];
            if pending.id.generation() <= id.generation() {
                *pending = OrderEdit { id, key };
            }
        } else {
            let at = self.rekeys.len() as u32;
            self.rekeys.push(OrderEdit { id, key });
            self.index.segment_mut(id.index()).rekey = at;
        }
    }

    /// Write a local property row. Replaces an earlier write of the same
    /// index in this delta unless that write carries a newer generation, and
    /// drops an earlier removal of a strictly older generation. A stale write
    /// (generation older than this delta's write, or not newer than this
    /// delta's removal) is ignored.
    pub fn write_row(&mut self, id: PropId, row: RowLocal) {
        let slot = self.index.prop(id.index());
        if slot.write != NONE && self.rows[slot.write as usize].id.generation() > id.generation() {
            return;
        }
        if slot.remove != NONE {
            if self.removed_rows[slot.remove as usize].generation() >= id.generation() {
                return;
            }
            self.drop_row_remove(slot.remove);
        }
        if slot.write != NONE {
            self.rows[slot.write as usize] = RowWrite { id, row };
        } else {
            let at = self.rows.len() as u32;
            self.rows.push(RowWrite { id, row });
            self.index.prop_mut(id.index()).write = at;
        }
    }

    /// Remove whatever is live at `id`'s row index with a generation not newer
    /// than `id`'s. Drops this delta's write of the index when its generation
    /// is not newer either; an index keeps at most one removal, of the newest
    /// generation asked for, and never carries both a write and a removal.
    pub fn remove_row(&mut self, id: PropId) {
        let slot = self.index.prop(id.index());
        if slot.remove != NONE
            && self.removed_rows[slot.remove as usize].generation() >= id.generation()
        {
            return;
        }
        if slot.write != NONE {
            if self.rows[slot.write as usize].id.generation() > id.generation() {
                return;
            }
            self.drop_row_write(slot.write);
        }
        if slot.remove != NONE {
            self.removed_rows[slot.remove as usize] = id;
        } else {
            let at = self.removed_rows.len() as u32;
            self.removed_rows.push(id);
            self.index.prop_mut(id.index()).remove = at;
        }
    }

    /// Write range `id` whole: `points` (x and y after the plot's base is
    /// taken off), drawn under the plot row `plot`, with the base's y.
    /// `in_band` says the range's node draws in the overlay band.
    ///
    /// Replaces an earlier write of the same index in this delta unless
    /// that write carries a newer generation, in the earlier write's arena
    /// space when the points fit there, and drops an earlier free of a
    /// strictly older generation. A stale write (generation older than this
    /// delta's write, or not newer than this delta's free) is ignored.
    pub fn write_range(
        &mut self,
        id: RangeId,
        plot: PropId,
        base_y: f32,
        points: &[[f32; 2]],
        in_band: bool,
    ) -> Result<(), RangeTooLong> {
        self.put_range(id, plot, base_y, points, in_band)
            .map(|_| ())
    }

    /// [`Self::write_range`], saying whether it kept the write (`false`:
    /// stale, ignored).
    pub(crate) fn put_range(
        &mut self,
        id: RangeId,
        plot: PropId,
        base_y: f32,
        points: &[[f32; 2]],
        in_band: bool,
    ) -> Result<bool, RangeTooLong> {
        let count = u32::try_from(points.len())
            .ok()
            .filter(|&count| count <= RANGE_MAX_POINTS)
            .ok_or(RangeTooLong {
                count: points.len(),
            })?;
        self.take_range_room();
        let slot = self.index.range(id.index());
        if slot.write != NONE && self.ranges[slot.write as usize].id.generation() > id.generation()
        {
            return Ok(false);
        }
        if slot.remove != NONE {
            if self.freed_ranges[slot.remove as usize].generation() >= id.generation() {
                return Ok(false);
            }
            self.drop_range_free(slot.remove);
        }
        let earlier = (slot.write != NONE).then(|| self.ranges[slot.write as usize]);
        let (offset, room) = match earlier {
            Some(old) if count <= old.room => {
                self.bytes.overwrite(old.offset, points);
                (old.offset, old.room)
            }
            // A push pads to 16 bytes: two points.
            _ => (self.bytes.push(points), count.div_ceil(2) * 2),
        };
        let write = RangeWrite {
            id,
            plot,
            base_y,
            count,
            offset,
            room,
            in_band,
        };
        if slot.write != NONE {
            self.ranges[slot.write as usize] = write;
        } else {
            let at = self.ranges.len() as u32;
            self.ranges.push(write);
            self.index.range_mut(id.index()).write = at;
        }
        Ok(true)
    }

    /// Free whatever range is live at `id`'s index with a generation not
    /// newer than `id`'s. Drops this delta's write of the index when its
    /// generation is not newer either; an index keeps at most one free, of
    /// the newest generation asked for, and never carries both a write and
    /// a free.
    pub fn free_range(&mut self, id: RangeId) {
        self.take_range_room();
        let slot = self.index.range(id.index());
        if slot.remove != NONE
            && self.freed_ranges[slot.remove as usize].generation() >= id.generation()
        {
            return;
        }
        if slot.write != NONE {
            if self.ranges[slot.write as usize].id.generation() > id.generation() {
                return;
            }
            self.drop_range_write(slot.write);
        }
        if slot.remove != NONE {
            self.freed_ranges[slot.remove as usize] = id;
        } else {
            let at = self.freed_ranges.len() as u32;
            self.freed_ranges.push(id);
            self.index.range_mut(id.index()).remove = at;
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
        self.push_palette(first.into(), entries);
        Ok(())
    }

    pub(crate) fn push_palette(&mut self, first: u32, entries: &[PaletteEntry]) {
        if !entries.is_empty() {
            let offset = self.bytes.push(entries);
            self.palette.push(PaletteWrite {
                first,
                count: entries.len() as u32,
                offset,
            });
            self.flags.insert(DeltaFlags::PALETTE);
        }
    }

    /// Assign glyph slot `slot` to the glyph `key`, replacing an earlier
    /// assignment of the same index in this delta. Refused for an index
    /// past [`GLYPH_SLOTS`] or the null generation 0.
    pub fn assign_slot(&mut self, slot: SlotRef, key: GlyphKeyBits) -> Result<(), SlotAssignError> {
        let index = slot.index();
        if index >= GLYPH_SLOTS {
            return Err(SlotAssignError::OutOfRange { index });
        }
        if slot.generation() == 0 {
            return Err(SlotAssignError::NullGeneration { index });
        }
        self.put_slot(SlotAssign { slot, key });
        Ok(())
    }

    /// Dim what is under the topmost modal pop-up by `amount` (0 to 1; a
    /// NaN reads as 0), from `modal`, that pop-up root's first segment in
    /// the overlay band ([`BaseDim`]). Rides the delta as
    /// [`Riders::base_dim`]: the newest value wins a fold, and a renderer
    /// keeps it until the next.
    pub fn set_base_dim(&mut self, amount: f32, modal: Option<SegmentId>) {
        let amount = if amount.is_nan() {
            0.0
        } else {
            amount.clamp(0.0, 1.0)
        };
        self.riders.base_dim = Some(BaseDim { amount, modal });
    }

    /// Drop the window's whole slot table before this delta's assignments
    /// ([`DeltaFlags::SLOTS_RESET`]), and the assignments made so far,
    /// which the reset would drop.
    pub fn reset_slots(&mut self) {
        self.flags.insert(DeltaFlags::SLOTS_RESET);
        self.clear_slots();
    }

    /// Enter an assignment already checked.
    pub(crate) fn put_slot(&mut self, assign: SlotAssign) {
        let index = assign.slot.index();
        debug_assert!(index < GLYPH_SLOTS && assign.slot.generation() != 0);
        let at = self.slot_index.get(index);
        if at != NONE {
            self.slots[at as usize] = assign;
        } else {
            let at = self.slots.len() as u32;
            self.slots.push(assign);
            self.slot_index.set(index, at);
        }
    }

    /// The segment writes, in no particular order (each index at most once).
    pub fn segments(&self) -> &[SegmentWrite] {
        &self.segments
    }

    /// Every run, superseded ones included; a segment's are
    /// [`FrameDelta::runs_of`].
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

    /// The removals (each index at most once).
    pub fn removed(&self) -> &[SegmentId] {
        &self.removed
    }

    /// The order-key edits (each index at most once).
    pub fn order_edits(&self) -> &[OrderEdit] {
        &self.order
    }

    /// The rekeys that keep the order (each index at most once, and never
    /// one that also has an order edit).
    pub fn rekeys(&self) -> &[OrderEdit] {
        &self.rekeys
    }

    /// The local row writes (each index at most once, never beside a removal
    /// of the same index).
    pub fn rows(&self) -> &[RowWrite] {
        &self.rows
    }

    /// The row removals (each index at most once, never beside a write of the
    /// same index).
    pub fn removed_rows(&self) -> &[PropId] {
        &self.removed_rows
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

    /// The range writes, in no particular order (each index at most once).
    pub fn ranges(&self) -> &[RangeWrite] {
        &self.ranges
    }

    /// A range write's points.
    pub fn range_points(&self, write: &RangeWrite) -> &[[f32; 2]] {
        let start = write.offset as usize;
        bytemuck::cast_slice(&self.bytes.as_bytes()[start..start + write.bytes()])
    }

    /// A range write's points as bytes, in whole 16-byte units: an odd
    /// count ends with one point of padding, whose bytes are not defined.
    pub fn range_bytes(&self, write: &RangeWrite) -> &[u8] {
        let start = write.offset as usize;
        &self.bytes.as_bytes()[start..start + write.count.div_ceil(2) as usize * 16]
    }

    /// The range frees, in no particular order (each index at most once).
    pub fn freed_ranges(&self) -> &[RangeId] {
        &self.freed_ranges
    }

    /// The glyph slot assignments, in no particular order (each index at
    /// most once).
    pub fn slot_assignments(&self) -> &[SlotAssign] {
        &self.slots
    }

    /// The arena.
    pub fn arena(&self) -> &AlignedArena {
        &self.bytes
    }

    /// Whether the arena holds more than [`ARENA_BUDGET_BYTES`].
    pub fn arena_over_budget(&self) -> bool {
        self.bytes.len() as usize > ARENA_BUDGET_BYTES
    }

    /// Whether the delta writes or frees a range: one test, so a window
    /// with no chart pays one load for the range lists (every write or free
    /// enters its index, and an index entered keeps an entry in one list).
    #[inline]
    pub fn has_range_changes(&self) -> bool {
        let any = self.index.range_bound != 0;
        debug_assert_eq!(
            any,
            !(self.ranges.is_empty() && self.freed_ranges.is_empty()),
            "a range index entered keeps a write or a free"
        );
        any
    }

    /// Whether the delta changes nothing.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
            && self.removed.is_empty()
            && self.order.is_empty()
            && self.rekeys.is_empty()
            && self.rows.is_empty()
            && self.removed_rows.is_empty()
            && self.palette.is_empty()
            && !self.has_range_changes()
            && self.slots.is_empty()
            && self.flags == DeltaFlags::EMPTY
            && self.riders == Riders::default()
    }

    /// Whether this delta's index reaches every index `newer` entered
    /// without growing.
    pub(crate) fn index_holds(&self, newer: &Self) -> bool {
        self.index.holds(&newer.index)
    }

    /// The bytes of `newer`'s arena that its range writes hold and that
    /// folding them here pushes nothing for: a write of a range this delta
    /// writes too, either stale against it or within its room, so the
    /// replay writes over the room here or drops it. Each write holds its
    /// room in `newer`'s arena (a push pads to 16 bytes), and nothing else
    /// does, so `newer`'s arena less these still bounds what the replay
    /// pushes. One index lookup per write of `newer`'s.
    pub(crate) fn range_bytes_reused(&self, newer: &Self) -> usize {
        if self.ranges.is_empty() {
            return 0;
        }
        newer
            .ranges
            .iter()
            .filter(|write| {
                let slot = self.index.range(write.id.index());
                slot.write != NONE && {
                    let held = &self.ranges[slot.write as usize];
                    // Stale: the replay drops it. Within the held write's
                    // room: the replay writes over that room.
                    let stale = held.id.generation() > write.id.generation();
                    let within = write.count <= held.room;
                    stale || within
                }
            })
            .map(|write| write.room as usize * size_of::<[f32; 2]>())
            .sum()
    }

    /// Whether folding `newer`'s rekeys here fits the rekey list without
    /// growing it. The list holds one entry an index, so it never holds
    /// more than the larger of the two deltas' index bounds, however many
    /// rekeys both carry. When neither bound settles it (a scene with more
    /// segments than the list's capacity), it counts `newer`'s rekeys of
    /// indices this delta has no rekey of: the replay adds an entry only
    /// for those.
    pub(crate) fn rekeys_fit(&self, newer: &Self) -> bool {
        let room = self.rekeys.capacity();
        if self.rekeys.len() + newer.rekeys.len() <= room
            || self.index.segment_bound.max(newer.index.segment_bound) <= room
        {
            return true;
        }
        let added = newer
            .rekeys
            .iter()
            .filter(|rekey| self.index.segment(rekey.id.index()).rekey == NONE)
            .count();
        self.rekeys.len() + added <= room
    }

    /// Whether `newer`'s slot assignments fit here without growing: it has
    /// none, or this delta's index covers every glyph slot and its list
    /// either holds every glyph slot (each index enters once) or has room
    /// for all of `newer`'s.
    pub(crate) fn slots_hold(&self, newer: &Self) -> bool {
        let more = newer.slots.len();
        more == 0
            || (self.slot_index.holds_every_slot()
                && (self.slots.capacity() >= GLYPH_SLOTS as usize
                    || self.slots.len() + more <= self.slots.capacity()))
    }

    /// Commit a segment write whose runs are already in place: it
    /// replaces this delta's write and order edit of the same index, and
    /// keeps its rekey.
    pub(crate) fn commit_write(&mut self, write: SegmentWrite) {
        let slot = self.index.segment(write.id.index());
        if slot.write != NONE {
            self.drop_write(slot.write);
        }
        if slot.order != NONE {
            self.drop_order_edit(slot.order);
        }
        let at = self.segments.len() as u32;
        self.segments.push(write);
        self.index.segment_mut(write.id.index()).write = at;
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

    fn drop_rekey(&mut self, at: u32) {
        let dropped = self.rekeys.swap_remove(at as usize);
        self.index.segment_mut(dropped.id.index()).rekey = NONE;
        if let Some(moved) = self.rekeys.get(at as usize) {
            let index = moved.id.index();
            self.index.segment_mut(index).rekey = at;
        }
    }

    fn drop_row_write(&mut self, at: u32) {
        let dropped = self.rows.swap_remove(at as usize);
        self.index.prop_mut(dropped.id.index()).write = NONE;
        if let Some(moved) = self.rows.get(at as usize) {
            let index = moved.id.index();
            self.index.prop_mut(index).write = at;
        }
    }

    fn drop_row_remove(&mut self, at: u32) {
        let dropped = self.removed_rows.swap_remove(at as usize);
        self.index.prop_mut(dropped.index()).remove = NONE;
        if let Some(moved) = self.removed_rows.get(at as usize) {
            let index = moved.index();
            self.index.prop_mut(index).remove = at;
        }
    }

    /// Drop a range write; its arena bytes stay as garbage.
    fn drop_range_write(&mut self, at: u32) {
        let dropped = self.ranges.swap_remove(at as usize);
        self.index.range_mut(dropped.id.index()).write = NONE;
        if let Some(moved) = self.ranges.get(at as usize) {
            let index = moved.id.index();
            self.index.range_mut(index).write = at;
        }
    }

    fn drop_range_free(&mut self, at: u32) {
        let dropped = self.freed_ranges.swap_remove(at as usize);
        self.index.range_mut(dropped.index()).remove = NONE;
        if let Some(moved) = self.freed_ranges.get(at as usize) {
            let index = moved.index();
            self.index.range_mut(index).remove = at;
        }
    }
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
    /// Append `records`, copying their bytes into the arena at a 16-aligned
    /// offset. Records are split into runs where their row changes; a run
    /// that continues the previous one's kind and row extends it. Each
    /// run's bounds and pad are the union of its records' footprints.
    ///
    /// One record goes to [`SegmentRecorder::push_one`] and more to an
    /// out-of-line body, so a push of one record never runs the loop over
    /// records, whatever lengths the program's other pushes have.
    #[inline]
    pub fn push<R: Footprint>(&mut self, records: &[R]) {
        match records {
            [] => {}
            [record] => self.push_one(record),
            _ => self.push_many(records),
        }
    }

    /// Append one record: the same as [`SegmentRecorder::push`] of a
    /// one-record slice, with no loop over records.
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let mut delta = FrameDelta::new();
    /// let mut segment = delta.begin_segment(SegmentHeader {
    ///     id: SegmentId::new(0, 0).unwrap(),
    ///     layer: Layer::Base,
    ///     root_row: row,
    ///     order_key: 0,
    ///     clip_group: 0,
    /// });
    /// let quad = QuadRec::new([0.0, 0.0, 10.0, 10.0], Paint::slot(1), row);
    /// segment.push_one(&quad);
    /// segment.push_one(&quad);
    /// segment.finish();
    /// // Two records of one kind and row: one run.
    /// assert_eq!(delta.runs().len(), 1);
    /// assert_eq!(delta.runs()[0].count, 2);
    /// ```
    #[inline]
    pub fn push_one<R: Footprint>(&mut self, record: &R) {
        let offset = self.delta.bytes.push(std::slice::from_ref(record));
        let bounds = record.local_bounds();
        self.add_run(Run {
            bounds,
            offset,
            count: 1,
            row: record.row(),
            pad: record.device_pad(),
            kind: R::KIND,
            flags: record.run_flags(bounds),
        });
    }

    /// [`SegmentRecorder::push`] of an array, for a caller that always
    /// pushes the same count: the length is known where it is called, so
    /// two or more records are copied and split into runs there, for that
    /// length, with no call. A push whose length varies keeps the one
    /// out-of-line body ([`SegmentRecorder::push`]).
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let mut delta = FrameDelta::new();
    /// let mut segment = delta.begin_segment(SegmentHeader {
    ///     id: SegmentId::new(0, 0).unwrap(),
    ///     layer: Layer::Base,
    ///     root_row: row,
    ///     order_key: 0,
    ///     clip_group: 0,
    /// });
    /// let line = LineRec::new([0.0; 2], [4.0, 0.0], 1.0, Paint::slot(1), row);
    /// segment.push_array(&[line; 4]);
    /// segment.finish();
    /// // Four records of one kind and row: one run.
    /// assert_eq!(delta.runs().len(), 1);
    /// assert_eq!(delta.runs()[0].count, 4);
    /// ```
    #[inline]
    pub fn push_array<R: Footprint, const N: usize>(&mut self, records: &[R; N]) {
        match records.as_slice() {
            [] => {}
            [record] => self.push_one(record),
            records => self.push_runs(records),
        }
    }

    /// [`SegmentRecorder::push`] of two or more records.
    #[inline(never)]
    fn push_many<R: Footprint>(&mut self, records: &[R]) {
        self.push_runs(records);
    }

    /// Copy two or more records and split them into runs: the body of
    /// [`SegmentRecorder::push_many`], and of
    /// [`SegmentRecorder::push_array`] where it is called.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn push_runs<R: Footprint>(&mut self, records: &[R]) {
        let offset = self.delta.bytes.push(records);
        let mut start = 0;
        while start < records.len() {
            let row = records[start].row();
            let first = records[start].local_bounds();
            let mut fold = Fold::new(first, records[start].device_pad());
            let mut flags = records[start].run_flags(first);
            let mut end = start + 1;
            while end < records.len() && records[end].row() == row {
                let local = records[end].local_bounds();
                fold.add(local, records[end].device_pad());
                flags &= records[end].run_flags(local);
                end += 1;
            }
            let (bounds, pad) = fold.finish();
            self.add_run(Run {
                bounds,
                offset: offset + (start * R::SIZE) as u32,
                count: (end - start) as u32,
                row,
                pad,
                kind: R::KIND,
                flags,
            });
            start = end;
        }
    }

    /// Append a run a recorder finished before, with its records' bytes
    /// (`records`, which must be `run.count` records of `run.kind`): `run`
    /// as it is, its kind, count, row, bounds, pad and flags, at the
    /// offset the bytes land at. No work over each record, and no join
    /// with the run before: for a caller that keeps the runs a recorder
    /// finished and pushes them again in their order (a FULL replay of
    /// stored records), whose runs next to each other never share a kind
    /// and a row, as the recorder joins those.
    ///
    /// In every build the bytes must be as long as `run.count` records of
    /// `run.kind`, one record or more. A renderer reads that many bytes at
    /// the run's offset, so for a caller that takes the run and its bytes
    /// from two places, a run longer than its bytes would draw the next
    /// run's records, or bytes past the arena's end, as its own. A caller
    /// that slices the bytes by the run's own count (a FULL replay of kept
    /// runs) cannot get the length wrong; there the check catches a run of
    /// no records, such as a kept slot read past its last run, which would
    /// otherwise draw nothing unseen and now panics. The check is a
    /// multiply and a compare a run, and only a FULL publish pushes
    /// finished runs. In debug builds also the run must not continue
    /// the run before it, the bytes must be its records', a run of a kind
    /// that carries its extent must have their footprint, bit for bit, and
    /// a run of a kind whose extent paint gives must have their row.
    ///
    /// # Panics
    ///
    /// When `records` are not `run.count` records of `run.kind` in length,
    /// or `run.count` is 0.
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let header = SegmentHeader {
    ///     id: SegmentId::new(0, 0).unwrap(),
    ///     layer: Layer::Base,
    ///     root_row: row,
    ///     order_key: 0,
    ///     clip_group: 0,
    /// };
    /// let quads = [QuadRec::new([0.0, 0.0, 10.0, 10.0], Paint::slot(1), row); 2];
    /// let mut first = FrameDelta::new();
    /// let mut segment = first.begin_segment(header);
    /// segment.push(&quads);
    /// segment.finish();
    /// let run = first.runs()[0];
    /// let mut again = FrameDelta::new();
    /// let mut segment = again.begin_segment(header);
    /// segment.push_finished(&quads, run);
    /// segment.finish();
    /// assert_eq!(again.runs(), first.runs());
    /// assert_eq!(again.arena().as_bytes(), first.arena().as_bytes());
    /// ```
    #[inline]
    pub fn push_finished<T: Pod>(&mut self, records: &[T], run: Run) {
        let bytes = size_of_val(records);
        // In u64: a usize product of a count and a record size can wrap on
        // a 32-bit target.
        let run_bytes = u64::from(run.count) * run.kind.record_size() as u64;
        if run.count == 0 || bytes as u64 != run_bytes {
            not_a_finished_run(run.count, run.kind, bytes);
        }
        debug_assert!(
            finished_holds(records, &run),
            "{run:?} is not the run of these records"
        );
        debug_assert!(
            self.delta.runs.len() as u32 == self.run_start
                || self
                    .delta
                    .runs
                    .last()
                    .is_none_or(|last| last.kind != run.kind || last.row != run.row),
            "{run:?} continues the run before it"
        );
        // The run before its bytes: its fields then die before the copy
        // rather than wait on the stack across it. The offset is the
        // arena's length, where the copy starts.
        self.delta.runs.push(Run {
            offset: self.delta.bytes.len(),
            ..run
        });
        self.delta.bytes.push(records);
    }

    /// Append `records` as one run whose footprint paint gives: local
    /// `bounds` in their row's units, grown by `pad` device pixels (at
    /// least the 1 px anti-aliasing fringe, [`crate::AA_PAD_PX`]). Only for
    /// the kinds whose records do not carry their extent ([`GivenBounds`]:
    /// glyphs, from their slots; series draws, from their ranges). Every
    /// record must name the same row; if not, nothing is pushed. In debug
    /// builds the bounds must be finite and ordered.
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let slot = SlotRef::new(1, 1).unwrap();
    /// let mut delta = FrameDelta::new();
    /// let mut segment = delta.begin_segment(SegmentHeader {
    ///     id: SegmentId::new(0, 0).unwrap(),
    ///     layer: Layer::Base,
    ///     root_row: row,
    ///     order_key: 0,
    ///     clip_group: 0,
    /// });
    /// let glyph = GlyphRec::new([0.0, 10.0], slot, Paint::slot(1), row);
    /// segment.push_with_bounds(&[glyph], [0.0, 0.0, 8.0, 12.0], 0.0).unwrap();
    /// segment.finish();
    /// assert_eq!(delta.runs()[0].pad, AA_PAD_PX);
    /// ```
    ///
    /// A kind that carries its extent is refused; it goes through
    /// [`SegmentRecorder::push`]:
    ///
    /// ```compile_fail
    /// # use kui_records::*;
    /// # let mut delta = FrameDelta::new();
    /// # let mut segment = delta.begin_segment(SegmentHeader {
    /// #     id: SegmentId::new(0, 0).unwrap(),
    /// #     layer: Layer::Base,
    /// #     root_row: RowIndex::ZERO,
    /// #     order_key: 0,
    /// #     clip_group: 0,
    /// # });
    /// let quad = QuadRec::new([0.0, 0.0, 100.0, 100.0], Paint::slot(1), RowIndex::ZERO);
    /// segment.push_with_bounds(&[quad], [0.0, 0.0, 1.0, 1.0], 1.0).unwrap();
    /// ```
    pub fn push_with_bounds<R: GivenBounds>(
        &mut self,
        records: &[R],
        bounds: [f32; 4],
        pad: f32,
    ) -> Result<(), MixedRows> {
        self.push_with_bounds_flagged(records, bounds, pad, 0)
    }

    /// [`Self::push_with_bounds`], the run carrying `flags`' [`Run::GIVEN`]
    /// bits: [`Run::SLIM`] (a glyph run none of whose glyphs comes from a
    /// colour face) and a series run's [`Run::SERIES_LINE`] or
    /// [`Run::SERIES_AREA`]. Its other bits are dropped, since the encoder
    /// reads [`Run::SNAPPED_PLAIN`] and [`Run::WIDE`] as an exact
    /// footprint, which a run of given bounds never has. A run that joins
    /// the one before it keeps the flags both have; a series run never
    /// joins one.
    ///
    /// ```
    /// # use kui_records::*;
    /// let row = RowIndex::new(2).unwrap();
    /// let slot = SlotRef::new(1, 1).unwrap();
    /// let mut delta = FrameDelta::new();
    /// let mut segment = delta.begin_segment(SegmentHeader {
    ///     id: SegmentId::new(0, 0).unwrap(),
    ///     layer: Layer::Base,
    ///     root_row: row,
    ///     order_key: 0,
    ///     clip_group: 0,
    /// });
    /// let glyph = GlyphRec::new([0.0, 10.0], slot, Paint::slot(1), row);
    /// let bounds = [0.0, 0.0, 8.0, 12.0];
    /// segment.push_with_bounds_flagged(&[glyph], bounds, 0.0, Run::SLIM).unwrap();
    /// segment.push_with_bounds_flagged(&[glyph], bounds, 0.0, Run::SLIM).unwrap();
    /// segment.finish();
    /// assert_eq!(delta.runs()[0].flags, Run::SLIM, "both slim: the joined run is");
    /// ```
    pub fn push_with_bounds_flagged<R: GivenBounds>(
        &mut self,
        records: &[R],
        bounds: [f32; 4],
        pad: f32,
        flags: u8,
    ) -> Result<(), MixedRows> {
        debug_assert!(
            bounds.iter().all(|v| v.is_finite())
                && bounds[0] <= bounds[2]
                && bounds[1] <= bounds[3],
            "run bounds must be finite and ordered: {bounds:?}"
        );
        let Some(first) = records.first() else {
            return Ok(());
        };
        let row = first.row();
        if let Some(other) = records.iter().find(|r| r.row() != row) {
            return Err(MixedRows {
                first: row,
                other: other.row(),
            });
        }
        let offset = self.delta.bytes.push(records);
        self.add_run(Run {
            bounds,
            offset,
            count: records.len() as u32,
            row,
            pad: pad.max(AA_PAD_PX),
            kind: R::KIND,
            flags: flags & Run::GIVEN,
        });
        Ok(())
    }

    #[inline]
    fn add_run(&mut self, run: Run) {
        let delta = &mut *self.delta;
        if delta.runs.len() as u32 > self.run_start
            && let Some(last) = delta.runs.last_mut()
            && last.kind == run.kind
            && last.row == run.row
            // Each series draw is a run of its own: a damaged frame can trim
            // one series to the chunks a rect meets, and a line run never
            // takes an area run's class (which would draw both through the
            // general pipeline).
            && run.kind != KindId::SeriesDraw
        {
            debug_assert_eq!(last.offset as usize + last.byte_len(), run.offset as usize);
            last.count += run.count;
            last.bounds = union(last.bounds, run.bounds);
            last.pad = last.pad.max(run.pad);
            last.flags &= run.flags;
        } else {
            delta.runs.push(run);
        }
    }

    /// Finish the segment. With no runs pushed it is an empty segment: it
    /// draws nothing and has no footprint.
    pub fn finish(mut self) {
        self.finished = true;
        let header = self.header;
        let run_count = self.delta.runs.len() as u32 - self.run_start;
        self.delta.commit_write(SegmentWrite {
            order_key: header.order_key,
            id: header.id,
            root_row: header.root_row,
            clip_group: header.clip_group,
            run_start: self.run_start,
            run_count,
            layer: header.layer,
        });
    }
}

/// [`SegmentRecorder::push_finished`]'s every-build check failed. Cold,
/// out of line and given three numbers: an `assert!` that formats the
/// whole run keeps a copy of it on the stack for every push.
#[cold]
#[inline(never)]
fn not_a_finished_run(count: u32, kind: KindId, bytes: usize) -> ! {
    assert!(
        count != 0,
        "a finished run holds one record or more, not 0 {kind:?} records in {bytes} bytes"
    );
    panic!("{bytes} bytes are not the {count} {kind:?} records of a finished run")
}

/// Whether `records` are `run.count` records of `run.kind`, of `run`'s
/// row, and, for a kind that carries its extent, give `run`'s footprint
/// bit for bit ([`SegmentRecorder::push_finished`]'s debug check). A copy
/// a block or two off (a stored run's header or bounds block read as a
/// record) names no record of the run's row.
fn finished_holds<T: Pod>(records: &[T], run: &Run) -> bool {
    fn holds<R: Footprint>(bytes: &[u8], run: &Run) -> bool {
        let Ok(records) = bytemuck::try_cast_slice::<u8, R>(bytes) else {
            return false;
        };
        RunFootprint::of(records).is_some_and(|of| {
            of.bits()
                == RunFootprint {
                    bounds: run.bounds,
                    pad: run.pad,
                    flags: run.flags,
                }
                .bits()
        }) && records.first().is_some_and(|first| first.row() == run.row)
    }
    fn rows_hold<R: GivenBounds>(bytes: &[u8], run: &Run) -> bool {
        bytemuck::try_cast_slice::<u8, R>(bytes)
            .is_ok_and(|records| records.iter().all(|record| record.row() == run.row))
    }
    let bytes: &[u8] = bytemuck::cast_slice(records);
    if bytes.len() != run.byte_len() || run.count == 0 {
        return false;
    }
    match run.kind {
        KindId::Quad => holds::<crate::QuadRec>(bytes, run),
        KindId::Line => holds::<crate::LineRec>(bytes, run),
        KindId::Glyph => rows_hold::<crate::GlyphRec>(bytes, run),
        KindId::SeriesDraw => rows_hold::<crate::SeriesDrawRec>(bytes, run),
        _ => true,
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
    assert!(size_of::<SegmentWrite>() == 40);
    assert!(size_of::<RowWrite>() == 72);
    assert!(size_of::<Run>() == 36);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LineCap, LineRec, Paint, QuadRec, RowKind, flags};

    fn seg(index: u32, generation: u32) -> SegmentId {
        SegmentId::new(index, generation).expect("24-bit index")
    }

    fn header(index: u32, generation: u32, order_key: u64) -> SegmentHeader {
        SegmentHeader {
            id: seg(index, generation),
            layer: Layer::Base,
            root_row: RowIndex::ZERO,
            order_key,
            clip_group: 0,
        }
    }

    fn quad(tag: u32) -> QuadRec {
        QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), RowIndex::test(tag))
    }

    #[test]
    fn runs_split_by_kind_and_row_and_merge_when_both_continue() {
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0, 0, 1));
        segment.push(&[quad(1)]);
        segment.push(&[quad(1), quad(1), quad(2)]);
        segment
            .push(&[LineRec::new([0.0; 2], [1.0; 2], 1.0, Paint::slot(2), RowIndex::test(2)); 4]);
        segment.push::<QuadRec>(&[]);
        segment.push(&[quad(2)]);
        segment.finish();
        let write = delta.segments()[0];
        let shape: Vec<_> = delta
            .runs_of(&write)
            .iter()
            .map(|run| (run.kind, run.row, run.count, run.offset))
            .collect();
        assert_eq!(
            shape,
            [
                (KindId::Quad, 1, 3, 0),
                (KindId::Quad, 2, 1, 144),
                (KindId::Line, 2, 4, 192),
                (KindId::Quad, 2, 1, 320),
            ]
        );
        let runs = delta.runs_of(&write);
        for run in runs {
            assert!(match run.kind {
                KindId::Quad => delta
                    .run_records::<QuadRec>(run)
                    .unwrap()
                    .iter()
                    .all(|q| q.row == run.row),
                _ => delta
                    .run_records::<LineRec>(run)
                    .unwrap()
                    .iter()
                    .all(|l| l.row == run.row),
            });
        }
        assert!(delta.run_records::<LineRec>(&runs[0]).is_none());
    }

    /// An array push records what a slice push of it records: the same
    /// bytes and the same runs, split where the row changes, for none, one
    /// and several records.
    #[test]
    fn an_array_push_records_what_a_slice_push_records() {
        let record = |array: bool| {
            let mut delta = FrameDelta::new();
            let mut segment = delta.begin_segment(header(0, 0, 1));
            let wide = QuadRec::new([0.0, 0.0, 9.0, 3.0], Paint::slot(2), RowIndex::test(1));
            let many = [quad(1), wide, quad(2), quad(2)];
            if array {
                segment.push_array::<QuadRec, 0>(&[]);
                segment.push_array(&[quad(3)]);
                segment.push_array(&many);
            } else {
                segment.push::<QuadRec>(&[]);
                segment.push(&[quad(3)]);
                segment.push(&many);
            }
            segment.finish();
            let write = delta.segments()[0];
            let runs: Vec<_> = delta.runs_of(&write).to_vec();
            let bytes: Vec<u8> = runs
                .iter()
                .flat_map(|run| delta.run_bytes(run).to_vec())
                .collect();
            (runs, bytes)
        };
        let (runs, bytes) = record(true);
        assert_eq!(runs.len(), 3, "row 3, then rows 1 and 2");
        assert_eq!((runs, bytes), record(false));
    }

    #[test]
    fn a_crosshair_of_two_rows_is_two_runs_with_their_own_bounds() {
        // The horizontal hair hangs from the price row, the vertical one
        // from the time row: one run each, never one shared box.
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(3, 0, 0));
        let hairs = [
            LineRec::new(
                [0.0, 50.0],
                [800.0, 50.0],
                1.0,
                Paint::slot(1),
                RowIndex::test(7),
            )
            .with_common_flags(flags::PIXEL_FIXED),
            LineRec::new(
                [300.0, 0.0],
                [300.0, 600.0],
                2.0,
                Paint::slot(1),
                RowIndex::test(8),
            ),
        ];
        segment.push(&hairs);
        segment.finish();
        let runs = delta.runs_of(&delta.segments()[0]);
        let shape: Vec<_> = runs.iter().map(|r| (r.row, r.bounds, r.pad)).collect();
        assert_eq!(
            shape,
            [
                (7, [0.0, 50.0, 800.0, 50.0], 1.5),
                (8, [299.0, -1.0, 301.0, 601.0], 1.0),
            ]
        );
    }

    #[test]
    fn one_record_pushes_build_what_one_long_push_builds() {
        // Rows 4, 4, 5, 5, 4 with different boxes and pads: three runs.
        let line = |x: f32, width: f32, row: u32| {
            LineRec::new(
                [x, 0.0],
                [x + 10.0, 5.0],
                width,
                Paint::slot(2),
                RowIndex::test(row),
            )
        };
        let lines = [
            line(0.0, 1.0, 4),
            line(20.0, 3.0, 4).with_common_flags(flags::PIXEL_FIXED),
            line(40.0, 1.0, 5),
            line(-5.0, 2.0, 5).with_common_flags(flags::SNAP),
            line(60.0, 1.0, 4),
        ];
        let record = |push: &dyn Fn(&mut SegmentRecorder<'_>)| {
            let mut delta = FrameDelta::new();
            let mut segment = delta.begin_segment(header(0, 0, 0));
            push(&mut segment);
            segment.finish();
            (delta.runs().to_vec(), delta.bytes.as_bytes().to_vec())
        };
        let long = record(&|segment| segment.push(&lines));
        let ones = record(&|segment| {
            for line in &lines {
                segment.push(std::slice::from_ref(line));
            }
        });
        let push_one = record(&|segment| {
            for line in &lines {
                segment.push_one(line);
            }
        });
        let shape: Vec<_> = long.0.iter().map(|r| (r.row, r.count, r.offset)).collect();
        assert_eq!(shape, [(4, 2, 0), (5, 2, 64), (4, 1, 128)]);
        assert_eq!(
            long.0[0].bounds,
            union(lines[0].local_bounds(), lines[1].local_bounds())
        );
        assert_eq!(
            long.0[0].pad,
            lines[0].device_pad().max(lines[1].device_pad())
        );
        assert_eq!(ones, long);
        assert_eq!(push_one, long);
    }

    #[test]
    fn a_run_takes_the_union_of_bounds_and_the_largest_pad() {
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0, 0, 0));
        segment.push(&[QuadRec::new(
            [0.0, 0.0, 10.0, 10.0],
            Paint::slot(1),
            RowIndex::ZERO,
        )]);
        segment.push(&[QuadRec::shadow(
            [20.0, 20.0, 30.0, 30.0],
            Paint::slot(1),
            1.0,
            2.0,
            RowIndex::ZERO,
        )
        .with_common_flags(flags::PIXEL_FIXED)]);
        segment.finish();
        let run = delta.runs()[0];
        // The pixel-fixed shadow's reach (3 sigma and its spread) is
        // padded by the square root of 2: a turned row turns it.
        assert_eq!(
            (run.count, run.bounds, run.pad),
            (
                2,
                [0.0, 0.0, 30.0, 30.0],
                AA_PAD_PX + 5.0 * std::f32::consts::SQRT_2
            )
        );
    }

    #[test]
    fn a_run_keeps_the_flags_every_record_has() {
        let snapped = |rect: [f32; 4]| {
            QuadRec::new(rect, Paint::slot(1), RowIndex::ZERO).with_common_flags(flags::SNAP)
        };
        let wide = snapped([0.0, 0.0, 10.0, 4.0]);
        let thin = snapped([0.0, 0.0, 10.0, 1.5]);
        let both = Run::SNAPPED_PLAIN | Run::WIDE | Run::SLIM | Run::NO_INSET;
        let plain = Run::SNAPPED_PLAIN | Run::SLIM | Run::NO_INSET;
        let flags_of = |push: &dyn Fn(&mut SegmentRecorder<'_>)| {
            let mut delta = FrameDelta::new();
            let mut segment = delta.begin_segment(header(0, 0, 0));
            push(&mut segment);
            segment.finish();
            delta.runs().iter().map(|run| run.flags).collect::<Vec<_>>()
        };
        assert_eq!(flags_of(&|s| s.push(&[wide, wide])), [both]);
        assert_eq!(flags_of(&|s| s.push(&[wide, thin])), [plain]);
        // One push at a time extends the run with the bits both have.
        assert_eq!(
            flags_of(&|s| {
                s.push_one(&wide);
                s.push_one(&thin);
            }),
            [plain]
        );
        let rounded = wide.with_radii([1.0; 4]);
        assert_eq!(
            flags_of(&|s| s.push(&[wide, rounded])),
            [Run::SLIM | Run::NO_INSET]
        );
        // One gradient makes the whole run full, with no inset.
        let gradient = rounded.with_gradient(Paint::slot(2), 90.0);
        assert_eq!(flags_of(&|s| s.push(&[rounded, gradient])), [Run::NO_INSET]);
        // One inset shadow makes it a run that may hold an inset.
        let inset = QuadRec::inset_shadow(
            [0.0, 0.0, 10.0, 10.0],
            Paint::slot(1),
            [0.0, 1.0],
            0.0,
            0.0,
            RowIndex::ZERO,
        );
        assert_eq!(flags_of(&|s| s.push(&[gradient, inset])), [0]);
        assert_eq!(
            flags_of(&|s| {
                s.push_one(&gradient);
                s.push_one(&inset);
            }),
            [0]
        );
        // A line between them: three runs, the quads' own.
        let line = LineRec::new([0.0; 2], [1.0; 2], 1.0, Paint::slot(2), RowIndex::ZERO);
        assert_eq!(
            flags_of(&|s| {
                s.push_one(&wide);
                s.push_one(&line);
                s.push_one(&thin);
            }),
            [both, 0, plain]
        );
        let glyph = crate::GlyphRec::new(
            [0.0; 2],
            crate::SlotRef::new(1, 1).expect("fits"),
            Paint::slot(1),
            RowIndex::ZERO,
        );
        assert_eq!(
            flags_of(&|s| s
                .push_with_bounds(&[glyph], [0.0, 0.0, 8.0, 8.0], 1.0)
                .expect("one row")),
            [0]
        );
        // A glyph run's class comes from the caller; a run that joins
        // another keeps what both have, so one colour push makes the joined
        // run full (drawn by the pipeline that draws every glyph).
        let push = |s: &mut SegmentRecorder<'_>, flags: u8| {
            s.push_with_bounds_flagged(&[glyph], [0.0, 0.0, 8.0, 8.0], 1.0, flags)
                .expect("one row");
        };
        assert_eq!(flags_of(&|s| push(s, Run::SLIM)), [Run::SLIM]);
        assert_eq!(
            flags_of(&|s| {
                push(s, Run::SLIM);
                push(s, Run::SLIM);
            }),
            [Run::SLIM]
        );
        // Only the class is kept: an exact-footprint bit would drop the
        // run's pad from damage and overlap.
        assert_eq!(flags_of(&|s| push(s, Run::SLIM | Run::WIDE)), [Run::SLIM]);
        for order in [[Run::SLIM, 0], [0, Run::SLIM]] {
            assert_eq!(
                flags_of(&|s| order.iter().for_each(|&flags| push(s, flags))),
                [0],
                "{order:?}"
            );
        }
        // A series run keeps the class its records allow. Series never
        // join: each draw is a run of its own, so a line next to an area
        // (or a line) keeps its own class, never the general one.
        let line = crate::SeriesDrawRec::line(0, 0, Paint::slot(1), 1.0, RowIndex::ZERO);
        let area = crate::SeriesDrawRec::area(0, 1, Paint::slot(1), 0.0, RowIndex::ZERO);
        let topped = area.with_line(Paint::slot(2), 1.0);
        assert_eq!(
            [line, area, topped].map(|draw| draw.run_class()),
            [Run::SERIES_LINE, Run::SERIES_AREA, 0]
        );
        let series = |s: &mut SegmentRecorder<'_>, draw: crate::SeriesDrawRec| {
            s.push_with_bounds_flagged(&[draw], [0.0, 0.0, 8.0, 8.0], 1.0, draw.run_class())
                .expect("one row");
        };
        assert_eq!(flags_of(&|s| series(s, line)), [Run::SERIES_LINE]);
        assert_eq!(flags_of(&|s| series(s, area)), [Run::SERIES_AREA]);
        assert_eq!(
            flags_of(&|s| {
                series(s, line);
                series(s, line);
                series(s, area);
            }),
            [Run::SERIES_LINE, Run::SERIES_LINE, Run::SERIES_AREA]
        );
    }

    #[test]
    #[should_panic(expected = "finite and ordered")]
    #[cfg(debug_assertions)]
    fn given_bounds_must_be_ordered() {
        use crate::{GlyphRec, SlotRef};
        let slot = SlotRef::new(1, 1).expect("fits");
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0, 0, 0));
        let glyph = GlyphRec::new([0.0; 2], slot, Paint::slot(1), RowIndex::ZERO);
        let _ = segment.push_with_bounds(&[glyph], [10.0, 0.0, 0.0, 12.0], 1.0);
    }

    #[test]
    fn given_bounds_need_one_row() {
        use crate::{GlyphRec, SlotRef};
        let slot = SlotRef::new(1, 1).expect("fits");
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0, 0, 0));
        let glyphs = [
            GlyphRec::new([0.0, 10.0], slot, Paint::slot(1), RowIndex::test(4)),
            GlyphRec::new([8.0, 10.0], slot, Paint::slot(1), RowIndex::test(4)),
        ];
        segment
            .push_with_bounds(&glyphs, [0.0, 0.0, 16.0, 12.0], 1.0)
            .expect("one row");
        let mixed = [
            glyphs[0],
            GlyphRec::new([0.0; 2], slot, Paint::slot(1), RowIndex::test(5)),
        ];
        assert_eq!(
            segment.push_with_bounds(&mixed, [0.0; 4], 1.0),
            Err(MixedRows { first: 4, other: 5 })
        );
        segment.finish();
        assert_eq!(delta.runs().len(), 1);
        assert_eq!(delta.runs()[0].bounds, [0.0, 0.0, 16.0, 12.0]);
        assert_eq!(
            delta.arena().len(),
            64,
            "the refused records are not copied"
        );
    }

    #[test]
    fn an_empty_segment_has_no_runs() {
        let mut delta = FrameDelta::new();
        delta.begin_segment(header(2, 0, 5)).finish();
        let write = delta.segments()[0];
        assert_eq!((write.run_count, write.order_key), (0, 5));
        assert!(delta.runs_of(&write).is_empty() && delta.arena().is_empty());
    }

    #[test]
    fn a_rewrite_in_the_same_delta_replaces_the_first() {
        let mut delta = FrameDelta::new();
        for tag in [1, 2] {
            let mut segment = delta.begin_segment(header(5, 0, tag.into()));
            segment.push(&[quad(tag)]);
            segment.finish();
        }
        assert_eq!(delta.segments().len(), 1);
        let write = delta.segments()[0];
        assert_eq!(write.order_key, 2);
        assert_eq!(delta.runs_of(&write)[0].row, 2);
    }

    #[test]
    fn a_remove_takes_a_replacing_write_of_its_generation() {
        // gen 1 is written over a live gen 0 without a removal, then
        // removed: nothing may stay drawn, so the removal of gen 1 must
        // take gen 0 too.
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(1, 1, 0));
        segment.push(&[quad(1)]);
        segment.finish();
        delta.remove_segment(seg(1, 1));
        assert!(delta.segments().is_empty());
        assert_eq!(delta.removed(), [seg(1, 1)]);
    }

    #[test]
    fn removes_keep_newer_writes_and_one_entry_per_index() {
        let mut delta = FrameDelta::new();
        for index in 0..3 {
            let mut segment = delta.begin_segment(header(index, 2, 0));
            segment.push(&[quad(index)]);
            segment.finish();
        }
        delta.remove_segment(seg(0, 2));
        delta.remove_segment(seg(0, 0));
        delta.remove_segment(seg(1, 1));
        delta.set_order_key(seg(2, 2), 9);
        delta.set_order_key(seg(2, 1), 4);
        delta.set_order_key(seg(7, 0), 3);
        delta.set_order_key(seg(7, 1), 4);
        delta.set_order_key(seg(7, 0), 5);
        let mut written: Vec<_> = delta
            .segments()
            .iter()
            .map(|w| (w.id.index(), w.order_key))
            .collect();
        written.sort_unstable();
        assert_eq!(written, [(1, 0), (2, 9)], "a stale remove keeps gen 2");
        assert_eq!(delta.removed(), [seg(0, 2), seg(1, 1)]);
        assert_eq!(
            delta.order_edits(),
            [OrderEdit {
                id: seg(7, 1),
                key: 4
            }]
        );
        // A removal drops an edit it covers, and a covered edit is refused.
        delta.remove_segment(seg(7, 1));
        delta.set_order_key(seg(7, 1), 6);
        assert!(delta.order_edits().is_empty());
        // A later write of an index takes over its pending edit.
        delta.set_order_key(seg(8, 0), 1);
        delta.begin_segment(header(8, 0, 11)).finish();
        assert!(delta.order_edits().is_empty());
    }

    fn edit(index: u32, generation: u32, key: u64) -> OrderEdit {
        OrderEdit {
            id: seg(index, generation),
            key,
        }
    }

    #[test]
    fn rekeys_keep_their_own_list_and_yield_to_writes_edits_and_removals() {
        let mut delta = FrameDelta::new();
        // Their own list, one entry an index, the newest key.
        delta.rekey_keeping_order(seg(1, 0), 5);
        delta.rekey_keeping_order(seg(1, 0), 6);
        delta.rekey_keeping_order(seg(2, 0), 7);
        assert_eq!(delta.rekeys(), [edit(1, 0, 6), edit(2, 0, 7)]);
        assert!(delta.order_edits().is_empty() && !delta.is_empty());
        // A write after a rekey keeps it; a rekey after a write is the
        // write's key and is kept beside it; one of another generation is
        // dropped.
        delta.begin_segment(header(1, 0, 6)).finish();
        delta.begin_segment(header(3, 0, 1)).finish();
        delta.rekey_keeping_order(seg(3, 0), 9);
        delta.begin_segment(header(6, 1, 1)).finish();
        delta.rekey_keeping_order(seg(6, 0), 4);
        let mut written: Vec<_> = delta
            .segments()
            .iter()
            .map(|w| (w.id.index(), w.order_key))
            .collect();
        written.sort_unstable();
        assert_eq!(written, [(1, 6), (3, 9), (6, 1)]);
        assert_eq!(
            delta.rekeys(),
            [edit(1, 0, 6), edit(2, 0, 7), edit(3, 0, 9)]
        );
        // An order edit replaces a rekey; a rekey after an edit is the
        // edit's key.
        delta.set_order_key(seg(2, 0), 8);
        assert_eq!(delta.rekeys(), [edit(1, 0, 6), edit(3, 0, 9)]);
        delta.rekey_keeping_order(seg(2, 0), 10);
        assert_eq!(delta.order_edits(), [edit(2, 0, 10)]);
        assert_eq!(delta.rekeys(), [edit(1, 0, 6), edit(3, 0, 9)]);
        // A removal drops a rekey it covers, and a covered rekey is refused.
        delta.rekey_keeping_order(seg(7, 0), 1);
        delta.remove_segment(seg(1, 0));
        delta.rekey_keeping_order(seg(1, 0), 11);
        assert_eq!(
            delta.rekeys(),
            [edit(7, 0, 1), edit(3, 0, 9)],
            "the moved entry kept"
        );
        // Of two generations, the newer one's entry stands, whichever verb.
        delta.rekey_keeping_order(seg(4, 1), 1);
        delta.rekey_keeping_order(seg(4, 0), 2);
        delta.set_order_key(seg(4, 0), 3);
        assert_eq!(
            delta.rekeys(),
            [edit(7, 0, 1), edit(3, 0, 9), edit(4, 1, 1)]
        );
        delta.set_order_key(seg(5, 0), 3);
        delta.rekey_keeping_order(seg(5, 1), 4);
        delta.set_order_key(seg(8, 1), 3);
        delta.rekey_keeping_order(seg(8, 0), 4);
        assert_eq!(delta.order_edits(), [edit(2, 0, 10), edit(8, 1, 3)]);
        assert_eq!(
            delta.rekeys(),
            [edit(7, 0, 1), edit(3, 0, 9), edit(4, 1, 1), edit(5, 1, 4)]
        );
        delta.reset();
        assert!(delta.is_empty());
        delta.rekey_keeping_order(seg(5, 0), 1);
        assert_eq!(delta.rekeys(), [edit(5, 0, 1)], "the index forgot");
    }

    /// An order edit of a written segment moves the write and drops a
    /// rekey kept beside it, whichever came first, unless the rekey is a
    /// newer generation's.
    #[test]
    fn an_order_edit_of_a_write_drops_the_rekey_beside_it() {
        let mut delta = FrameDelta::new();
        delta.rekey_keeping_order(seg(1, 0), 15);
        delta.begin_segment(header(1, 0, 15)).finish();
        delta.begin_segment(header(2, 0, 3)).finish();
        delta.rekey_keeping_order(seg(2, 0), 4);
        delta.rekey_keeping_order(seg(3, 1), 2);
        delta.begin_segment(header(3, 0, 1)).finish();
        assert_eq!(delta.rekeys().len(), 3, "each kept beside its write");
        delta.set_order_key(seg(1, 0), 20);
        delta.set_order_key(seg(2, 0), 5);
        delta.set_order_key(seg(3, 0), 6);
        let mut written: Vec<_> = delta
            .segments()
            .iter()
            .map(|w| (w.id.index(), w.order_key))
            .collect();
        written.sort_unstable();
        assert_eq!(written, [(1, 20), (2, 5), (3, 6)]);
        assert_eq!(
            delta.rekeys(),
            [edit(3, 1, 2)],
            "the newer generation's stays"
        );
        assert!(delta.order_edits().is_empty(), "the writes took the keys");
    }

    #[test]
    fn an_unfinished_segment_takes_its_bytes_back() {
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(0, 0, 0));
        segment.push(&[quad(1)]);
        drop(segment);
        assert!(delta.runs().is_empty() && delta.arena().is_empty() && delta.segments().is_empty());
    }

    #[test]
    fn rows_and_palette_writes() {
        let prop = PropId::new(3, 0).expect("24-bit index");
        let mut delta = FrameDelta::new();
        delta.write_row(prop, RowLocal::new(None, RowKind::Scroll));
        delta.write_row(
            prop,
            RowLocal::new(Some(RowIndex::test(1)), RowKind::Scroll),
        );
        assert_eq!(delta.rows().len(), 1);
        assert_eq!(delta.rows()[0].row.parent(), Some(RowIndex::test(1)));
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

    fn range(index: u32, generation: u32) -> RangeId {
        RangeId::new(index, generation).expect("24-bit index")
    }

    fn points(n: u32, value: f32) -> Vec<[f32; 2]> {
        (0..n).map(|i| [i as f32, value]).collect()
    }

    /// A shell reserves no range room until it first writes or frees a
    /// range: a window with no chart holds none. That first call takes the
    /// room its capacity names, and a reset keeps it.
    #[test]
    fn a_shell_takes_its_range_room_on_its_first_range() {
        let capacity = DeltaCapacity::STARTING;
        let room = |delta: &FrameDelta| {
            [
                delta.ranges.capacity(),
                delta.freed_ranges.capacity(),
                delta.index.ranges.capacity(),
            ]
        };
        let mut delta = FrameDelta::with_capacity(capacity);
        assert_eq!(room(&delta), [0; 3], "a new shell");
        let mut segment = delta.begin_segment(header(0, 0, 1));
        segment.push(&[quad(1)]);
        segment.finish();
        delta.write_row(
            PropId::new(1, 0).expect("24-bit index"),
            RowLocal::new(None, RowKind::Scroll),
        );
        delta.remove_segment(seg(3, 0));
        assert_eq!(room(&delta), [0; 3], "a chart-free frame");

        let plot = PropId::new(2, 1).expect("24-bit index");
        delta
            .write_range(range(5, 1), plot, 0.0, &points(4, 1.0), false)
            .expect("fits");
        let [writes, frees, indexes] = room(&delta);
        assert!(writes >= capacity.edits && frees >= capacity.edits && indexes >= capacity.ids);
        delta.reset();
        assert_eq!(room(&delta), [writes, frees, indexes], "a reset keeps it");

        let mut first_free = FrameDelta::with_capacity(capacity);
        first_free.free_range(range(5, 1));
        assert!(
            first_free.freed_ranges.capacity() >= capacity.edits,
            "a free takes it too"
        );
    }

    #[test]
    fn a_range_past_the_most_points_is_refused_and_writes_nothing() {
        let plot = PropId::new(2, 1).expect("24-bit index");
        let mut delta = FrameDelta::new();
        // Zeroed, so the pages are never touched: the length is refused first.
        let past = vec![[0.0_f32; 2]; RANGE_MAX_POINTS as usize + 1];
        assert_eq!(
            delta.write_range(range(5, 1), plot, 0.0, &past, false),
            Err(RangeTooLong { count: past.len() })
        );
        assert!(delta.ranges().is_empty());
        assert!(delta.arena().is_empty());
    }

    #[test]
    fn range_changes_are_one_test_that_follows_the_lists() {
        let plot = PropId::new(2, 1).expect("24-bit index");
        let mut delta = FrameDelta::new();
        assert!(!delta.has_range_changes() && delta.is_empty());
        delta
            .write_range(range(3, 1), plot, 0.0, &points(4, 1.0), false)
            .expect("fits");
        assert!(delta.has_range_changes() && !delta.is_empty());
        // A free of the written index drops the write and keeps the free.
        delta.free_range(range(3, 1));
        assert!(delta.ranges().is_empty() && delta.freed_ranges().len() == 1);
        assert!(delta.has_range_changes() && !delta.is_empty());
        delta.reset();
        assert!(!delta.has_range_changes() && delta.is_empty());
        assert!(delta.ranges().is_empty() && delta.freed_ranges().is_empty());
        delta.free_range(range(4, 2));
        assert!(delta.has_range_changes());
        delta.clear_changes();
        assert!(!delta.has_range_changes() && delta.freed_ranges().is_empty());
    }

    #[test]
    fn a_range_written_again_replaces_the_first_in_its_space_when_it_fits() {
        let plot = PropId::new(2, 1).expect("24-bit index");
        let mut delta = FrameDelta::new();
        delta
            .write_range(range(5, 1), plot, 100.0, &points(5, 1.0), false)
            .expect("fits");
        let first = delta.ranges()[0];
        assert_eq!(
            (first.count, first.room),
            (5, 6),
            "a push pads to two points"
        );
        let arena = delta.arena().len();
        delta
            .write_range(range(5, 1), plot, 50.0, &points(6, 2.0), true)
            .expect("fits");
        assert_eq!(delta.ranges().len(), 1);
        let write = delta.ranges()[0];
        assert_eq!(
            (write.offset, write.count, write.base_y, write.in_band),
            (first.offset, 6, 50.0, true),
            "six points fit the first write's space"
        );
        assert_eq!(delta.arena().len(), arena, "no bytes pushed");
        assert_eq!(delta.range_points(&write), points(6, 2.0));
        delta
            .write_range(range(5, 1), plot, 50.0, &points(7, 3.0), false)
            .expect("fits");
        let longer = delta.ranges()[0];
        assert!(longer.offset >= arena, "seven points do not fit: pushed");
        assert_eq!(delta.range_points(&longer), points(7, 3.0));
        delta
            .write_range(range(5, 0), plot, 0.0, &points(1, 9.0), false)
            .expect("fits");
        assert_eq!(delta.ranges()[0], longer, "an older generation is ignored");
        assert!(!delta.is_empty());
    }

    #[test]
    fn a_range_free_takes_writes_of_its_generation_and_keeps_newer_ones() {
        let plot = PropId::new(2, 1).expect("24-bit index");
        let mut delta = FrameDelta::new();
        delta
            .write_range(range(3, 1), plot, 0.0, &points(2, 1.0), false)
            .expect("fits");
        delta.free_range(range(3, 1));
        assert!(delta.ranges().is_empty());
        assert_eq!(delta.freed_ranges(), [range(3, 1)]);
        delta
            .write_range(range(3, 1), plot, 0.0, &points(2, 1.0), false)
            .expect("fits");
        assert!(
            delta.ranges().is_empty(),
            "a write not newer than the free is stale"
        );
        delta
            .write_range(range(3, 2), plot, 0.0, &points(2, 1.0), false)
            .expect("fits");
        assert_eq!(delta.ranges().len(), 1);
        assert!(
            delta.freed_ranges().is_empty(),
            "a newer write drops the free"
        );
        delta.free_range(range(3, 1));
        assert_eq!(
            delta.ranges().len(),
            1,
            "an older free keeps the newer write"
        );
        delta.free_range(range(3, 2));
        delta.free_range(range(3, 2));
        assert!(delta.ranges().is_empty());
        assert_eq!(delta.freed_ranges(), [range(3, 2)], "one free an index");
        delta.reset();
        assert!(delta.is_empty() && delta.freed_ranges().is_empty());
    }

    #[test]
    fn reset_empties_and_forgets_the_index() {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        delta.begin_segment(header(4, 0, 0)).finish();
        delta.remove_segment(seg(9, 1));
        delta.reset();
        assert!(delta.is_empty());
        delta.set_order_key(seg(9, 1), 2);
        assert_eq!(delta.order_edits().len(), 1, "the old removal is forgotten");
        assert!(delta.arena().capacity() >= ARENA_BUDGET_BYTES);
    }

    fn slot(index: u32, generation: u8) -> SlotRef {
        SlotRef::new(index, generation).expect("24-bit index")
    }

    fn key(word: u32) -> GlyphKeyBits {
        GlyphKeyBits::from_words([word, 0, 0, 0])
    }

    #[test]
    fn every_shell_holds_an_assignment_of_every_glyph_slot() {
        // A FULL delta's whole map fits any pooled shell, however small its
        // other capacities.
        let tiny = DeltaCapacity {
            arena_bytes: 0,
            segments: 0,
            runs: 0,
            edits: 0,
            ids: 0,
        };
        for capacity in [tiny, DeltaCapacity::STARTING] {
            let delta = FrameDelta::with_capacity(capacity);
            assert!(delta.slots.capacity() >= GLYPH_SLOTS as usize);
            assert!(delta.slot_index.holds_every_slot());
        }
        let bare = FrameDelta::new();
        assert_eq!(bare.slots.capacity(), 0, "a bare delta reserves nothing");
    }

    #[test]
    fn the_latest_assignment_of_a_slot_wins_in_place() {
        let mut delta = FrameDelta::new();
        delta.assign_slot(slot(7, 1), key(1)).expect("a glyph slot");
        delta.assign_slot(slot(8, 1), key(2)).expect("a glyph slot");
        delta.assign_slot(slot(7, 2), key(3)).expect("a glyph slot");
        assert_eq!(
            delta.slot_assignments(),
            [
                SlotAssign {
                    slot: slot(7, 2),
                    key: key(3)
                },
                SlotAssign {
                    slot: slot(8, 1),
                    key: key(2)
                },
            ]
        );
        assert!(!delta.is_empty());
        assert_eq!(delta.flags, DeltaFlags::EMPTY, "assigning sets no flag");
    }

    #[test]
    fn assignments_outside_the_glyph_range_or_at_generation_0_are_refused() {
        let mut delta = FrameDelta::new();
        assert_eq!(
            delta.assign_slot(slot(GLYPH_SLOTS, 1), key(1)),
            Err(SlotAssignError::OutOfRange { index: GLYPH_SLOTS })
        );
        assert_eq!(
            delta.assign_slot(slot(3, 0), key(1)),
            Err(SlotAssignError::NullGeneration { index: 3 })
        );
        assert!(delta.is_empty());
        delta
            .assign_slot(slot(GLYPH_SLOTS - 1, 255), key(1))
            .expect("the last glyph slot");
    }

    #[test]
    fn a_bare_shell_folds_assignments_while_its_list_has_room() {
        // A shell made by `new` and warmed by a few assignments: its index
        // covers every glyph slot, its list has a little room.
        let mut accumulated = FrameDelta::new();
        for index in 0..3 {
            accumulated
                .assign_slot(slot(index, 1), key(index))
                .expect("a glyph slot");
        }
        let capacity = accumulated.slots.capacity();
        let room = capacity - accumulated.slots.len();
        assert!(room > 0 && capacity < GLYPH_SLOTS as usize);
        let new_slots = |reset: bool, first: u32, count: usize| {
            let mut delta = FrameDelta::new();
            if reset {
                delta.reset_slots();
            }
            for index in first..first + count as u32 {
                delta
                    .assign_slot(slot(index, 1), key(index))
                    .expect("a glyph slot");
            }
            delta
        };
        // Exactly the room left: it folds in place.
        assert!(
            !accumulated
                .absorb_newer(&new_slots(false, 100, room))
                .overflowed
        );
        assert_eq!(accumulated.slots.len(), capacity);
        // A reset frees the list before the room check: a whole list's
        // worth of new slots folds.
        assert!(
            !accumulated
                .absorb_newer(&new_slots(true, 200, capacity))
                .overflowed
        );
        assert!(accumulated.flags.contains(DeltaFlags::SLOTS_RESET));
        assert_eq!(accumulated.slots.len(), capacity);
        // One slot past the room overflows instead of growing the list.
        assert!(
            accumulated
                .absorb_newer(&new_slots(false, 900, 1))
                .overflowed
        );
        assert_eq!(
            accumulated.slots.capacity(),
            capacity,
            "no fold grew the list"
        );
    }

    #[test]
    fn a_slot_reset_drops_the_assignments_before_it_only() {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        delta.assign_slot(slot(1, 1), key(1)).expect("a glyph slot");
        delta.write_row(
            PropId::new(2, 0).expect("24-bit index"),
            RowLocal::new(None, RowKind::Scroll),
        );
        delta.rekey_keeping_order(SegmentId::new(5, 0).expect("24-bit index"), 9);
        delta.reset_slots();
        assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
        assert!(delta.flags.resets_slots());
        assert!(delta.slot_assignments().is_empty());
        assert_eq!(delta.rows().len(), 1, "a slot reset keeps the rows");
        assert_eq!(delta.rekeys().len(), 1, "and the rekeys");
        delta.assign_slot(slot(1, 2), key(4)).expect("a glyph slot");
        assert_eq!(
            delta.slot_assignments(),
            [SlotAssign {
                slot: slot(1, 2),
                key: key(4)
            }],
            "the old assignment's position is forgotten"
        );
        delta.reset();
        assert!(delta.is_empty() && delta.slot_assignments().is_empty());
        assert!(DeltaFlags::FULL.resets_slots());
        assert!(!(DeltaFlags::PALETTE | DeltaFlags::OVERFLOWED).resets_slots());
    }

    /// A delta's runs and their bytes, as bits.
    type RunBits = ([u32; 4], u32, u32, u32, u32, u8, Vec<u8>);

    fn run_bits(delta: &FrameDelta) -> Vec<RunBits> {
        delta
            .runs()
            .iter()
            .map(|run| {
                (
                    run.bounds.map(f32::to_bits),
                    run.offset,
                    run.count,
                    run.row,
                    run.pad.to_bits(),
                    run.flags,
                    delta.run_bytes(run).to_vec(),
                )
            })
            .collect()
    }

    /// Quads of every variant, snapped or not, pixel-fixed or not, on
    /// ordered, unordered, -0, thin, NaN and infinite rects, among them
    /// outer shadows of NaN, negative and infinite sigma and spread.
    fn footprint_quads(row: RowIndex) -> Vec<QuadRec> {
        let rects = [
            [0.0, 0.0, 10.0, 10.0],
            [10.0, 10.0, 0.0, 0.0],
            [-0.0, -0.0, -0.0, -0.0],
            [0.0, 0.0, 10.0, 1.9],
            [0.0, 0.0, f32::NAN, 10.0],
            [f32::NEG_INFINITY, 0.0, f32::INFINITY, 3.0],
        ];
        let mut quads = Vec::new();
        for rect in rects {
            for common in [
                0,
                flags::SNAP,
                flags::PIXEL_FIXED,
                flags::SNAP | flags::PIXEL_FIXED,
            ] {
                let plain = QuadRec::new(rect, Paint::slot(1), row);
                quads.push(plain.with_common_flags(common));
                quads.push(plain.with_radii([2.0; 4]).with_common_flags(common));
                let gradient = plain.with_gradient(Paint::slot(2), 90.0);
                quads.push(gradient.with_common_flags(common));
                for (sigma, spread) in [
                    (2.0, 1.0),
                    (f32::NAN, 1.0),
                    (1.0, -8.0),
                    (f32::INFINITY, 0.0),
                ] {
                    let shadow = QuadRec::shadow(rect, Paint::slot(1), sigma, spread, row);
                    quads.push(shadow.with_common_flags(common));
                }
                let inset = QuadRec::inset_shadow(rect, Paint::slot(1), [1.0, 2.0], 3.0, 1.0, row);
                quads.push(inset.with_common_flags(common));
            }
        }
        quads
    }

    /// The runs and bytes of `push` into a segment: alone, after a run of
    /// its kind and row (which it extends), or after one of another row.
    fn pushed<R: Footprint>(
        lead: Option<R>,
        push: impl FnOnce(&mut SegmentRecorder<'_>),
    ) -> Vec<RunBits> {
        let mut delta = FrameDelta::new();
        let mut segment = delta.begin_segment(header(1, 1, 0));
        if let Some(lead) = lead {
            segment.push_one(&lead);
        }
        push(&mut segment);
        segment.finish();
        run_bits(&delta)
    }

    /// [`SegmentRecorder::push_finished`] of the run
    /// [`SegmentRecorder::push`] finished appends the runs and bytes `push`
    /// appends: each window of one to four of the quads above, and of
    /// lines of each cap, pushed alone and after a run of another row (a
    /// finished run is never pushed after one it would join). The run of a
    /// window less its first record (planted) has another footprint, which
    /// the debug check tells apart.
    #[test]
    fn a_finished_run_pushes_what_push_pushes() {
        fn check<R: Footprint + Copy + std::fmt::Debug>(records: &[R], lead: R) -> (usize, usize) {
            let (mut cases, mut planted_apart) = (0, 0);
            for n in 1..=4 {
                for window in records.windows(n) {
                    let mut first = FrameDelta::new();
                    let mut segment = first.begin_segment(header(1, 1, 0));
                    segment.push(window);
                    segment.finish();
                    let [run] = first.runs() else {
                        panic!("{window:?} is one run")
                    };
                    for lead in [None, Some(lead)] {
                        assert_eq!(
                            pushed(lead, |segment| segment.push_finished(window, *run)),
                            pushed(lead, |segment| segment.push(window)),
                            "{window:?} after {lead:?}"
                        );
                        cases += 1;
                    }
                    let kept = RunFootprint {
                        bounds: run.bounds,
                        pad: run.pad,
                        flags: run.flags,
                    };
                    assert_eq!(
                        RunFootprint::of(window).map(RunFootprint::bits),
                        Some(kept.bits()),
                        "{window:?}: the run push finished has the footprint of its records"
                    );
                    if let Some(planted) = RunFootprint::of(&window[1..]) {
                        planted_apart += usize::from(planted.bits() != kept.bits());
                    }
                }
            }
            (cases, planted_apart)
        }
        let (row, other) = (RowIndex::test(3), RowIndex::test(4));
        let quads = footprint_quads(row);
        let lead = QuadRec::new([1.0, 1.0, 2.0, 2.0], Paint::slot(1), other);
        let (cases, planted_apart) = check(&quads, lead);
        assert_eq!(cases, 2 * (4 * quads.len() - 6));
        assert!(planted_apart > 0, "the planted footprint is told apart");
        let mut lines = Vec::new();
        for cap in [LineCap::Butt, LineCap::Square, LineCap::Round] {
            for common in [0, flags::SNAP, flags::PIXEL_FIXED] {
                let line = LineRec::new([0.0, -0.0], [8.0, 3.0], 2.0, Paint::slot(1), row);
                lines.push(line.with_cap(cap).with_common_flags(common));
            }
        }
        let lead = LineRec::new([0.0; 2], [1.0, 0.0], 1.0, Paint::slot(1), other);
        let (cases, planted_apart) = check(&lines, lead);
        assert_eq!(cases, 2 * (4 * lines.len() - 6));
        assert!(planted_apart > 0, "the planted footprint is told apart");
    }

    /// The recorder's push (the NEON fold on aarch64) gives the footprint
    /// [`RunFootprint::of`] (the scalar fold) gives, bit for bit, for runs
    /// of two and three records of every kind with a footprint, whose
    /// records carry a signaling NaN, a quiet NaN or -0 in one geometry
    /// word or in all of them, with no flag and with each flag bit. The
    /// NEON fold takes its operands as they come, so this pins that every
    /// local box and pad reaches it quiet; its control is
    /// `footprint::tests::a_signaling_nan_folded_raw_is_told_apart`.
    #[test]
    fn a_push_folds_nans_as_the_scalar_footprint_does() {
        use crate::{EffectRec, EmitterRec, ImageRec, SpriteRec};
        const ODD: [u32; 6] = [
            0x7fa0_0000,
            0xffa0_0000,
            0x7f80_0001,
            0x7fc0_0000,
            0xffc0_0123,
            0x8000_0000,
        ];
        type Foot = ([u32; 4], u32, u8);
        /// Every geometry word `fill`, or `odd` where `at` says; then the
        /// row (1) and `flags`, a record's last two words.
        fn make<R: Footprint>(fill: u32, odd: u32, at: impl Fn(usize) -> bool, flags: u32) -> R {
            let mut record = R::zeroed();
            let words: &mut [u32] = bytemuck::cast_slice_mut(bytemuck::bytes_of_mut(&mut record));
            let geometry = words.len() - 2;
            for (index, word) in words[..geometry].iter_mut().enumerate() {
                *word = if at(index) { odd } else { fill };
            }
            words[geometry] = 1;
            words[geometry + 1] = flags;
            assert_eq!(record.row(), 1, "a record's row is its last word but one");
            record
        }
        fn check<R: Footprint + std::fmt::Debug>(delta: &mut FrameDelta) -> usize {
            let geometry = size_of::<R>() / 4 - 2;
            let mut cases = 0;
            for flags in std::iter::once(0).chain((0..32).map(|bit| 1 << bit)) {
                for fill in [0x3fc0_0000, 0xc0a0_0000] {
                    let plain: R = make(fill ^ 0x0010_0000, 0, |_| false, flags);
                    for at in (0..geometry).map(Some).chain([None]) {
                        for odd in ODD {
                            let odd: R =
                                make(fill, odd, |index| at.is_none_or(|at| at == index), flags);
                            for records in [
                                &[odd, plain][..],
                                &[plain, odd],
                                &[odd, odd, plain],
                                &[plain, odd, odd],
                                &[odd, plain, odd],
                            ] {
                                let want: Option<Foot> = RunFootprint::of(records).map(|foot| {
                                    (
                                        foot.bounds.map(f32::to_bits),
                                        foot.pad.to_bits(),
                                        foot.flags,
                                    )
                                });
                                assert!(want.is_some(), "the records share a row");
                                delta.reset();
                                let mut segment = delta.begin_segment(header(1, 1, 0));
                                segment.push(records);
                                segment.finish();
                                let got: Vec<Foot> = delta
                                    .runs()
                                    .iter()
                                    .map(|run| {
                                        (run.bounds.map(f32::to_bits), run.pad.to_bits(), run.flags)
                                    })
                                    .collect();
                                assert_eq!(got, Vec::from_iter(want), "{records:?}");
                                cases += 1;
                            }
                        }
                    }
                }
            }
            cases
        }
        let mut delta = FrameDelta::new();
        let cases = check::<QuadRec>(&mut delta)
            + check::<LineRec>(&mut delta)
            + check::<SpriteRec>(&mut delta)
            + check::<ImageRec>(&mut delta)
            + check::<EffectRec>(&mut delta)
            + check::<EmitterRec>(&mut delta);
        let words = [
            QuadRec::SIZE,
            LineRec::SIZE,
            SpriteRec::SIZE,
            ImageRec::SIZE,
            EffectRec::SIZE,
            EmitterRec::SIZE,
        ]
        .map(|size| size / 4 - 1)
        .iter()
        .sum::<usize>();
        assert_eq!(cases, 33 * 2 * words * ODD.len() * 5);
    }

    #[test]
    fn records_of_two_rows_or_none_have_no_run_footprint() {
        let quad = |row| QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), row);
        let (row, other) = (RowIndex::test(3), RowIndex::test(4));
        assert_eq!(RunFootprint::of::<QuadRec>(&[]), None);
        assert_eq!(RunFootprint::of(&[quad(row), quad(row), quad(other)]), None);
        assert!(RunFootprint::of(&[quad(row), quad(row)]).is_some());
    }

    /// A segment of quads in two rows (split into a run a row), lines, a
    /// glyph run with its given bounds and quads again, replayed run by
    /// run as finished with each run's bytes: the same runs at the same
    /// offsets, and the same arena bytes. A replay of the runs in another
    /// order is told apart (the positive control).
    #[test]
    fn finished_runs_push_again_as_they_were() {
        use crate::{GlyphRec, SlotRef};
        let quad = |x: f32, row| QuadRec::new([x, 0.0, x + 2.0, 3.0], Paint::slot(1), row);
        let (row, other) = (RowIndex::test(3), RowIndex::test(4));
        let line = LineRec::new([0.0; 2], [5.0, 1.0], 1.5, Paint::slot(2), row);
        let slot = SlotRef::new(1, 1).expect("fits");
        let glyph = GlyphRec::new([0.0, 10.0], slot, Paint::slot(1), row);
        let mut first = FrameDelta::new();
        let mut segment = first.begin_segment(header(1, 1, 7));
        segment.push(&[quad(0.0, row), quad(4.0, row), quad(-2.0, other)]);
        segment.push(&[line; 3]);
        segment
            .push_with_bounds(&[glyph; 2], [0.0, 0.0, 16.0, 12.0], 0.5)
            .expect("one row");
        segment.push(&[quad(9.0, row)]);
        segment.finish();
        let runs = first.runs().to_vec();
        assert_eq!(runs.len(), 5, "anchor: a run a row, lines, glyphs, quads");
        let replay = |order: &[usize]| {
            let mut again = FrameDelta::new();
            let mut segment = again.begin_segment(header(1, 1, 7));
            for &at in order {
                let run = runs[at];
                segment.push_finished(first.run_bytes(&run), run);
            }
            segment.finish();
            again
        };
        let again = replay(&[0, 1, 2, 3, 4]);
        assert_eq!(again.runs(), first.runs());
        assert_eq!(again.segments(), first.segments());
        assert_eq!(again.arena().as_bytes(), first.arena().as_bytes());
        let swapped = replay(&[0, 1, 3, 2, 4]);
        assert_ne!(swapped.arena().as_bytes(), first.arena().as_bytes());
    }

    /// A finished run whose bytes are not `run.count` records of its kind
    /// in length (a record short, a record over, records of another kind's
    /// size), or that holds no record, panics in every build: a renderer
    /// would read the next run's records, or bytes past the arena, as its
    /// own. Its own bytes push.
    #[test]
    fn a_finished_run_of_another_length_panics_in_every_build() {
        let row = RowIndex::test(3);
        let quads = [QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), row); 3];
        let lines = [LineRec::new([0.0; 2], [5.0, 1.0], 1.5, Paint::slot(2), row); 2];
        let mut first = FrameDelta::new();
        let mut segment = first.begin_segment(header(1, 1, 0));
        segment.push(&quads[..2]);
        segment.finish();
        let run = first.runs()[0];
        assert_eq!((run.kind, run.count), (KindId::Quad, 2), "anchor");
        let push = |bytes: &[u8], run: Run| {
            std::panic::catch_unwind(|| {
                let mut again = FrameDelta::new();
                let mut segment = again.begin_segment(header(1, 1, 0));
                segment.push_finished(bytes, run);
                segment.finish();
            })
            .map_err(|panic| panic.downcast_ref::<String>().cloned().unwrap_or_default())
        };
        let bytes: &[u8] = bytemuck::cast_slice(&quads);
        assert_eq!(push(&bytes[..96], run), Ok(()), "its own bytes");
        for (case, bytes, run, message) in [
            (
                "a record short",
                &bytes[..48],
                run,
                "48 bytes are not the 2 Quad records of a finished run",
            ),
            (
                "a record over",
                bytes,
                run,
                "144 bytes are not the 2 Quad records of a finished run",
            ),
            (
                "another kind's",
                bytemuck::cast_slice(&lines),
                run,
                "64 bytes are not the 2 Quad records of a finished run",
            ),
            (
                "no record",
                &bytes[..0],
                Run { count: 0, ..run },
                "a finished run holds one record or more, not 0 Quad records in 0 bytes",
            ),
        ] {
            assert_eq!(push(bytes, run), Err(message.to_owned()), "{case}");
        }
    }

    /// A finished run that continues the run before it (one the recorder
    /// would have joined) is caught in debug builds.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "continues the run before it")]
    fn a_finished_run_that_continues_the_last_is_caught_in_debug_builds() {
        let quads = [QuadRec::new([0.0, 0.0, 1.0, 1.0], Paint::slot(1), RowIndex::test(3)); 2];
        let mut first = FrameDelta::new();
        let mut segment = first.begin_segment(header(1, 1, 0));
        segment.push(&quads);
        segment.finish();
        let run = first.runs()[0];
        let mut again = FrameDelta::new();
        let mut segment = again.begin_segment(header(1, 1, 0));
        segment.push_finished(&quads, run);
        segment.push_finished(&quads, run);
    }

    /// A finished run whose bytes are not its records (a stale or
    /// misplaced copy) is caught in debug builds.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "is not the run of these records")]
    fn a_finished_run_of_other_records_is_caught_in_debug_builds() {
        let quad = |x1| QuadRec::new([0.0, 0.0, x1, 1.0], Paint::slot(1), RowIndex::test(3));
        let mut first = FrameDelta::new();
        let mut segment = first.begin_segment(header(1, 1, 0));
        segment.push(&[quad(1.0)]);
        segment.finish();
        let run = first.runs()[0];
        let mut again = FrameDelta::new();
        let mut segment = again.begin_segment(header(1, 1, 0));
        segment.push_finished(&[quad(2.0)], run);
    }

    /// A finished glyph run whose bytes are of another row (a copy a block
    /// or two off reads as one) is caught in debug builds.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "is not the run of these records")]
    fn a_finished_glyph_run_of_another_row_is_caught_in_debug_builds() {
        use crate::{GlyphRec, SlotRef};
        let slot = SlotRef::new(1, 1).expect("fits");
        let glyph = |row| GlyphRec::new([0.0, 10.0], slot, Paint::slot(1), row);
        let mut first = FrameDelta::new();
        let mut segment = first.begin_segment(header(1, 1, 0));
        segment
            .push_with_bounds(&[glyph(RowIndex::test(3))], [0.0, 0.0, 8.0, 12.0], 0.5)
            .expect("one row");
        segment.finish();
        let run = first.runs()[0];
        let mut again = FrameDelta::new();
        let mut segment = again.begin_segment(header(1, 1, 0));
        segment.push_finished(&[glyph(RowIndex::test(4))], run);
    }
}
