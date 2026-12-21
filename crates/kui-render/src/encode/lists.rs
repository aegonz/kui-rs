//! Draw lists: the painter list cut into one order list per layer and
//! kind, and the draws that read them.
//!
//! Within an epoch (the runs between two effect barriers) the draws go
//! layer by layer, and within a layer kind by kind ([`DRAWN`]'s order).
//! Each (layer, kind) bucket is one list of record indices in painter's
//! order, drawn by one `vs_ordered` draw. A **direct unit** (one segment's
//! consecutive runs of one kind and layer whose records lie back to back,
//! at least `direct_min` of them) is drawn by `vs_direct` at its block
//! instead, and splits its bucket's list where it falls: the entries before
//! it, the unit, the entries after it. The lists are built in two passes
//! over the painter list (the units and each bucket's count, then the
//! scatter; a third counts the sub-lists when there are units), into a
//! scratch list sized once at the order ring's region.
//!
//! The per-run list ([`Lists::per_run`]) draws every run directly in
//! painter's order: the test-only reference renderer, and (merging runs
//! whose records follow each other) the fallback when the order lists do
//! not fit a ring region that can grow no more.
//!
//! **Slim and full.** Quads have two pipelines: a slim one for the quads
//! most records are (rects with a flat fill, outer shadows: the renderer's
//! paths before inset shadows and gradients), and a full one that draws
//! every quad. Glyphs have two as well: the plain one (coverage rasters,
//! text's) as slim and the colour one (RGBA rasters too) as full. A painter
//! entry is slim when every record of its run is
//! (`kui_records::Run::SLIM`); lines' entries are, with one pipeline. A
//! sub-list or a direct unit is drawn slim when all its
//! entries are, else full. A bucket whose stretch between direct units
//! holds a full entry is drawn full, but for each block of consecutive slim
//! entries there of at least [`Split::slim_min`] records: such a block is
//! a sub-list of its own, drawn slim, cut out by **markers** (units of no
//! records at the block's ends, which draw nothing and only split the
//! list). So painter's order holds, and a page of short slim blocks between
//! full ones stays one draw; a bucket with no full entry is one slim draw.
//! A build over a painter list with no full entry (the store counts them)
//! does none of this work: every sub-list is slim.
//!
//! **Pieces.** A patch moves no entry between sub-lists, but it may cut a
//! sub-list's draw into pieces: draws over consecutive stretches of its
//! slots, slim and full in turn. An entry that turns full in a slim piece
//! cuts it around its span (slim before it, full over it, slim after it);
//! a slim remainder shorter than [`Split::slim_min`] records would be (the
//! slots of that many with a build's most slack) stays in the full piece,
//! as a build keeps short slim blocks in their full sub-list, and the full
//! piece then takes in the full one beyond it. An entry that turns slim
//! leaves its full piece: past the nearest full entries on either side,
//! what holds none turns slim, so a piece left with none joins the slim
//! pieces beside it, and one splits where a slim gap that long opens. Each
//! full piece holds a full entry, so a patch adds at most two draws per
//! full piece. A slim piece holds that many slots when it is made, so
//! flips alone cut a sub-list into at most two pieces per `slim_min` of its
//! slots, as many as a build's markers would; a grow may shrink a slim
//! piece later, and a patch that finds no room for its draws builds again
//! ([`Patch::Spans`]). No slot is written either way, and a page built
//! with no full entry (one sub-list per bucket) takes the same path. The
//! next build cuts slim blocks out again. Pieces and sub-lists of one class
//! side by side draw as one (the record merges them).
//!
//! **Series pipelines.** Series draws have three pipelines (a line, an
//! area, an area with a line on top), by index: [`PRun::pipe`]. While the store holds
//! series draws, a build puts a marker before each ordered series entry
//! whose pipe differs from the one before it in its bucket's stretch, and
//! a direct unit holds one pipe, so each sub-list and unit draws with its
//! pipeline in painter's order: each pipeline change in a bucket costs
//! one more draw. A frame that changes a run's pipeline is structural (the
//! lists are built again, never patched), and a build while the store
//! holds none reads no pipeline index: every series draw would take the pipeline
//! that draws them all.
//!
//! **Patching.** A build *with spans* gives each ordered entry a span of
//! its sub-list: its first slot and a capacity of at least its records,
//! the spare slots holding [`SKIP`], which `vs_ordered` draws as nothing
//! (the test lives in `common.wgsl`). It spreads slack over every sub-list
//! by its records (a quarter of the instances, or what the ring region has
//! free when that is less), at least one slot to each sub-list of a split
//! build while the region has room past that (a run cut out full, held
//! while its records grow, patches), and notes each slot's entry. A frame
//! that changes only entries' first records or counts then patches the lists
//! ([`Lists::patch`]): an entry whose records fit its span is rewritten
//! there; one that outgrows it takes the spare slots of the entries after
//! it in its sub-list, which move right as far as it needs (else those of
//! the entries before it, which move left), never past the sub-list's ends.
//! Painter's order inside a list is kept, and the slots a list holds do
//! not change; its draws change only as **Pieces** says (a class flip cuts
//! or joins them, and a grow moves their bounds with the entries that start
//! them). A build after a structural or layer change is
//! exact: no slack and no spans, so it costs what a build without them
//! does. A frame that changes only addresses and cannot patch builds with
//! spans, so the next such frame finds room ([`Patch::Spans`]), unless an
//! entry it changes is in a segment with `direct_min` or more records of
//! its kind: no slack lets a patch take that entry (a direct unit may be
//! made or broken), so the frame builds exactly ([`Patch::Exact`]).

use std::ops::Range;

use super::SLIM_MIN;
use crate::kinds::{ALL_KINDS, CHART_FREE, DRAWN, QUAD_SLOT, SERIES};
use crate::store::{BARRIER, MAX_RECORDS, PRun};

/// The size of the per-kind arrays: every drawn kind. The buckets walk
/// [`Lists::kinds`] of them.
const S: usize = DRAWN.len();

/// [`Lists::sub_item`] of a sub-list with no draw.
const NO_ITEM: u32 = u32::MAX;

/// [`Lists::starts`] of a draw that is no sub-list's piece.
const NO_ENTRY: u32 = u32::MAX;

/// An order-list slot that draws nothing: spare room in a span. Record
/// indices stay below [`MAX_RECORDS`], so no record is `SKIP`; bit 31 stays
/// free for the wrap rows of ring-retained containers.
pub(crate) const SKIP: u32 = 0x4000_0000;
const _: () = assert!(MAX_RECORDS <= SKIP, "no record index is SKIP");

/// The top bit of [`Lists::sub_full`]: the sub-list held an entry with
/// [`PRun::INSET`] when its lists were built. Packed so a build keeps one
/// vector and one register per sub-list; the low 31 bits carry the sub-list's
/// full-entry count (for builds with spans) or a non-zero flag (for exact
/// builds), well below `SUB_INSET`. A patch updates only the low bits and
/// keeps this bit ([`Item::is_inset`]).
const SUB_INSET: u32 = 1 << 31;
/// Mask for the full-entry count / flag in [`Lists::sub_full`].
const SUB_FULL_COUNT: u32 = !SUB_INSET;
const _: () = assert!(
    MAX_RECORDS < SUB_INSET,
    "a sub-list's full count leaves its top bit"
);

/// A build with spans spreads slack of one slot per this many ordered
/// instances (a quarter), or what the ring region has free when less.
const SLACK_PER: u64 = 4;
/// The most entries a grow moves, on one side, to find the spare slots it
/// needs.
const REACH: usize = 64;
/// Spare slots a sub-list may hold before more than half spare makes the
/// frame build again: a small list's spare slots cost nothing worth one.
const SPARE_FLOOR: u32 = 64;
/// The most rewritten ranges a staged patch writes; past them its list
/// goes whole to a free region.
pub(crate) const STAGED_RANGES: usize = 64;
/// The fewest slots a staged write holds: 16 bytes.
const STAGED_SLOTS: u32 = 4;

/// One step of the encode: a draw, or an effect barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Item {
    /// The kind's slot in [`DRAWN`], or [`BARRIER`].
    pub(crate) slot: u8,
    /// The series pipeline index it draws with ([`PRun::pipe`]); 0 for the
    /// other kinds.
    pub(crate) pipe: u8,
    /// Packed draw flags ([`Self::ORDERED`], [`Self::FULL`], [`Self::INSET`]):
    /// keeps `Item` at 12 bytes instead of padding to 16.
    flags: u8,
    pub(crate) first: u32,
    pub(crate) count: u32,
}

const _: () = assert!(size_of::<Item>() == 12, "Item stays 12 bytes");

impl Item {
    /// Reads the order list (`first` is a position in it), else the kind's
    /// slab directly (`first` is a record).
    const ORDERED: u8 = 1 << 0;
    /// Drawn by the kind's full pipeline: some record may need it (for
    /// glyphs, the colour pipeline). Lines have only one.
    const FULL: u8 = 1 << 1;
    /// A full quad draw that holds an inset shadow (an entry's
    /// [`PRun::INSET`]): drawn with the inset strip, ten vertices a record
    /// ([`crate::gpu::Pass::draw_hollow`]), which leaves an inset's
    /// untouched interior out. Either strip gives the same pixels, so a
    /// patch never counts it again: a stale flag costs time, never a pixel.
    const INSET: u8 = 1 << 2;
    /// The flag bits that select the bound pipeline (`ORDERED | FULL`).
    const PIPE_FLAGS: u8 = Self::ORDERED | Self::FULL;

    const BARRIER: Self = Self {
        slot: BARRIER,
        pipe: 0,
        flags: 0,
        first: 0,
        count: 0,
    };

    #[inline]
    pub(crate) const fn new(
        slot: u8,
        ordered: bool,
        full: bool,
        pipe: u8,
        inset: bool,
        first: u32,
        count: u32,
    ) -> Self {
        let flags = (ordered as u8) | ((full as u8) << 1) | ((inset as u8) << 2);
        Self {
            slot,
            pipe,
            flags,
            first,
            count,
        }
    }

    #[inline]
    pub(crate) const fn is_ordered(self) -> bool {
        self.flags & Self::ORDERED != 0
    }

    #[inline]
    pub(crate) const fn is_full(self) -> bool {
        self.flags & Self::FULL != 0
    }

    #[inline]
    pub(crate) const fn is_inset(self) -> bool {
        self.flags & Self::INSET != 0
    }

    #[cfg(feature = "testing")]
    #[inline]
    pub(crate) const fn set_inset(&mut self, inset: bool) {
        if inset {
            self.flags |= Self::INSET;
        } else {
            self.flags &= !Self::INSET;
        }
    }

    #[inline]
    pub(crate) const fn or_inset(&mut self, inset: bool) {
        self.flags |= (inset as u8) << 2;
    }

    #[inline]
    const fn with_class(self, full: bool, inset: bool, first: u32, count: u32) -> Self {
        let flags = (self.flags & Self::ORDERED) | ((full as u8) << 1) | ((inset as u8) << 2);
        Self {
            flags,
            first,
            count,
            ..self
        }
    }

    /// `(slot, pipe, ordered|full)`: what selects the bound pipeline.
    #[inline]
    pub(crate) const fn pipeline_key(self) -> (u8, u8, u8) {
        (self.slot, self.pipe, self.flags & Self::PIPE_FLAGS)
    }
}

/// A direct unit, or a marker: a unit of no records that only splits its
/// bucket's list.
#[derive(Debug, Clone, Copy)]
struct Unit {
    bucket: u32,
    /// Its first painter entry, and one past its last (a marker: both the
    /// entry it splits the list before).
    start: u32,
    end: u32,
    /// Its records.
    first: u32,
    count: u32,
    /// Its place among its bucket's units.
    rank: u32,
    /// Union of its entries' [`PRun::class`] (`0`: every entry is slim;
    /// [`PRun::INSET`]: an entry may hold an inset shadow).
    class: u8,
    /// Its entries' series pipeline index (they share one); 0 for the
    /// other kinds.
    pipe: u8,
}

impl Unit {
    /// A marker before painter entry `at`, in `bucket`.
    const fn marker(bucket: u32, at: u32) -> Self {
        Self {
            bucket,
            start: at,
            end: at,
            first: 0,
            count: 0,
            rank: 0,
            class: PRun::SLIM,
            pipe: 0,
        }
    }
}

/// [`Lists::last_pipe`] of a bucket whose stretch holds no ordered series
/// entry yet.
const NO_PIPE: u8 = u8::MAX;

/// How the lists split a bucket between a kind's slim and full pipelines
/// (quads', and glyphs' plain and colour ones).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Split {
    /// The fewest records a slim block between full entries holds to be
    /// drawn slim on its own ([`SLIM_MIN`]).
    pub(crate) slim_min: u32,
    /// Off, every draw is full: tests compare the two pipelines' pixels.
    /// Every full quad draw then takes the inset strip, as no entry's
    /// inset is counted.
    pub(crate) slim: bool,
    /// A full quad draw that holds an inset shadow takes the inset strip
    /// ([`Item::is_inset`]). Off, every quad draw takes the 4-vertex strip:
    /// tests compare the two strips' pixels.
    pub(crate) hollow: bool,
}

impl Default for Split {
    fn default() -> Self {
        Self {
            slim_min: SLIM_MIN,
            slim: true,
            hollow: true,
        }
    }
}

/// A bucket's open block of slim entries, in the first pass.
#[derive(Debug, Clone, Copy)]
struct Block {
    /// Its first painter entry, or [`Block::NONE`]: the bucket's last
    /// entry was full, or its stretch has none yet.
    start: u32,
    /// Its records.
    held: u32,
    /// The stretch (the bucket's entries since its last direct unit) holds
    /// a full entry, before the block.
    after_full: bool,
}

impl Block {
    const NONE: u32 = u32::MAX;
    const EMPTY: Self = Self {
        start: Self::NONE,
        held: 0,
        after_full: false,
    };

    /// Entry `at` of `count` records, `slim` or not, joins the stretch of
    /// `bucket`: a full one ends the block, which is cut out with markers
    /// when it holds `slim_min` records. Whether it pushed a marker.
    fn step(
        &mut self,
        units: &mut Vec<Unit>,
        bucket: u32,
        (at, count, slim): (u32, u32, bool),
        slim_min: u32,
    ) -> bool {
        if slim {
            if self.start == Self::NONE {
                (self.start, self.held) = (at, 0);
            }
            self.held = self.held.saturating_add(count);
            return false;
        }
        let cut = self.start != Self::NONE && self.held >= slim_min;
        if cut {
            if self.after_full {
                units.push(Unit::marker(bucket, self.start));
            }
            units.push(Unit::marker(bucket, at));
        }
        *self = Self {
            after_full: true,
            ..Self::EMPTY
        };
        cut
    }

    /// The stretch of `bucket` ends (a direct unit, or the painter list's
    /// end): its last block is cut out when it holds `slim_min` records
    /// after a full entry. Whether it pushed a marker.
    fn close(&mut self, units: &mut Vec<Unit>, bucket: u32, slim_min: u32) -> bool {
        let cut = self.after_full && self.start != Self::NONE && self.held >= slim_min;
        if cut {
            units.push(Unit::marker(bucket, self.start));
        }
        *self = Self::EMPTY;
        cut
    }
}

/// What [`Lists::patch`] did, else how the lists are to be built again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Patch {
    /// The lists are patched.
    Done,
    /// Built again with spans: the lists had no spans, or no room, for the
    /// frame's changes, and slack may give the next such frame the room.
    Spans,
    /// Built again exactly: an entry changed is in a segment holding
    /// `direct_min` records of its kind, which no patch takes however much
    /// slack the lists hold.
    Exact,
}

/// An ordered entry's place in its sub-list, from a build with spans.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Span {
    /// Its first slot.
    pos: u32,
    /// Its slots: the records it holds, then spare ones holding [`SKIP`].
    cap: u32,
    /// The records it holds.
    held: u32,
    /// Its sub-list, and in the top bit ([`Span::FULL`]) whether it is
    /// counted full: its class as the lists last placed it. Packed so a
    /// span stays 16 bytes, four to a cache line, for the patch's scattered
    /// reads.
    sub: u32,
}

impl Span {
    /// The bit of [`Span::sub`] that counts the entry full.
    const FULL: u32 = 1 << 31;

    /// Its sub-list.
    const fn sub(self) -> usize {
        (self.sub & !Self::FULL) as usize
    }

    /// Its sub-list counts it full.
    const fn full(self) -> bool {
        self.sub & Self::FULL != 0
    }
}

/// The order list and the draws, built again when the painter list's
/// structure or layers change, and patched when only its entries'
/// addresses do (when built with spans).
#[derive(Debug, Default)]
pub(crate) struct Lists {
    /// Record indices, list by list; [`SKIP`] in spare slots.
    pub(crate) order: Vec<u32>,
    pub(crate) items: Vec<Item>,
    /// Per epoch: its first bucket.
    epoch_base: Vec<u32>,
    /// Direct units and markers in painter's order, and their indices by
    /// bucket.
    units: Vec<Unit>,
    by_bucket: Vec<u32>,
    /// Of [`Self::units`], the direct units; the others are markers.
    direct: usize,
    /// Per bucket, in the first pass: its open slim block.
    blocks: Vec<Block>,
    /// Per bucket: its first sub-list and its units.
    sub_base: Vec<u32>,
    unit_count: Vec<u32>,
    /// Per bucket, while scanning: units passed.
    passed: Vec<u32>,
    /// Per sub-list: instances (slots, with spans), then its next position
    /// while scattering, and one past its last.
    counts: Vec<u32>,
    offsets: Vec<u32>,
    ends: Vec<u32>,
    /// Built with spans: a frame that changes only addresses may patch.
    patchable: bool,
    /// The records the order list holds: its slots less the spare ones.
    held: u32,
    /// Per painter entry: its span, valid while [`Self::owner`] names the
    /// entry at the span's first slot.
    spans: Vec<Span>,
    /// Per slot: the painter entry whose span holds it.
    owner: Vec<u32>,
    /// Per sub-list: the records it holds, and its kind's slot.
    live: Vec<u32>,
    sub_slot: Vec<u8>,
    /// Per sub-list: its entries counted full in the low 31 bits (with spans,
    /// each noted in its span; exact builds set a non-zero bit), and
    /// [`SUB_INSET`] in bit 31 when an entry may hold an inset shadow. A
    /// build draws it slim with low bits 0, else full; a patch counts its
    /// entries again once its loop is done ([`Self::reclass`]) and keeps
    /// [`SUB_INSET`] untouched.
    sub_full: Vec<u32>,
    /// Built with [`Self::pipes`], per sub-list: its entries' series
    /// pipeline index.
    sub_pipe: Vec<u8>,
    /// The last build read series pipeline indexes: the store held series
    /// draws.
    pipes: bool,
    /// With pipes, the ordered series entries with records the first pass
    /// met: the pipe markers room is held for. A later build over the same
    /// entries stays within the units and markers held together: each
    /// direct series unit it breaks frees a unit and adds at most one
    /// ordered series entry.
    series_ordered: usize,
    /// Per bucket, in the first pass with pipes: the pipeline index of the
    /// last ordered series entry of its stretch, or [`NO_PIPE`].
    last_pipe: Vec<u8>,
    /// Per sub-list: its first draw's index in [`Self::items`], or
    /// [`NO_ITEM`] when it holds no slot. A build draws each in one piece.
    sub_item: Vec<u32>,
    /// Built with spans, per draw: of a sub-list's piece, the painter entry
    /// whose span starts it (a grow moves the entry, and the piece's first
    /// slot follows it); [`NO_ENTRY`] for the others.
    starts: Vec<u32>,
    /// The pieces a patch cut, past one per sub-list.
    extra: u32,
    /// The sub-lists drawn in more than one piece lie in this range, which
    /// each cut widens: [`Self::follow`] walks only it. Empty with
    /// [`Self::extra`] 0.
    cut: Range<usize>,
    /// Cuts and joins that found no room for their draws, so their frames
    /// built again (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) no_room: u32,
    /// Patches whose pieces followed a grow's moves (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) follows: u32,
    /// The patch changed an entry's class.
    reclassed: bool,
    /// Per sub-list, while scattering with spans: records placed so far.
    filled: Vec<u32>,
    /// The slot ranges (`start..end`) the frame's patch rewrote.
    pub(crate) dirty: Vec<(u32, u32)>,
    /// A grow's moved entries: each with its new first slot and capacity.
    chain: Vec<(u32, u32, u32)>,
    /// Never built with spans (the damage lists): no room is made for them.
    no_spans: bool,
    /// How buckets split between the slim and full pipelines.
    split: Split,
}

/// What a walk over the painter list reads: the direct units, each epoch's
/// first bucket and each bucket's first sub-list; and per bucket, the units
/// passed so far.
struct Walk<'a> {
    /// The kinds a layer's buckets hold ([`Lists::kinds`]).
    kinds: u32,
    units: &'a [Unit],
    epoch_base: &'a [u32],
    sub_base: &'a [u32],
    passed: &'a mut Vec<u32>,
}

/// The bucket of layer `layer`, kind `slot`, in the epoch whose first
/// bucket is `base`, with `kinds` buckets a layer ([`Lists::kinds`]).
const fn bucket(base: u32, layer: u32, slot: u8, kinds: u32) -> u32 {
    base + layer * kinds + slot as u32
}

/// The kinds a build walks: every drawn kind with series pipeline
/// indexes, else the chart-free ones, which come first ([`CHART_FREE`]).
pub(super) const fn kinds_of(pipes: bool) -> u32 {
    if pipes {
        ALL_KINDS as u32
    } else {
        CHART_FREE as u32
    }
}

impl Lists {
    /// The kinds the last build walked, each layer's buckets: every drawn
    /// kind when it read series pipeline indexes (the store held series
    /// draws), else the chart-free ones. A chart-free window's builds,
    /// draws and walks pay nothing for the series kind.
    pub(crate) const fn kinds(&self) -> u32 {
        kinds_of(self.pipes)
    }

    /// Slots the order list holds: instances, spare ones included.
    pub(crate) fn ordered_instances(&self) -> u32 {
        self.order.len() as u32
    }

    /// Of [`Self::ordered_instances`], the spare slots: they draw nothing.
    pub(crate) fn spare_slots(&self) -> u32 {
        self.ordered_instances() - self.held
    }

    /// The buckets the last build sized from the epochs' highest layers
    /// ([`Self::buckets`]). For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn buckets_built(&self) -> usize {
        self.unit_count.len()
    }

    /// Split buckets between the slim and full pipelines by `split` from
    /// the next build on.
    #[cfg(feature = "testing")]
    pub(crate) fn set_split(&mut self, split: Split) {
        self.split = split;
    }

    /// How buckets split between the slim and full pipelines, and whether
    /// full quad draws holding an inset take the inset strip. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn split(&self) -> Split {
        self.split
    }

    /// Build the order lists and draws from the painter list, its runs'
    /// absolute layers and each epoch's highest layer; `spans`, with spans
    /// and slack (it never passes `capacity`). `any_full`: the painter list
    /// may hold a full entry (the store's count, [`PRun::is_full`]); without
    /// one the build does no class work and every sub-list is slim.
    /// `series`: it may hold a series entry ([`crate::store::Store::holds_series`]);
    /// without one the build reads no pipeline index, every draw is in
    /// pipeline 0, and each layer's buckets are the chart-free kinds'
    /// ([`Self::kinds`]).
    /// When the lists would pass `capacity` instances nothing is built, and
    /// the error holds the instances they need.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build(
        &mut self,
        painter: &[PRun],
        layer: &[u32],
        max_layer: &[u32],
        direct_min: u32,
        capacity: u32,
        spans: bool,
        any_full: bool,
        series: bool,
    ) -> Result<(), u64> {
        debug_assert!(
            any_full
                || painter
                    .iter()
                    .all(|entry| entry.is_slim() || entry.slot == BARRIER),
            "a full painter entry where none was counted"
        );
        debug_assert!(
            series
                || painter
                    .iter()
                    .all(|entry| entry.slot == BARRIER || u32::from(entry.slot) < kinds_of(false)),
            "a series painter entry where the store held none"
        );
        self.patchable = false;
        self.dirty.clear();
        // Buckets: per epoch, layers × the kinds walked.
        self.epoch_base.clear();
        let kinds = kinds_of(series);
        let mut buckets = 0u32;
        for &top in max_layer {
            self.epoch_base.push(buckets);
            buckets += (top + 1) * kinds;
        }
        let buckets = buckets as usize;
        // With the slim pipeline off every draw is full, and no block is
        // cut out.
        let split = any_full && self.split.slim;
        self.pipes = series;
        let ordered = match (split, series) {
            (true, true) => {
                self.units_and_counts::<true, true>(painter, layer, direct_min, buckets)
            }
            (true, false) => {
                self.units_and_counts::<true, false>(painter, layer, direct_min, buckets)
            }
            (false, true) => {
                self.units_and_counts::<false, true>(painter, layer, direct_min, buckets)
            }
            (false, false) => {
                self.units_and_counts::<false, false>(painter, layer, direct_min, buckets)
            }
        };
        if ordered > u64::from(capacity) {
            return Err(ordered);
        }
        self.sub_lists(painter, layer, buckets);
        self.make_room(painter.len(), capacity);
        if series {
            self.sub_pipes(painter, layer);
        }
        let total = if spans {
            // The slack, as a share of a slot per record in 2^-32 (at most
            // a quarter), rounded up: every sub-list's is its records'
            // share rounded down, which sums to the slack at most (the
            // rounding adds less than a slot over all 2^32 records), so the
            // slots stay within `capacity`.
            let slack = (ordered / SLACK_PER).min(u64::from(capacity) - ordered);
            let share = if ordered > 0 {
                (slack << 32).div_ceil(ordered)
            } else {
                0
            };
            let room = u64::from(capacity) - ordered - slack;
            if split {
                self.scatter_spans::<true>(painter, layer, share, room)
            } else {
                self.scatter_spans::<false>(painter, layer, share, room)
            }
        } else if split {
            self.scatter::<true>(painter, layer)
        } else {
            self.scatter::<false>(painter, layer)
        };
        if series {
            self.draws::<true>(max_layer, total, spans);
        } else {
            self.draws::<false>(max_layer, total, spans);
        }
        self.patchable = spans;
        self.held = ordered as u32;
        Ok(())
    }

    /// The first pass: the direct units and the markers, in painter's
    /// order, and each bucket's ordered instances; the instances the order
    /// lists need. Without `SPLIT` (no full entry, or every draw full) no
    /// entry's class is read and no class marker is made. With `PIPES` (the
    /// store holds series draws) a direct unit holds one series pipeline,
    /// and a marker goes before each ordered series entry whose pipeline
    /// differs from the last one of its bucket's stretch; without it no
    /// pipeline index is read.
    fn units_and_counts<const SPLIT: bool, const PIPES: bool>(
        &mut self,
        painter: &[PRun],
        layer: &[u32],
        direct_min: u32,
        buckets: usize,
    ) -> u64 {
        self.units.clear();
        self.counts.clear();
        self.counts.resize(buckets, 0);
        self.blocks.clear();
        if SPLIT {
            self.blocks.resize(buckets, Block::EMPTY);
        }
        // Read only with `PIPES`: a chart-free build leaves it be.
        if PIPES {
            self.last_pipe.clear();
            self.last_pipe.resize(buckets, NO_PIPE);
        }
        let slim_min = self.split.slim_min;
        let (epoch_base, units, counts, blocks, last_pipe) = (
            &self.epoch_base,
            &mut self.units,
            &mut self.counts,
            &mut self.blocks,
            &mut self.last_pipe,
        );
        // The bucket being counted, its tally and its open block, kept in
        // hand while the painter list stays in it.
        let (mut current, mut tally, mut block) = (usize::MAX, 0u32, Block::EMPTY);
        let (mut epoch, mut at, mut ordered) = (0usize, 0usize, 0u64);
        // A marker was pushed: the units go back into painter's order.
        let (mut marked, mut direct, mut series_ordered) = (false, 0usize, 0usize);
        while at < painter.len() {
            let entry = painter[at];
            if entry.slot == BARRIER {
                epoch += 1;
                at += 1;
                continue;
            }
            let mut end = at + 1;
            let (mut count, mut class) =
                (entry.count, if SPLIT { entry.class } else { PRun::SLIM });
            if entry.count > 0 {
                while let Some(next) = painter.get(end) {
                    if next.seg != entry.seg
                        || next.slot != entry.slot
                        || (PIPES && next.pipe != entry.pipe)
                        || next.count == 0
                        || layer[end] != layer[at]
                        || next.first != entry.first + count
                    {
                        break;
                    }
                    count += next.count;
                    if SPLIT {
                        class |= next.class;
                    }
                    end += 1;
                }
            }
            let home = bucket(epoch_base[epoch], layer[at], entry.slot, kinds_of(PIPES));
            if home as usize != current {
                if let Some(counted) = counts.get_mut(current) {
                    *counted += tally;
                    if SPLIT {
                        blocks[current] = block;
                    }
                }
                (current, tally) = (home as usize, 0);
                if SPLIT {
                    block = blocks[current];
                }
            }
            // Its series pipeline index: only a series entry has one.
            let pipe = if PIPES { entry.pipe } else { 0 };
            if count >= direct_min && count > 0 {
                // A direct unit ends its bucket's stretch.
                if SPLIT {
                    marked |= block.close(units, home, slim_min);
                }
                if PIPES && entry.slot == SERIES {
                    last_pipe[home as usize] = NO_PIPE;
                }
                direct += 1;
                units.push(Unit {
                    bucket: home,
                    start: at as u32,
                    end: end as u32,
                    first: entry.first,
                    count,
                    rank: 0,
                    class,
                    pipe,
                });
            } else {
                tally += count;
                ordered += u64::from(count);
                if SPLIT && count > 0 {
                    marked |= block.step(
                        units,
                        home,
                        (at as u32, count, class == PRun::SLIM),
                        slim_min,
                    );
                }
                if PIPES && entry.slot == SERIES && count > 0 {
                    // A series entry in another pipeline than the one before it
                    // in the stretch starts a sub-list of its own. Series
                    // entries are all slim: no class marker sits here.
                    series_ordered += 1;
                    let last = &mut last_pipe[home as usize];
                    if *last != NO_PIPE && *last != pipe {
                        units.push(Unit::marker(home, at as u32));
                        marked = true;
                    }
                    *last = pipe;
                }
            }
            at = end;
        }
        if let Some(counted) = counts.get_mut(current) {
            *counted += tally;
            if SPLIT {
                blocks[current] = block;
            }
        }
        // The painter list's end ends every bucket's stretch.
        for (home, block) in blocks.iter_mut().enumerate() {
            marked |= block.close(units, home as u32, slim_min);
        }
        if marked {
            // Unstable sort allocates nothing; no two units start at one
            // entry: a marker's is an ordered entry, no other marker's.
            units.sort_unstable_by_key(|unit| unit.start);
        }
        self.direct = direct;
        self.series_ordered = series_ordered;
        ordered
    }

    /// Each bucket's units in order, and its sub-lists: one more than its
    /// units, counted in a second pass. Without units the sub-lists are the
    /// buckets, already counted.
    fn sub_lists(&mut self, painter: &[PRun], layer: &[u32], buckets: usize) {
        self.by_bucket.clear();
        self.unit_count.clear();
        self.unit_count.resize(buckets, 0);
        self.sub_base.clear();
        if self.units.is_empty() {
            self.sub_base.extend(0..buckets as u32);
        } else {
            self.by_bucket.extend(0..self.units.len() as u32);
            let units = &self.units;
            self.by_bucket
                .sort_unstable_by_key(|&u| (units[u as usize].bucket, units[u as usize].start));
            for &u in &self.by_bucket {
                let unit = &mut self.units[u as usize];
                unit.rank = self.unit_count[unit.bucket as usize];
                self.unit_count[unit.bucket as usize] += 1;
            }
            let mut subs = 0u32;
            for &count in &self.unit_count {
                self.sub_base.push(subs);
                subs += count + 1;
            }
            self.counts.clear();
            self.counts.resize(subs as usize, 0);
            let walk = Walk {
                kinds: self.kinds(),
                units: &self.units,
                epoch_base: &self.epoch_base,
                sub_base: &self.sub_base,
                passed: &mut self.passed,
            };
            let counts = &mut self.counts;
            Self::scan(walk, painter, layer, |sub, _, entry| {
                counts[sub] += entry.count
            });
        }
    }

    /// Room for a later build over this painter list, made on every
    /// build: the scratch grows with the sub-lists and the painter list (a
    /// structural frame, the painter's own growth counted), not on a build
    /// for an address-only frame, the first with spans or one that cuts
    /// new blocks. Such a build keeps the direct units, but a class flip or
    /// a count that takes a block across [`Split::slim_min`] may add
    /// markers: one sits at an ordered entry, and two at most cut a block
    /// of `slim_min` records or more, so they are at most two per
    /// `slim_min` of the `capacity` instances; and the units are at most
    /// the `entries`. The bound holds whatever markers this build cut, so
    /// the room stays the same from build to build. A build with pipes
    /// also cuts a pipe marker at an ordered series entry whose pipeline
    /// differs from the one before it in its bucket's stretch: at most one
    /// per ordered series entry its first pass met, so it holds room for
    /// those too. A later build over the same entries stays within the
    /// room: each direct series unit it breaks frees a unit and adds at
    /// most one ordered series entry.
    fn make_room(&mut self, entries: usize, capacity: u32) {
        let class = match self.split.slim_min {
            _ if !self.split.slim || self.no_spans => 0,
            0 => entries,
            slim_min => 2 * (capacity / slim_min) as usize + 2,
        };
        // Pipe markers sit at ordered series entries only: room for them
        // is taken when a build meets such entries, never per entry.
        let markers = if self.pipes && !self.no_spans {
            class + self.series_ordered
        } else {
            class
        };
        let units = (self.direct + markers).min(entries).max(self.units.len());
        room(&mut self.units, units);
        room(&mut self.by_bucket, units);
        if self.split.slim {
            room(&mut self.blocks, self.unit_count.len());
        }
        // A bucket's sub-lists are one more than its units.
        let subs = self.unit_count.len() + units;
        for scratch in [
            &mut self.counts,
            &mut self.offsets,
            &mut self.ends,
            &mut self.live,
            &mut self.filled,
            &mut self.sub_item,
            &mut self.sub_full,
        ] {
            room(scratch, subs);
        }
        room(&mut self.sub_slot, subs);
        if self.pipes {
            room(&mut self.sub_pipe, subs);
            room(&mut self.last_pipe, self.unit_count.len());
        }
        // A draw per sub-list and per direct unit, a barrier per epoch, and
        // the pieces a patch may cut: as many as the markers a build may
        // cut, two per `slim_min` slots (a patch's slim pieces hold that
        // many), and never more than the entries (each piece holds one).
        let draws = subs + self.direct + self.epoch_base.len() + markers.min(entries);
        room(&mut self.items, draws);
        if !self.no_spans {
            room(&mut self.starts, draws);
            room(&mut self.spans, entries);
        }
    }

    /// Each sub-list's series pipeline index, from its entries (which share
    /// one: the first pass cut it where the pipeline changes); 0 for the
    /// others.
    fn sub_pipes(&mut self, painter: &[PRun], layer: &[u32]) {
        self.sub_pipe.clear();
        self.sub_pipe.resize(self.counts.len(), NO_PIPE);
        let walk = Walk {
            kinds: self.kinds(),
            units: &self.units,
            epoch_base: &self.epoch_base,
            sub_base: &self.sub_base,
            passed: &mut self.passed,
        };
        let sub_pipe = &mut self.sub_pipe;
        Self::scan(walk, painter, layer, |sub, _, entry| {
            debug_assert!(
                sub_pipe[sub] == NO_PIPE || sub_pipe[sub] == entry.pipe,
                "a sub-list holds one series pipe"
            );
            sub_pipe[sub] = entry.pipe;
        });
        // A sub-list of no entry draws nothing.
        for pipe in &mut self.sub_pipe {
            if *pipe == NO_PIPE {
                *pipe = 0;
            }
        }
    }

    /// Each sub-list's place, then the ordered entries' records scattered
    /// into the order list, and each sub-list's full entries (without
    /// `SPLIT`, none); the instances it holds.
    fn scatter<const SPLIT: bool>(&mut self, painter: &[PRun], layer: &[u32]) -> u32 {
        self.offsets.clear();
        self.ends.clear();
        let mut total = 0u32;
        for &count in &self.counts {
            self.offsets.push(total);
            total += count;
            self.ends.push(total);
        }
        self.order.clear();
        self.order.resize(total as usize, 0);
        self.sub_full.clear();
        self.sub_full.resize(self.counts.len(), 0);
        let walk = Walk {
            kinds: self.kinds(),
            units: &self.units,
            epoch_base: &self.epoch_base,
            sub_base: &self.sub_base,
            passed: &mut self.passed,
        };
        let (order, offsets, ends, sub_full) = (
            &mut self.order,
            &mut self.offsets,
            &self.ends,
            &mut self.sub_full,
        );
        // The sub-list being written, its next place, its end and its packed
        // class bits (`(FULL << 30) | (INSET << 30)` — exact builds never
        // patch, so `draws` only tests non-zero low bits and `SUB_INSET`),
        // kept in hand while the painter list stays in it.
        let (mut current, mut at, mut end, mut full) = (usize::MAX, 0usize, 0usize, 0u32);
        Self::scan(walk, painter, layer, |sub, _, entry| {
            if sub != current {
                if let Some(next) = offsets.get_mut(current) {
                    *next = at as u32;
                    if SPLIT {
                        sub_full[current] = full;
                    }
                }
                (current, at, end) = (sub, offsets[sub] as usize, ends[sub] as usize);
                if SPLIT {
                    full = sub_full[sub];
                }
            }
            if SPLIT {
                full |= u32::from(entry.class) << 30;
            }
            let count = entry.count as usize;
            if count <= 4 && at + 4 <= end {
                // Four at once, with no branch on the count: the places
                // past it are the sub-list's next entries', written again
                // when those come.
                let first = entry.first;
                order[at..at + 4].copy_from_slice(&[
                    first,
                    first.wrapping_add(1),
                    first.wrapping_add(2),
                    first.wrapping_add(3),
                ]);
            } else {
                for (slot, record) in order[at..at + count].iter_mut().zip(entry.first..) {
                    *slot = record;
                }
            }
            at += count;
        });
        if SPLIT && let Some(last) = sub_full.get_mut(current) {
            *last = full;
        }
        total
    }

    /// [`Self::scatter`] with spans: each sub-list's slots are its records
    /// and its `share` of the slack (in 2^-32 of a slot per record), spread
    /// over its entries by their records, so spare slots fall every few
    /// entries. With `SPLIT`, a sub-list of records too few for a slot of
    /// its share takes one while `room` (the region's slots past the
    /// slack) lasts, in its first entry's span. Each entry's span (counting
    /// it full or slim) and each slot's entry are noted. The slots the
    /// lists hold; each sub-list's count becomes its slots.
    fn scatter_spans<const SPLIT: bool>(
        &mut self,
        painter: &[PRun],
        layer: &[u32],
        share: u64,
        mut room: u64,
    ) -> u32 {
        self.offsets.clear();
        self.ends.clear();
        self.live.clear();
        let mut total = 0u32;
        for count in &mut self.counts {
            self.live.push(*count);
            let part = (u64::from(*count) * share) >> 32;
            let floor = SPLIT && part == 0 && *count > 0 && room > 0;
            room -= u64::from(floor);
            *count += part as u32 + u32::from(floor);
            self.offsets.push(total);
            total += *count;
            self.ends.push(total);
        }
        let subs = self.counts.len();
        debug_assert!(
            subs <= Span::FULL as usize,
            "a span's sub-list leaves its top bit"
        );
        self.filled.clear();
        self.filled.resize(subs, 0);
        self.sub_slot.clear();
        self.sub_slot.resize(subs, 0);
        self.sub_full.clear();
        self.sub_full.resize(subs, 0);
        self.order.clear();
        self.order.resize(total as usize, SKIP);
        self.owner.clear();
        self.owner.resize(total as usize, 0);
        if self.spans.len() < painter.len() {
            self.spans.resize(painter.len(), Span::default());
        }
        let walk = Walk {
            kinds: self.kinds(),
            units: &self.units,
            epoch_base: &self.epoch_base,
            sub_base: &self.sub_base,
            passed: &mut self.passed,
        };
        let (order, owner, spans) = (&mut self.order, &mut self.owner, &mut self.spans);
        let (counts, live) = (&self.counts, &self.live);
        let (offsets, ends, filled, sub_slot, sub_full) = (
            &mut self.offsets,
            &self.ends,
            &mut self.filled,
            &mut self.sub_slot,
            &mut self.sub_full,
        );
        // The sub-list being written, its next place, its end, the records
        // placed in it and its packed full count + `SUB_INSET` bit so far,
        // kept in hand while the painter list stays in it.
        let (mut current, mut at, mut end, mut placed) = (usize::MAX, 0usize, 0usize, 0u64);
        let mut full = 0u32;
        Self::scan(walk, painter, layer, |sub, index, entry| {
            if sub != current {
                if let Some(next) = offsets.get_mut(current) {
                    *next = at as u32;
                    filled[current] = placed as u32;
                    if SPLIT {
                        sub_full[current] = full;
                    }
                }
                (current, at, end) = (sub, offsets[sub] as usize, ends[sub] as usize);
                placed = u64::from(filled[sub]);
                sub_slot[sub] = entry.slot;
                if SPLIT {
                    full = sub_full[sub];
                }
            }
            // Without `SPLIT` no entry is counted full, nor inset.
            let class = if SPLIT { entry.class } else { PRun::SLIM };
            let counted = class & PRun::FULL != 0;
            if SPLIT {
                full = (full + u32::from(class & PRun::FULL))
                    | ((u32::from(class) & u32::from(PRun::INSET)) << 30);
            }
            let count = u64::from(entry.count);
            let mut extra = (((placed + count) * share) >> 32) - ((placed * share) >> 32);
            // The sub-list's floor slot goes to its first entry of records.
            if SPLIT && placed == 0 && count > 0 {
                let live = u64::from(live[sub]);
                extra += u64::from(counts[sub]) - live - ((live * share) >> 32);
            }
            placed += count;
            let cap = (count + extra) as usize;
            let index = index as u32;
            if cap <= 4 && at + 4 <= end {
                // Four at once, as `scatter` writes them: the places past
                // the span are the next entries', written again when those
                // come.
                let (first, count) = (entry.first, entry.count);
                let slot = |k: u32| {
                    if k < count {
                        first.wrapping_add(k)
                    } else {
                        SKIP
                    }
                };
                order[at..at + 4].copy_from_slice(&[slot(0), slot(1), slot(2), slot(3)]);
                owner[at..at + 4].copy_from_slice(&[index; 4]);
            } else {
                write_span(&mut order[at..at + cap], entry.first, entry.count);
                owner[at..at + cap].fill(index);
            }
            spans[index as usize] = Span {
                pos: at as u32,
                cap: cap as u32,
                held: entry.count,
                sub: sub as u32 | if counted { Span::FULL } else { 0 },
            };
            at += cap;
        });
        if SPLIT && let Some(last) = sub_full.get_mut(current) {
            *last = full;
        }
        total
    }

    /// The draws: per epoch, per bucket, its sub-lists (each in one piece)
    /// and units in turn (a marker draws nothing), a barrier between epochs;
    /// with `spans`, each piece's first entry. `PIPES`: the build read
    /// series pipeline indexes ([`Self::kinds`]); without it a layer's
    /// buckets are the chart-free kinds' and every draw is in pipeline 0,
    /// both constant in that copy.
    fn draws<const PIPES: bool>(&mut self, max_layer: &[u32], total: u32, spans: bool) {
        debug_assert_eq!(PIPES, self.pipes, "the draws walk the build's kinds");
        self.items.clear();
        self.starts.clear();
        self.extra = 0;
        self.cut = 0..0;
        self.sub_item.clear();
        self.sub_item.resize(self.counts.len(), NO_ITEM);
        let slim_on = self.split.slim;
        let kinds = kinds_of(PIPES);
        let hollow = self.split.hollow;
        let mut position = 0u32;
        let mut unit_at = 0usize;
        for (epoch, &top) in max_layer.iter().enumerate() {
            if epoch > 0 {
                self.items.push(Item::BARRIER);
                if spans {
                    self.starts.push(NO_ENTRY);
                }
            }
            for layer in 0..=top {
                for slot in 0..kinds as u8 {
                    let bucket = bucket(self.epoch_base[epoch], layer, slot, kinds) as usize;
                    let base = self.sub_base[bucket] as usize;
                    // A full quad draw holding an inset takes the inset
                    // strip; with the slim split off every full quad draw
                    // does, as no entry's inset is counted.
                    let strip = hollow && slot == QUAD_SLOT;
                    for rank in 0..=self.unit_count[bucket] as usize {
                        let count = self.counts[base + rank];
                        if count > 0 {
                            self.sub_item[base + rank] = self.items.len() as u32;
                            let sub_full = self.sub_full[base + rank];
                            let full = !(slim_on && sub_full & SUB_FULL_COUNT == 0);
                            self.items.push(Item::new(
                                slot,
                                true,
                                full,
                                if PIPES { self.sub_pipe[base + rank] } else { 0 },
                                full && strip && !(slim_on && sub_full & SUB_INSET == 0),
                                position,
                                count,
                            ));
                            if spans {
                                self.starts.push(self.owner[position as usize]);
                            }
                            position += count;
                        }
                        if rank < self.unit_count[bucket] as usize {
                            let unit = self.units[self.by_bucket[unit_at] as usize];
                            unit_at += 1;
                            if unit.count > 0 {
                                let full = !(slim_on && unit.class == PRun::SLIM);
                                self.items.push(Item::new(
                                    slot,
                                    false,
                                    full,
                                    unit.pipe,
                                    full && strip && (!slim_on || unit.class & PRun::INSET != 0),
                                    unit.first,
                                    unit.count,
                                ));
                                if spans {
                                    self.starts.push(NO_ENTRY);
                                }
                            }
                        }
                    }
                }
            }
        }
        debug_assert_eq!(position, total);
    }

    /// Call `visit` with each ordered entry of the painter list, its
    /// sub-list and its index, skipping the direct units. It borrows only
    /// the fields the walk reads, so `visit` may write the others and the
    /// walk keeps its own in hand.
    fn scan(
        Walk {
            kinds,
            units,
            epoch_base,
            sub_base,
            passed,
        }: Walk<'_>,
        painter: &[PRun],
        layer: &[u32],
        mut visit: impl FnMut(usize, usize, &PRun),
    ) {
        passed.clear();
        passed.resize(sub_base.len(), 0);
        let mut epoch = 0usize;
        let mut next_unit = 0usize;
        let mut at = 0usize;
        while at < painter.len() {
            let entry = &painter[at];
            if entry.slot == BARRIER {
                epoch += 1;
                at += 1;
                continue;
            }
            if let Some(unit) = units.get(next_unit)
                && unit.start as usize == at
            {
                passed[unit.bucket as usize] += 1;
                next_unit += 1;
                at = unit.end as usize;
                continue;
            }
            if entry.count > 0 {
                let bucket = bucket(epoch_base[epoch], layer[at], entry.slot, kinds) as usize;
                let sub = if units.is_empty() {
                    bucket
                } else {
                    (sub_base[bucket] + passed[bucket]) as usize
                };
                visit(sub, at, entry);
            }
            at += 1;
        }
    }

    /// Patch the lists for the painter entries in `changed`, whose first
    /// records or counts changed and nothing else (no entry's kind, layer
    /// or place in painter's order), and note the slot ranges rewritten
    /// in [`Self::dirty`]. An entry whose records fit its span is
    /// rewritten there; one that outgrows it grows ([`Self::grow`]).
    ///
    /// Else the lists must be built again (what they hold is then partly
    /// patched). [`Patch::Exact`] when an entry's segment holds
    /// `direct_min` records of its kind (a direct unit may be made or
    /// broken). Otherwise [`Patch::Spans`] when the lists have no spans, an
    /// entry has none (it held no records, or was in a direct unit), a
    /// grow finds no spare slot in reach, a sub-list is left more than half
    /// spare, the changes pass the ranges the lists hold, or a cut finds no
    /// room for its draws.
    ///
    /// An entry whose class changed is counted again once the frame's
    /// moves are done, and its sub-list's pieces are cut or joined around
    /// it ([`Self::reclass`]).
    pub(crate) fn patch(&mut self, painter: &[PRun], changed: &[u32], direct_min: u32) -> Patch {
        self.dirty.clear();
        if !self.patchable {
            return Self::rebuild(painter, changed, direct_min);
        }
        self.reclassed = false;
        self.gather(changed);
        // The last segment read, and its records of each kind.
        let mut segment = (u32::MAX, [0u32; S]);
        for (at, &index) in changed.iter().enumerate() {
            let Some(&entry) = painter.get(index as usize) else {
                return Patch::Exact;
            };
            if near_direct(painter, index as usize, &mut segment, direct_min) {
                return Patch::Exact;
            }
            if !self.patch_entry(painter, index, entry) {
                return Self::rebuild(painter, &changed[at + 1..], direct_min);
            }
        }
        // The pieces follow the moves, then the classes: neither is done in
        // the loop, whose every change pays for any call it makes (about 25
        // instructions a changed entry on `render/quads_145k_churn`), or for
        // a flag a grow sets. Slots rewritten while some sub-list draws in
        // pieces may be a grow's.
        let moved = self.extra > 0 && !self.dirty.is_empty();
        if moved {
            self.follow();
        }
        if self.reclassed && !self.reclass(painter, changed) {
            return Patch::Spans;
        }
        // Every changed entry is counted as it stands, each sits whole in a
        // piece, and none full in a slim one; so do the entries a grow moved.
        debug_assert!(
            changed.iter().all(|&index| {
                let entry = painter[index as usize];
                self.span_of(index)
                    .is_none_or(|span| span.full() == entry.is_full() && self.sits(span))
            }),
            "a patched entry counted against its class, or not in its piece"
        );
        debug_assert!(
            !moved || self.rewritten_sit(),
            "a moved entry not in its piece"
        );
        Patch::Done
    }

    /// Every span in the rewritten ranges sits in its piece. For the debug
    /// checks.
    fn rewritten_sit(&self) -> bool {
        self.dirty.iter().all(|&(start, end)| {
            let mut at = start;
            while at < end {
                let span = self.spans[self.owner[at as usize] as usize];
                if !self.sits(span) {
                    return false;
                }
                at = span.pos + span.cap;
            }
            true
        })
    }

    /// Patch entry `index`, which stands now as `entry`; false when the
    /// lists lack the room or a span for it.
    fn patch_entry(&mut self, painter: &[PRun], index: u32, entry: PRun) -> bool {
        let Some(span) = self.span_of(index) else {
            return false;
        };
        let sub = span.sub();
        if self.sub_slot[sub] != entry.slot {
            return false;
        }
        // Its class changed: counted again, and its sub-list's pieces cut
        // or joined around it, once the frame's moves are done. Most
        // entries keep theirs.
        self.reclassed |= span.full() != entry.is_full();
        // Its class alone changed: the span holds its records already.
        if entry.count == span.held
            && (entry.count == 0 || self.order[span.pos as usize] == entry.first)
        {
            return true;
        }
        if self.dirty.len() == self.dirty.capacity() {
            return false;
        }
        if entry.count <= span.cap {
            self.place(index, span, entry, false);
            self.dirty.push((span.pos, span.pos + span.cap));
        } else if !self.grow(painter, index, span, entry) {
            return false;
        }
        let spare = self.counts[sub] - self.live[sub];
        !(spare > SPARE_FLOOR && 2 * spare > self.counts[sub])
    }

    /// Sub-list `sub`'s draws, its pieces: one, unless a patch cut it.
    fn pieces(&self, sub: usize) -> Range<usize> {
        let first = self.sub_item[sub];
        if first == NO_ITEM {
            return 0..0;
        }
        let (first, end) = (first as usize, self.ends[sub]);
        let mut last = first + 1;
        while self
            .items
            .get(last)
            .is_some_and(|item| item.is_ordered() && item.first < end)
        {
            last += 1;
        }
        first..last
    }

    /// Of the draws `pieces`, the one holding slot `pos`.
    fn piece_at(&self, pieces: Range<usize>, pos: u32) -> usize {
        pieces.start + self.items[pieces].partition_point(|item| item.first <= pos) - 1
    }

    /// The span `span` sits whole in one piece of its sub-list, a full one
    /// when it counts full. For the debug checks.
    fn sits(&self, span: Span) -> bool {
        let pieces = self.pieces(span.sub());
        if pieces.is_empty() {
            return false;
        }
        let item = self.items[self.piece_at(pieces, span.pos)];
        let class_ok = item.is_full() || !span.full();
        span.pos + span.cap <= item.first + item.count && class_ok
    }

    /// The pieces' first slots follow the entries that start them, which a
    /// grow moved. A grow keeps painter's order within its sub-list, so each
    /// piece keeps its entries and only its bounds move. Only the sub-lists
    /// a cut reached are walked ([`Self::cut`]): a hover held while
    /// addresses tick follows them every frame.
    #[cold]
    #[inline(never)]
    fn follow(&mut self) {
        #[cfg(any(test, feature = "testing"))]
        {
            self.follows += 1;
        }
        for sub in self.cut.clone() {
            let pieces = self.pieces(sub);
            if pieces.len() < 2 {
                continue;
            }
            for at in pieces.start + 1..pieces.end {
                self.items[at].first = self.spans[self.starts[at] as usize].pos;
            }
            for at in pieces.clone() {
                let next = if at + 1 < pieces.end {
                    self.items[at + 1].first
                } else {
                    self.ends[sub]
                };
                self.items[at].count = next - self.items[at].first;
            }
        }
    }

    /// Count each changed entry whose class changed again, one at a time,
    /// in its span's bit and its sub-list's count; with the slim pipeline
    /// on, one turned full in a slim piece cuts it ([`Self::cut`]) and one
    /// turned slim in a full piece leaves it ([`Self::join`]). The full
    /// pipeline draws every quad and no slot moves, so painter's order
    /// holds and nothing is uploaded. False when a cut finds no room for
    /// its draws.
    #[cold]
    #[inline(never)]
    fn reclass(&mut self, painter: &[PRun], changed: &[u32]) -> bool {
        for &index in changed {
            let Some(mut span) = self.span_of(index) else {
                continue;
            };
            let full = painter[index as usize].is_full();
            if span.full() == full {
                continue;
            }
            span.sub ^= Span::FULL;
            self.spans[index as usize] = span;
            let count = &mut self.sub_full[span.sub()];
            debug_assert!(
                if full {
                    *count & SUB_FULL_COUNT < SUB_FULL_COUNT
                } else {
                    *count & SUB_FULL_COUNT > 0
                },
                "sub-list full count stays below SUB_INSET"
            );
            *count = if full { *count + 1 } else { *count - 1 };
            let pieces = self.pieces(span.sub());
            if !self.split.slim || pieces.is_empty() {
                continue;
            }
            let at = self.piece_at(pieces.clone(), span.pos);
            let done = match (full, self.items[at].is_full()) {
                (true, false) => self.cut(index, span, pieces, at),
                (false, true) => self.join(span, pieces, at),
                _ => true,
            };
            if !done {
                return false;
            }
        }
        true
    }

    /// The fewest slots a slim piece a patch makes holds: those of
    /// [`Split::slim_min`] records with a build's most slack (a quarter
    /// more, [`SLACK_PER`]), and one at least. A build cuts slim blocks by
    /// their records and a patch by its pieces' slots, so both cut blocks
    /// of about `slim_min` records or more, none shorter.
    fn least(&self) -> u32 {
        let slim_min = self.split.slim_min;
        slim_min.saturating_add(slim_min / SLACK_PER as u32).max(1)
    }

    /// Cut slim piece `at` of its sub-list's draws `pieces` around the span
    /// `span` of entry `index`, which turned full: slim before it, full over
    /// it, slim after it. A slim remainder under the threshold stays in the
    /// full piece, as a build keeps short slim blocks in their full
    /// sub-list, and the full piece then takes in the full one beyond it.
    /// False when the draws have no room.
    fn cut(&mut self, index: u32, span: Span, pieces: Range<usize>, at: usize) -> bool {
        let least = self.least();
        let piece = self.items[at];
        let (start, end) = (piece.first, piece.first + piece.count);
        let (pos, past) = (span.pos, span.pos + span.cap);
        let (left, right) = (pos - start < least, end - past < least);
        let lo = if left && at > pieces.start {
            at - 1
        } else {
            at
        };
        let hi = if right && at + 1 < pieces.end {
            at + 2
        } else {
            at + 1
        };
        let from = if left { self.items[lo].first } else { pos };
        let to = if right {
            let item = self.items[hi - 1];
            item.first + item.count
        } else {
            past
        };
        let mut new = [(piece, NO_ENTRY); 3];
        let mut made = 0;
        if !left {
            new[made] = (
                Item {
                    count: pos - start,
                    ..piece
                },
                self.starts[at],
            );
            made += 1;
        }
        // The full piece takes its sub-list's inset flag as the build
        // counted it (a patch never counts it again).
        new[made] = (
            piece.with_class(
                true,
                self.split.hollow
                    && piece.slot == QUAD_SLOT
                    && self.sub_full[span.sub()] & SUB_INSET != 0,
                from,
                to - from,
            ),
            if left { self.starts[lo] } else { index },
        );
        made += 1;
        if !right {
            new[made] = (
                Item {
                    first: past,
                    count: end - past,
                    ..piece
                },
                self.owner[past as usize],
            );
            made += 1;
        }
        self.splice(span.sub(), lo..hi, &new[..made])
    }

    /// The span `span`, now slim, leaves full piece `at` of its sub-list's
    /// draws `pieces`: past the nearest spans counted full on either side,
    /// in the piece, what holds none turns slim. A piece left with none
    /// joins the slim pieces beside it, and a gap of the threshold or more
    /// between two splits it. A stretch to the piece's end (or start) that
    /// holds none joins the slim piece beyond, or at the sub-list's end (or
    /// start) is cut out once it reaches the threshold. Each walk passes
    /// only slim spans of the piece, whose gaps the cuts keep under the
    /// threshold. A sub-list left with no full entry turns slim whole, and a
    /// sub-list drawn in one piece shorter than the threshold stays full
    /// while it holds one, with no walk either way: with no split (a
    /// threshold past every list) nothing is walked. False when the draws
    /// have no room.
    fn join(&mut self, span: Span, pieces: Range<usize>, at: usize) -> bool {
        let least = self.least();
        let piece = self.items[at];
        let (start, end) = (piece.first, piece.first + piece.count);
        let sub = span.sub();
        let (heads, tails) = (at == pieces.start, at + 1 == pieces.end);
        if self.sub_full[sub] & SUB_FULL_COUNT == 0 {
            // No full entry left in the sub-list: one slim draw, no walk.
            let first = self.items[pieces.start].first;
            let whole = piece.with_class(false, false, first, self.ends[sub] - first);
            return self.splice(sub, pieces.clone(), &[(whole, self.starts[pieces.start])]);
        }
        if heads && tails && piece.count < least {
            // One piece, a full entry left in it, and no slim gap in it can
            // reach the threshold: it stays as it is, no walk.
            return true;
        }
        // The end of the nearest full span before it, and the start of the
        // nearest one after it.
        let mut before = span.pos;
        let full_before = loop {
            if before <= start {
                break false;
            }
            let other = self.spans[self.owner[before as usize - 1] as usize];
            if other.full() {
                break true;
            }
            before = other.pos;
        };
        let mut after = span.pos + span.cap;
        let full_after = loop {
            if after >= end {
                break false;
            }
            let other = self.spans[self.owner[after as usize] as usize];
            if other.full() {
                break true;
            }
            after += other.cap;
        };
        let slim = |first: u32, past: u32| piece.with_class(false, false, first, past - first);
        let full =
            |first: u32, past: u32| piece.with_class(true, piece.is_inset(), first, past - first);
        match (full_before, full_after) {
            (false, false) => {
                let lo = if heads { at } else { at - 1 };
                let hi = if tails { at + 1 } else { at + 2 };
                let (from, to) = (self.items[lo], self.items[hi - 1]);
                let joined = slim(from.first, to.first + to.count);
                self.splice(sub, lo..hi, &[(joined, self.starts[lo])])
            }
            (true, true) if after - before >= least => self.splice(
                sub,
                at..at + 1,
                &[
                    (full(start, before), self.starts[at]),
                    (slim(before, after), self.owner[before as usize]),
                    (full(after, end), self.owner[after as usize]),
                ],
            ),
            (true, false) if !tails => {
                // Up to its end it joins the slim piece after it.
                self.items[at].count = before - start;
                let next = &mut self.items[at + 1];
                next.count += next.first - before;
                next.first = before;
                self.starts[at + 1] = self.owner[before as usize];
                true
            }
            (true, false) if end - before >= least => self.splice(
                sub,
                at..at + 1,
                &[
                    (full(start, before), self.starts[at]),
                    (slim(before, end), self.owner[before as usize]),
                ],
            ),
            (false, true) if !heads => {
                // From its start it joins the slim piece before it.
                let previous = &mut self.items[at - 1];
                previous.count = after - previous.first;
                self.items[at] = full(after, end);
                self.starts[at] = self.owner[after as usize];
                true
            }
            (false, true) if after - start >= least => self.splice(
                sub,
                at..at + 1,
                &[
                    (slim(start, after), self.starts[at]),
                    (full(after, end), self.owner[after as usize]),
                ],
            ),
            _ => true,
        }
    }

    /// Put the pieces `new` (each with the entry whose span starts it) in
    /// place of draws `old` of sub-list `sub`. As many as before are
    /// written over them, and nothing else moves; else the later sub-lists'
    /// draws move along. False, with nothing changed, when the draws lack
    /// the room (none is made on the frame path).
    fn splice(&mut self, sub: usize, old: Range<usize>, new: &[(Item, u32)]) -> bool {
        if new.len() != old.len() {
            let len = self.items.len();
            let kept = len - old.len() + new.len();
            if kept > self.items.capacity() || kept > self.starts.capacity() {
                #[cfg(any(test, feature = "testing"))]
                {
                    self.no_room += 1;
                }
                return false;
            }
            let tail = old.start + new.len();
            if kept > len {
                self.items.resize(kept, Item::BARRIER);
                self.starts.resize(kept, NO_ENTRY);
            }
            self.items.copy_within(old.end..len, tail);
            self.starts.copy_within(old.end..len, tail);
            self.items.truncate(kept);
            self.starts.truncate(kept);
            let grown = new.len().wrapping_sub(old.len()) as u32;
            for later in &mut self.sub_item[sub + 1..] {
                if *later != NO_ITEM {
                    *later = later.wrapping_add(grown);
                }
            }
            self.extra = self.extra.wrapping_add(grown);
            if self.extra == 0 {
                self.cut = 0..0;
            } else if new.len() > old.len() {
                self.cut = if self.cut.is_empty() {
                    sub..sub + 1
                } else {
                    self.cut.start.min(sub)..self.cut.end.max(sub + 1)
                };
            }
        }
        for (at, &(item, start)) in new.iter().enumerate() {
            self.items[old.start + at] = item;
            self.starts[old.start + at] = start;
        }
        true
    }

    /// How lists that cannot take the changes `changed` are built again:
    /// with spans, unless an entry's segment holds `direct_min` records of
    /// its kind (or the entry is past the painter list). Exact lists take
    /// no change, so this is what a patch of them returns.
    pub(super) fn rebuild(painter: &[PRun], changed: &[u32], direct_min: u32) -> Patch {
        let mut segment = (u32::MAX, [0u32; S]);
        let exact = changed.iter().any(|&index| {
            (index as usize) >= painter.len()
                || near_direct(painter, index as usize, &mut segment, direct_min)
        });
        if exact { Patch::Exact } else { Patch::Spans }
    }

    /// Load each changed entry's span and its first slot (map and list)
    /// with no dependence between entries, so their cache misses overlap:
    /// the patch then finds them in cache. Over a large list's scattered
    /// changes the patch waits on memory more than it computes, and this
    /// pass cut its time by about a third when it was added (145,000
    /// entries, 1,435 changes a frame).
    fn gather(&self, changed: &[u32]) {
        let mut seen = 0u32;
        for &index in changed {
            if let Some(span) = self.spans.get(index as usize) {
                let pos = span.pos as usize;
                seen ^= self.owner.get(pos).copied().unwrap_or(0)
                    ^ self.order.get(pos).copied().unwrap_or(0);
            }
        }
        std::hint::black_box(seen);
    }

    /// Entry `index`'s span, when the lists hold one for it.
    fn span_of(&self, index: u32) -> Option<Span> {
        let span = *self.spans.get(index as usize)?;
        (self.owner.get(span.pos as usize) == Some(&index)).then_some(span)
    }

    /// Give entry `index` the span `span` and write its records there
    /// (as many as fit), then spare slots; with `own`, note the span's
    /// slots as the entry's. That it sits in its piece is checked when the
    /// patch ends ([`Self::patch`]): a grow's pieces follow its moves then.
    fn place(&mut self, index: u32, span: Span, entry: PRun, own: bool) {
        let (pos, cap) = (span.pos as usize, span.cap as usize);
        write_span(&mut self.order[pos..pos + cap], entry.first, entry.count);
        if own {
            self.owner[pos..pos + cap].fill(index);
        }
        let held = entry.count.min(span.cap);
        let live = &mut self.live[span.sub()];
        *live = *live - span.held + held;
        self.held = self.held - span.held + held;
        self.spans[index as usize] = Span { held, ..span };
    }

    /// Grow entry `index`'s span (`span`) to its records, past its
    /// capacity, with the spare slots of its neighbours in its sub-list:
    /// those on its right, else those on its left ([`Self::take_right`],
    /// [`Self::take_left`]). The entries between it and the spare slots
    /// move, painter's order kept, and the range rewritten is noted. False,
    /// with nothing moved, when neither side has the room within
    /// [`REACH`] entries.
    fn grow(&mut self, painter: &[PRun], index: u32, span: Span, entry: PRun) -> bool {
        let need = entry.count - span.cap;
        let (pos, range) = if let Some(end) = self.take_right(painter, span, need) {
            (span.pos, (span.pos, end))
        } else if let Some(start) = self.take_left(painter, span, need) {
            (span.pos - need, (start, span.pos + span.cap))
        } else {
            return false;
        };
        let grown = Span {
            pos,
            cap: entry.count,
            ..span
        };
        self.place(index, grown, entry, true);
        // A moved entry keeps its span's bit: one whose class the frame
        // changed is counted again once the loop is done, as every change
        // of class is one of the frame's changes ([`Self::reclass`]). The
        // pieces of a sub-list drawn in more than one follow the moves then
        // too ([`Self::follow`]).
        for link in 0..self.chain.len() {
            let (next, pos, cap) = self.chain[link];
            let moved = Span {
                pos,
                cap,
                ..self.spans[next as usize]
            };
            self.place(next, moved, painter[next as usize], true);
        }
        self.dirty.push(range);
        true
    }

    /// Find `need` spare slots on the right of `span`: each entry after it
    /// moves right by what the grow still needs and gives up the spare
    /// slots it has (past its records as they stand now) until the need is
    /// met, noted in [`Self::chain`] as its new place. The end of the
    /// range the moves cover; `None` past the sub-list's end or [`REACH`]
    /// entries.
    fn take_right(&mut self, painter: &[PRun], span: Span, mut need: u32) -> Option<u32> {
        let end = self.ends[span.sub()];
        let mut at = span.pos + span.cap;
        self.chain.clear();
        while need > 0 {
            if at >= end || self.chain.len() == REACH {
                return None;
            }
            let next = self.owner[at as usize];
            let moved = self.spans[next as usize];
            debug_assert_eq!(moved.pos, at, "spans cover their sub-list side by side");
            let take = spare(moved, painter[next as usize]).min(need);
            self.chain.push((next, moved.pos + need, moved.cap - take));
            need -= take;
            at = moved.pos + moved.cap;
        }
        Some(at)
    }

    /// [`Self::take_right`] on the left of `span`: each entry before it
    /// gives up its spare slots and moves left by what the grow still
    /// needs past them. The start of the range the moves cover; `None`
    /// past the sub-list's start or [`REACH`] entries.
    fn take_left(&mut self, painter: &[PRun], span: Span, mut need: u32) -> Option<u32> {
        let sub = span.sub();
        let start = self.ends[sub] - self.counts[sub];
        let mut at = span.pos;
        self.chain.clear();
        while need > 0 {
            if at <= start || self.chain.len() == REACH {
                return None;
            }
            let before = self.owner[at as usize - 1];
            let moved = self.spans[before as usize];
            debug_assert_eq!(moved.pos + moved.cap, at, "spans lie side by side");
            let take = spare(moved, painter[before as usize]).min(need);
            need -= take;
            if need > moved.pos - start {
                // More than the slots before it, spare or not.
                return None;
            }
            self.chain
                .push((before, moved.pos - need, moved.cap - take));
            at = moved.pos;
        }
        Some(at)
    }

    /// Make [`Self::dirty`] staged writes: sorted, each at least
    /// [`STAGED_SLOTS`] slots within the list, and merged. False when they
    /// are more than [`STAGED_RANGES`] (past four times as many they are
    /// not sorted), or the list is shorter than one staged write.
    pub(crate) fn stage_ranges(&mut self) -> bool {
        let len = self.order.len() as u32;
        if self.dirty.len() > 4 * STAGED_RANGES || len < STAGED_SLOTS {
            return false;
        }
        self.dirty.sort_unstable();
        let mut kept = 0;
        for at in 0..self.dirty.len() {
            let (mut start, mut end) = self.dirty[at];
            if end - start < STAGED_SLOTS {
                end = (start + STAGED_SLOTS).min(len);
                start = start.min(end - STAGED_SLOTS);
            }
            if kept > 0 && start <= self.dirty[kept - 1].1 {
                let last = &mut self.dirty[kept - 1].1;
                *last = (*last).max(end);
            } else {
                self.dirty[kept] = (start, end);
                kept += 1;
            }
        }
        self.dirty.truncate(kept);
        kept <= STAGED_RANGES
    }

    /// The bytes of [`Self::dirty`]'s slots.
    pub(crate) fn dirty_bytes(&self) -> u64 {
        self.dirty
            .iter()
            .map(|&(start, end)| u64::from(end - start) * 4)
            .sum()
    }

    /// One direct draw per run in painter's order, a barrier for each
    /// barrier; with `merge`, a run whose records follow the last draw's
    /// of the same kind and pipeline (and series pipeline index) joins it. Nothing
    /// goes in the order list.
    pub(crate) fn per_run(&mut self, painter: &[PRun], merge: bool) {
        self.patchable = false;
        self.held = 0;
        self.dirty.clear();
        self.order.clear();
        self.items.clear();
        self.starts.clear();
        self.extra = 0;
        self.cut = 0..0;
        let (slim_on, hollow) = (self.split.slim, self.split.hollow);
        for entry in painter {
            if entry.slot == BARRIER {
                self.items.push(Item::BARRIER);
                continue;
            }
            if entry.count == 0 {
                continue;
            }
            let full = !(slim_on && entry.is_slim());
            let inset = full && hollow && entry.slot == QUAD_SLOT && (!slim_on || entry.is_inset());
            if merge
                && let Some(last) = self.items.last_mut()
                && last.slot == entry.slot
                && !last.is_ordered()
                && last.is_full() == full
                && last.pipe == entry.pipe
                && last.first + last.count == entry.first
            {
                last.count += entry.count;
                last.or_inset(inset);
                continue;
            }
            self.items.push(Item::new(
                entry.slot,
                false,
                full,
                entry.pipe,
                inset,
                entry.first,
                entry.count,
            ));
        }
    }

    /// Reserve the order list and its slot map at a ring region's
    /// `capacity` instances, so they never grow on the frame path.
    pub(crate) fn reserve(&mut self, capacity: u32) {
        self.order.reserve(capacity as usize);
        self.owner.reserve(capacity as usize);
    }

    /// Lists never built with spans, every scratch reserved for builds of
    /// at most `slots` instances, `epochs` epochs, `entries` painter
    /// entries and `buckets` buckets ([`Self::buckets`]): such a build
    /// never grows them. The damage lists.
    pub(crate) fn without_spans(slots: u32, epochs: usize, entries: usize, buckets: usize) -> Self {
        let mut lists = Self {
            no_spans: true,
            ..Self::default()
        };
        lists.order.reserve(slots as usize);
        lists.epoch_base.reserve(epochs);
        lists.units.reserve(entries);
        lists.by_bucket.reserve(entries);
        // A bucket's sub-lists are one more than its units.
        let subs = buckets + entries;
        for scratch in [
            &mut lists.unit_count,
            &mut lists.sub_base,
            &mut lists.passed,
        ] {
            scratch.reserve(buckets);
        }
        lists.blocks.reserve(buckets);
        for scratch in [
            &mut lists.counts,
            &mut lists.offsets,
            &mut lists.ends,
            &mut lists.live,
            &mut lists.filled,
        ] {
            scratch.reserve(subs);
        }
        lists.sub_slot.reserve(subs);
        lists.sub_full.reserve(subs);
        lists.sub_pipe.reserve(subs);
        lists.last_pipe.reserve(buckets);
        lists.sub_item.reserve(subs);
        // A draw per sub-list and per unit, and a barrier per epoch.
        lists.items.reserve(subs + entries + epochs);
        lists
    }

    /// The buckets a build over epochs whose highest layers are
    /// `max_layer` takes: per epoch, its layers times the kinds.
    pub(crate) fn buckets(max_layer: &[u32]) -> usize {
        max_layer.iter().map(|&top| top as usize + 1).sum::<usize>() * S
    }

    /// Reserve the spans for `entries` painter entries and the rewritten
    /// ranges for `changes` changed entries a frame.
    pub(crate) fn reserve_spans(&mut self, entries: usize, changes: usize) {
        self.spans.reserve(entries);
        self.dirty.reserve(changes);
        self.chain.reserve(REACH);
    }

    /// The bytes its scratch holds room for. For tests that nothing grows.
    #[cfg(feature = "testing")]
    pub(crate) fn capacity(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        bytes(&self.order)
            + bytes(&self.items)
            + bytes(&self.epoch_base)
            + bytes(&self.units)
            + bytes(&self.by_bucket)
            + bytes(&self.blocks)
            + bytes(&self.sub_base)
            + bytes(&self.unit_count)
            + bytes(&self.passed)
            + bytes(&self.counts)
            + bytes(&self.offsets)
            + bytes(&self.ends)
            + bytes(&self.spans)
            + bytes(&self.owner)
            + bytes(&self.live)
            + bytes(&self.sub_slot)
            + bytes(&self.sub_full)
            + bytes(&self.sub_item)
            + bytes(&self.starts)
            + bytes(&self.filled)
            + bytes(&self.dirty)
            + bytes(&self.chain)
            + bytes(&self.sub_pipe)
            + bytes(&self.last_pipe)
    }
}

/// Make `scratch` hold `len` items without growing.
fn room<T>(scratch: &mut Vec<T>, len: usize) {
    scratch.reserve(len.saturating_sub(scratch.len()));
}

/// The spare slots of `span`, whose entry is `entry` as it stands now: a
/// grow may take them. An entry of no records keeps one, so every span
/// holds a slot and keeps its place: a piece's bound follows the entry
/// that starts it ([`Lists::starts`]).
const fn spare(span: Span, entry: PRun) -> u32 {
    span.cap
        .saturating_sub(if entry.count > 0 { entry.count } else { 1 })
}

/// Fill a span's `slots`: `count` records from `first` (as many as fit),
/// then [`SKIP`].
fn write_span(slots: &mut [u32], first: u32, count: u32) {
    let held = (count as usize).min(slots.len());
    let (records, spare) = slots.split_at_mut(held);
    for (slot, record) in records.iter_mut().zip(first..) {
        *slot = record;
    }
    spare.fill(SKIP);
}

/// Whether the segment of painter entry `at` holds `direct_min` or more
/// records of the entry's kind, so a change may make or break a direct
/// unit; `segment` keeps the last segment read and its records.
fn near_direct(
    painter: &[PRun],
    at: usize,
    segment: &mut (u32, [u32; S]),
    direct_min: u32,
) -> bool {
    let entry = &painter[at];
    if segment.0 != entry.seg {
        *segment = (entry.seg, segment_records(painter, at));
    }
    segment
        .1
        .get(entry.slot as usize)
        .is_some_and(|&records| records >= direct_min)
}

/// The records of each kind of the segment whose painter entry is `at`:
/// its entries lie side by side.
fn segment_records(painter: &[PRun], at: usize) -> [u32; S] {
    let seg = painter[at].seg;
    let start = painter[..at]
        .iter()
        .rposition(|entry| entry.seg != seg)
        .map_or(0, |before| before + 1);
    let mut records = [0u32; S];
    for entry in painter[start..].iter().take_while(|entry| entry.seg == seg) {
        if let Some(kind) = records.get_mut(entry.slot as usize) {
            *kind += entry.count;
        }
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Lists {
        /// [`Lists::build`], told whether the painter list holds a full
        /// entry as the store counts it.
        fn build_any(
            &mut self,
            painter: &[PRun],
            layer: &[u32],
            max_layer: &[u32],
            direct_min: u32,
            capacity: u32,
            spans: bool,
        ) -> Result<(), u64> {
            let any_full = painter.iter().any(|entry| entry.is_full());
            let series = painter.iter().any(|entry| entry.slot == SERIES);
            self.build(
                painter, layer, max_layer, direct_min, capacity, spans, any_full, series,
            )
        }
    }

    fn run(seg: u32, slot: u8, first: u32, count: u32) -> PRun {
        PRun {
            first,
            count,
            run: 0,
            seg,
            slot,
            pipe: 0,
            class: PRun::SLIM,
        }
    }

    #[test]
    fn lists_go_by_layer_then_kind_in_painter_order() {
        // Two segments: a quad (0), lines (1), a quad (0); layers 0, 1, 2.
        let painter = [
            run(0, 0, 10, 1),
            run(0, 1, 50, 4),
            run(0, 0, 11, 1),
            run(1, 0, 20, 1),
            run(1, 1, 60, 4),
            run(1, 0, 21, 1),
        ];
        let layer = [0, 1, 2, 0, 1, 2];
        let mut lists = Lists::default();
        assert_eq!(
            lists.build_any(&painter, &layer, &[2], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(
            lists.order,
            [10, 20, 50, 51, 52, 53, 60, 61, 62, 63, 11, 21],
            "layer 0 quads, layer 1 lines, layer 2 quads"
        );
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.is_ordered(), i.first, i.count))
            .collect();
        assert_eq!(draws, [(0, true, 0, 2), (1, true, 2, 8), (0, true, 10, 2)]);
        assert_eq!(lists.ordered_instances(), 12);
        assert_eq!(lists.spare_slots(), 0, "an exact build has no spare slots");
    }

    #[test]
    fn a_big_unit_draws_direct_and_splits_its_list() {
        // Segment 1's two quad runs are contiguous: 3 + 2 = 5 >= 4.
        let painter = [
            run(0, 0, 100, 1),
            run(1, 0, 7, 3),
            run(1, 0, 10, 2),
            run(2, 0, 200, 1),
        ];
        let mut lists = Lists::default();
        assert_eq!(
            lists.build_any(&painter, &[0; 4], &[0], 4, 1 << 10, false),
            Ok(())
        );
        assert_eq!(lists.order, [100, 200]);
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.is_ordered(), i.first, i.count))
            .collect();
        assert_eq!(draws, [(0, true, 0, 1), (0, false, 7, 5), (0, true, 1, 1)]);
        // Not contiguous: no unit.
        let painter = [run(1, 0, 7, 3), run(1, 0, 11, 2)];
        assert_eq!(
            lists.build_any(&painter, &[0; 2], &[0], 4, 1 << 10, false),
            Ok(())
        );
        assert_eq!(lists.items.len(), 1);
        assert!(lists.items[0].is_ordered());
    }

    #[test]
    fn scattered_lists_equal_each_buckets_runs_in_painter_order() {
        // Runs of 1 to 6 records over two kinds and three layers in two
        // epochs, and one unit: drawn in turn, the draws give each epoch's
        // layers, each layer's kinds and each bucket's runs in painter's
        // order, whatever width the scatter wrote them at.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        let (mut state, mut next) = (7u32, 1000u32);
        for seg in 0..400u32 {
            if seg == 200 {
                painter.push(PRun {
                    slot: BARRIER,
                    ..PRun::default()
                });
                layer.push(0);
                continue;
            }
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let count = (state >> 16) % 6 + 1;
            painter.push(run(seg, ((state >> 8) % 2) as u8, next, count));
            layer.push((state >> 4) % 3);
            next += count + 3;
        }
        painter.insert(50, run(9999, 0, 50_000, 8));
        layer.insert(50, 1);
        let mut lists = Lists::default();
        assert_eq!(
            lists.build_any(&painter, &layer, &[2, 2], 8, 1 << 12, false),
            Ok(())
        );
        assert_eq!(lists.units.len(), 1, "the 8-record run is a unit");
        let mut drawn = Vec::new();
        for item in &lists.items {
            match (item.slot, item.is_ordered()) {
                (BARRIER, _) => drawn.push(u32::MAX),
                (_, true) => drawn.extend_from_slice(
                    &lists.order[item.first as usize..(item.first + item.count) as usize],
                ),
                (_, false) => drawn.extend(item.first..item.first + item.count),
            }
        }
        let barrier = painter.iter().position(|run| run.slot == BARRIER).unwrap();
        let mut wanted = Vec::new();
        for (epoch, range) in [0..barrier, barrier + 1..painter.len()]
            .into_iter()
            .enumerate()
        {
            if epoch > 0 {
                wanted.push(u32::MAX);
            }
            for at_layer in 0..3 {
                for slot in 0..2u8 {
                    for at in range.clone() {
                        let run = painter[at];
                        if layer[at] == at_layer && run.slot == slot {
                            wanted.extend(run.first..run.first + run.count);
                        }
                    }
                }
            }
        }
        assert_eq!(drawn, wanted);
    }

    #[test]
    fn barriers_split_epochs_and_overflow_builds_nothing() {
        let painter = [
            run(0, 1, 5, 2),
            PRun {
                slot: BARRIER,
                ..PRun::default()
            },
            run(1, 0, 9, 1),
        ];
        let mut lists = Lists::default();
        assert_eq!(
            lists.build_any(&painter, &[0, 0, 0], &[0, 0], 4096, 3, false),
            Ok(())
        );
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.is_ordered(), i.first, i.count))
            .collect();
        assert_eq!(
            draws,
            [(1, true, 0, 2), (BARRIER, false, 0, 0), (0, true, 2, 1)]
        );
        assert_eq!(
            lists.build_any(&painter, &[0, 0, 0], &[0, 0], 4096, 2, false),
            Err(3),
            "3 instances past 2"
        );
        lists.per_run(&painter, true);
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.is_ordered(), i.first, i.count))
            .collect();
        assert_eq!(
            draws,
            [(1, false, 5, 2), (BARRIER, false, 0, 0), (0, false, 9, 1)]
        );
    }

    /// Lists built with spans and room for `changes` changed entries.
    fn spanned() -> Lists {
        let mut lists = Lists::default();
        lists.reserve_spans(1024, 1024);
        lists
    }

    /// The records the draws read in turn, spare slots left out; a
    /// barrier as `u32::MAX`.
    fn drawn(lists: &Lists) -> Vec<u32> {
        let mut drawn = Vec::new();
        for item in &lists.items {
            match (item.slot, item.is_ordered()) {
                (BARRIER, _) => drawn.push(u32::MAX),
                (_, true) => drawn.extend(
                    lists.order[item.first as usize..(item.first + item.count) as usize]
                        .iter()
                        .filter(|&&slot| slot != SKIP),
                ),
                (_, false) => drawn.extend(item.first..item.first + item.count),
            }
        }
        drawn
    }

    /// What a patched list must hold: every slot is its owner's span's,
    /// each span its entry's records then spare slots, spans side by side
    /// within their sub-list, and each sub-list's records counted.
    fn check_spans(lists: &Lists, painter: &[PRun]) {
        let mut live = vec![0u32; lists.counts.len()];
        let mut at = 0usize;
        while at < lists.order.len() {
            let index = lists.owner[at];
            let span = lists.span_of(index).expect("each slot's owner has a span");
            assert_eq!(span.pos as usize, at, "spans lie side by side");
            let entry = painter[index as usize];
            assert!(entry.count <= span.cap, "{entry:?} fits {span:?}");
            assert_eq!(span.held, entry.count);
            for k in 0..span.cap {
                let slot = lists.order[(span.pos + k) as usize];
                let wanted = if k < entry.count {
                    entry.first + k
                } else {
                    SKIP
                };
                assert_eq!(slot, wanted, "slot {k} of {span:?}");
                assert_eq!(lists.owner[(span.pos + k) as usize], index);
            }
            assert!(span.pos + span.cap <= lists.ends[span.sub()]);
            live[span.sub()] += span.held;
            at += span.cap as usize;
        }
        assert_eq!(live, lists.live, "each sub-list's records");
        assert_eq!(
            lists.spare_slots(),
            lists.ordered_instances() - live.iter().sum::<u32>()
        );
    }

    #[test]
    fn patched_lists_draw_what_a_build_draws() {
        // Runs of 0 to 5 records over two kinds and three layers in two
        // epochs, and a unit; each round changes some entries' first
        // records and counts (a few to 0), as a frame whose segments'
        // blocks moved does, and turns a quad entry or two full or slim, at
        // a threshold of four, so pieces are cut beside the unit, the
        // barrier and other buckets' draws. Patched or built again, the
        // lists draw what an exact build of the same painter list draws;
        // with spans their classes and pieces hold, and no slim draw holds
        // a full record.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        let (mut state, mut next) = (7u32, 1000u32);
        let mut step = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            state >> 8
        };
        for seg in 0..300u32 {
            if seg == 150 {
                painter.push(PRun {
                    slot: BARRIER,
                    seg,
                    ..PRun::default()
                });
                layer.push(0);
                continue;
            }
            let count = step() % 6;
            painter.push(run(seg, (step() % 2) as u8, next, count));
            layer.push(step() % 3);
            next += 8;
        }
        painter.insert(40, run(9999, 0, 50_000, 8));
        layer.insert(40, 1);
        let split = Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        };
        let mut lists = spanned();
        lists.set_split(split);
        let mut exact = Lists::default();
        exact.set_split(split);
        assert_eq!(
            lists.build_any(&painter, &layer, &[2, 2], 8, 1 << 12, true),
            Ok(())
        );
        check_spans(&lists, &painter);
        let (mut patched, mut relayouts, mut grows, mut exacts) = (0, 0, 0, 0);
        let mut flips = 0;
        for round in 0..400 {
            let mut changed = Vec::new();
            for _ in 0..=step() % 6 {
                let at = (step() as usize) % painter.len();
                if painter[at].slot == BARRIER || changed.contains(&(at as u32)) {
                    continue;
                }
                let count = if round % 50 == 49 { 0 } else { 1 + step() % 5 };
                if lists
                    .span_of(at as u32)
                    .is_some_and(|span| count > span.cap)
                {
                    grows += 1;
                }
                painter[at].first = next;
                painter[at].count = count;
                next += 8;
                changed.push(at as u32);
            }
            if round % 40 == 20 && !changed.contains(&40) {
                // The unit's segment moves, eight records or more: no
                // slack lets a patch take it, so the lists build exactly.
                painter[40].first = next;
                painter[40].count = 8 + step() % 3;
                next += 16;
                changed.push(40);
            }
            // A quad entry or two of some records turn full or slim, moved
            // or not (the unit's class stays; an entry of none holds no
            // span, and the store keeps no run of no records to flip).
            let moved = changed.len();
            for _ in 0..step() % 3 {
                let at = (step() as usize) % painter.len();
                if painter[at].slot == 0 && painter[at].count > 0 && at != 40 {
                    painter[at].class ^= PRun::FULL;
                    if !changed.contains(&(at as u32)) {
                        changed.push(at as u32);
                    }
                    flips += 1;
                }
            }
            // As the encoder goes: patched, else built again as the patch
            // says (exactly, then with spans on the next round).
            let patch = lists.patch(&painter, &changed, 8);
            if patch == Patch::Done {
                patched += 1;
                check_spans(&lists, &painter);
                assert!(!lists.dirty.is_empty() || moved == 0);
                check_classes(&lists, &painter);
                check_slim_draws(&lists, &painter);
            } else {
                relayouts += 1;
                exacts += u32::from(patch == Patch::Exact);
                let spans = patch == Patch::Spans;
                assert_eq!(
                    lists.build_any(&painter, &layer, &[2, 2], 8, 1 << 12, spans),
                    Ok(())
                );
                if spans {
                    check_spans(&lists, &painter);
                    check_classes(&lists, &painter);
                } else {
                    assert_eq!(lists.spare_slots(), 0);
                }
                check_slim_draws(&lists, &painter);
            }
            assert_eq!(
                exact.build_any(&painter, &layer, &[2, 2], 8, 1 << 12, false),
                Ok(())
            );
            assert_eq!(drawn(&lists), drawn(&exact), "round {round}");
            assert!(lists.ordered_instances() >= exact.ordered_instances());
        }
        let counts = format!(
            "{patched} patched, {relayouts} built again ({exacts} exactly, {} without room for \
             pieces), {grows} grows, {flips} flips",
            lists.no_room
        );
        eprintln!("{counts}");
        // The flips cut the sub-lists into blocks (about 60 of them, against
        // 19 with none), each holding its share of the slack, so more grows
        // find no spare slot in reach and build again: about 250 rounds
        // patch, against 313 with no flip. The room a build makes holds
        // every cut.
        assert!(
            patched > 200
                && relayouts > exacts
                && exacts > 0
                && grows > 50
                && flips > 100
                && lists.no_room == 0,
            "{counts}"
        );
    }

    /// No slim draw of `lists` holds a full record of `painter`.
    fn check_slim_draws(lists: &Lists, painter: &[PRun]) {
        let full: std::collections::HashSet<(u8, u32)> = painter
            .iter()
            .filter(|entry| entry.is_full())
            .flat_map(|entry| (entry.first..entry.first + entry.count).map(|r| (entry.slot, r)))
            .collect();
        for item in lists
            .items
            .iter()
            .filter(|item| !item.is_full() && item.slot != BARRIER)
        {
            let range = item.first as usize..(item.first + item.count) as usize;
            let records: Vec<u32> = if item.is_ordered() {
                lists.order[range]
                    .iter()
                    .copied()
                    .filter(|&slot| slot != SKIP)
                    .collect()
            } else {
                (item.first..item.first + item.count).collect()
            };
            assert!(
                records.iter().all(|&r| !full.contains(&(item.slot, r))),
                "a slim draw of a full record: {item:?}"
            );
        }
    }

    /// A quad run of `count` records at `first` in segment `seg`, slim or
    /// full.
    fn quad_run(seg: u32, first: u32, count: u32, slim: bool) -> PRun {
        PRun {
            class: if slim { PRun::SLIM } else { PRun::FULL },
            ..run(seg, 0, first, count)
        }
    }

    /// The draws as (ordered, full, count).
    fn classes(lists: &Lists) -> Vec<(bool, bool, u32)> {
        lists
            .items
            .iter()
            .map(|item| (item.is_ordered(), item.is_full(), item.count))
            .collect()
    }

    /// Lists built with spans and the slim pipeline on, against the
    /// painter list they were patched to: each spanned entry counted as it
    /// stands and sitting whole in one piece of its sub-list; each
    /// sub-list's pieces side by side over its slots, slim and full in turn,
    /// each starting at its entry's span, and each full exactly while it
    /// holds a full entry; each sub-list's full entries and the pieces past
    /// one per sub-list counted, and each sub-list in pieces within the
    /// range [`Lists::follow`] walks.
    fn check_classes(lists: &Lists, painter: &[PRun]) {
        let mut fulls = vec![0u32; lists.items.len()];
        let mut counted = vec![0u32; lists.sub_full.len()];
        for (index, entry) in painter.iter().enumerate() {
            if let Some(span) = lists.span_of(index as u32) {
                assert_eq!(
                    span.full(),
                    entry.is_full(),
                    "entry {index} counted as it stands"
                );
                assert!(lists.sits(span), "entry {index} sits in its piece");
                fulls[lists.piece_at(lists.pieces(span.sub()), span.pos)] += u32::from(span.full());
                counted[span.sub()] += u32::from(span.full());
            }
        }
        let full_counts: Vec<u32> = lists
            .sub_full
            .iter()
            .map(|&entry| entry & SUB_FULL_COUNT)
            .collect();
        assert_eq!(full_counts, counted, "each sub-list's full entries");
        let mut extra = 0;
        for sub in 0..lists.sub_item.len() {
            let pieces = lists.pieces(sub);
            extra += pieces.len().saturating_sub(1);
            assert!(
                pieces.len() < 2 || lists.cut.contains(&sub),
                "sub-list {sub} in pieces, past {:?}",
                lists.cut
            );
            let mut at = lists.ends[sub] - lists.counts[sub];
            for piece in pieces.clone() {
                let item = lists.items[piece];
                assert_eq!(item.first, at, "sub-list {sub}'s pieces side by side");
                let start = lists.starts[piece];
                assert_eq!(lists.owner[at as usize], start, "piece {piece}'s entry");
                assert_eq!(lists.spans[start as usize].pos, at);
                if piece > pieces.start {
                    assert_ne!(item.is_full(), lists.items[piece - 1].is_full(), "in turn");
                }
                assert_eq!(item.is_full(), fulls[piece] > 0, "piece {piece}: {item:?}");
                at += item.count;
            }
            if !pieces.is_empty() {
                assert_eq!(at, lists.ends[sub], "sub-list {sub}'s pieces cover it");
            }
        }
        assert_eq!(
            lists.extra as usize, extra,
            "the pieces past one a sub-list"
        );
    }

    /// The pieces sub-list `sub` draws in at its threshold, from its spans
    /// as they count: full over each full span, and slim over each gap
    /// between them (or to the sub-list's ends) of [`Lists::least`] slots or
    /// more, a shorter one joining the full piece; as (full, first, slots).
    /// What a patch keeps on a sub-list built with no full entry.
    fn canonical(lists: &Lists, sub: usize) -> Vec<(bool, u32, u32)> {
        let least = lists.least();
        let (start, end) = (lists.ends[sub] - lists.counts[sub], lists.ends[sub]);
        // As (full, first, past).
        let mut pieces: Vec<(bool, u32, u32)> = Vec::new();
        let (mut at, mut cursor) = (start, start);
        while at < end {
            let span = lists.spans[lists.owner[at as usize] as usize];
            let past = span.pos + span.cap;
            if span.full() {
                match pieces.last_mut() {
                    Some(open) if span.pos - cursor < least => open.2 = past,
                    None if span.pos - cursor < least => pieces.push((true, start, past)),
                    _ => {
                        pieces.push((false, cursor, span.pos));
                        pieces.push((true, span.pos, past));
                    }
                }
                cursor = past;
            }
            at = past;
        }
        match pieces.last_mut() {
            None => pieces.push((false, start, end)),
            Some(open) if end - cursor < least => open.2 = end,
            Some(_) => pieces.push((false, cursor, end)),
        }
        pieces
            .into_iter()
            .map(|(full, first, past)| (full, first, past - first))
            .collect()
    }

    /// Sub-list `sub`'s pieces as (full, first, slots).
    fn pieces_of(lists: &Lists, sub: usize) -> Vec<(bool, u32, u32)> {
        lists.items[lists.pieces(sub)]
            .iter()
            .map(|item| (item.is_full(), item.first, item.count))
            .collect()
    }

    #[test]
    fn a_bucket_without_long_slim_blocks_is_one_draw() {
        // Every entry slim: one slim draw.
        let slim: Vec<PRun> = (0..6).map(|i| quad_run(i, 10 * i, 3, true)).collect();
        let mut lists = Lists::default();
        assert_eq!(
            lists.build_any(&slim, &[0; 6], &[0], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(classes(&lists), [(true, false, 18)]);
        // A full entry among short slim blocks: one full draw.
        let mut mixed = slim.clone();
        mixed[3].class = PRun::FULL;
        assert_eq!(
            lists.build_any(&mixed, &[0; 6], &[0], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(classes(&lists), [(true, true, 18)]);
        // The other kinds' entries are slim: no full draw.
        let lines: Vec<PRun> = (0..3).map(|i| run(i, 1, 10 * i, 2)).collect();
        assert_eq!(
            lists.build_any(&lines, &[0; 3], &[0], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(classes(&lists), [(true, false, 6)]);
    }

    /// A threshold under the slim blocks of 300 records the next tests cut.
    const AT_256: Split = Split {
        slim_min: 256,
        slim: true,
        hollow: true,
    };

    #[test]
    fn long_slim_blocks_between_full_entries_draw_slim() {
        // At a threshold of 256.
        let painter = [
            quad_run(0, 0, 1, false),
            // 300 slim records in two runs: a block of its own.
            quad_run(1, 10, 200, true),
            quad_run(2, 300, 100, true),
            quad_run(3, 500, 1, false),
            // 10: joins the full draw.
            quad_run(4, 600, 10, true),
            quad_run(5, 700, 1, false),
            // A block at the end of the list.
            quad_run(6, 800, 300, true),
        ];
        let wanted: Vec<u32> = painter
            .iter()
            .flat_map(|entry| entry.first..entry.first + entry.count)
            .collect();
        let mut lists = Lists::default();
        lists.set_split(AT_256);
        for spans in [false, true] {
            assert_eq!(
                lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, spans),
                Ok(())
            );
            let held: Vec<_> = classes(&lists)
                .into_iter()
                .map(|(ordered, full, _)| (ordered, full))
                .collect();
            assert_eq!(
                held,
                [(true, true), (true, false), (true, true), (true, false)],
                "with spans {spans}"
            );
            assert_eq!(drawn(&lists), wanted, "painter's order, with spans {spans}");
        }
        assert_eq!(
            lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, false),
            Ok(())
        );
        assert_eq!(
            classes(&lists),
            [
                (true, true, 1),
                (true, false, 300),
                (true, true, 12),
                (true, false, 300)
            ],
            "an exact build's"
        );
        // Under the threshold, or with the slim pipeline off: one full draw.
        for split in [
            Split {
                slim_min: 301,
                slim: true,
                hollow: true,
            },
            Split {
                slim_min: 0,
                slim: false,
                hollow: true,
            },
        ] {
            lists.set_split(split);
            assert_eq!(
                lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, false),
                Ok(())
            );
            assert_eq!(classes(&lists), [(true, true, 613)], "{split:?}");
        }
        // A block that starts the list needs no marker before it.
        lists.set_split(AT_256);
        let leading = [quad_run(0, 0, 300, true), quad_run(1, 400, 1, false)];
        assert_eq!(
            lists.build_any(&leading, &[0; 2], &[0], 4096, 1 << 12, false),
            Ok(())
        );
        assert_eq!(classes(&lists), [(true, false, 300), (true, true, 1)]);
        assert_eq!(lists.units.len(), 1, "one marker, before the full entry");
    }

    #[test]
    fn direct_units_end_a_stretch_and_keep_their_class() {
        // A full entry, a long slim block, a direct unit (slim), a long
        // slim block, a full entry: the unit splits the list, and each
        // stretch cuts its block out (at a threshold of 256).
        let painter = [
            quad_run(0, 0, 1, false),
            quad_run(1, 10, 300, true),
            quad_run(2, 1000, 5000, true),
            quad_run(3, 7000, 300, true),
            quad_run(4, 8000, 1, false),
            // A unit with a full run in it draws full.
            quad_run(5, 9000, 3000, true),
            quad_run(5, 12_000, 2000, false),
        ];
        let mut lists = Lists::default();
        lists.set_split(AT_256);
        assert_eq!(
            lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, false),
            Ok(())
        );
        assert_eq!(
            classes(&lists),
            [
                (true, true, 1),
                (true, false, 300),
                (false, false, 5000),
                (true, false, 300),
                (true, true, 1),
                (false, true, 5000),
            ]
        );
        let wanted: Vec<u32> = painter
            .iter()
            .flat_map(|entry| entry.first..entry.first + entry.count)
            .collect();
        assert_eq!(drawn(&lists), wanted);
    }

    #[test]
    fn split_lists_draw_each_buckets_runs_in_painter_order() {
        // Runs of 1 to 40 records over two kinds and three layers in two
        // epochs, a few units, a third of the quads full: whatever the
        // threshold, the draws give each bucket's runs in painter's order,
        // and a slim draw holds only slim records.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        let (mut state, mut next) = (11u32, 1000u32);
        let mut step = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            state >> 8
        };
        for seg in 0..600u32 {
            if seg == 300 {
                painter.push(PRun {
                    slot: BARRIER,
                    ..PRun::default()
                });
                layer.push(0);
                continue;
            }
            let count = if step() % 50 == 0 {
                64
            } else {
                step() % 40 + 1
            };
            let slot = (step() % 2) as u8;
            painter.push(PRun {
                class: if slot != 0 || step() % 3 != 0 {
                    PRun::SLIM
                } else {
                    PRun::FULL
                },
                ..run(seg, slot, next, count)
            });
            layer.push(step() % 3);
            next += count + 3;
        }
        let mut slim_of = std::collections::HashMap::new();
        for entry in &painter {
            for record in entry.first..entry.first + entry.count {
                slim_of.insert((entry.slot, record), entry.is_slim());
            }
        }
        let mut wanted = Vec::new();
        let barrier = painter.iter().position(|run| run.slot == BARRIER).unwrap();
        for (epoch, range) in [0..barrier, barrier + 1..painter.len()]
            .into_iter()
            .enumerate()
        {
            if epoch > 0 {
                wanted.push(u32::MAX);
            }
            for at_layer in 0..3 {
                for slot in 0..2u8 {
                    for at in range.clone() {
                        let run = painter[at];
                        if layer[at] == at_layer && run.slot == slot {
                            wanted.extend(run.first..run.first + run.count);
                        }
                    }
                }
            }
        }
        let mut lists = spanned();
        let mut draws = Vec::new();
        for slim_min in [0, 1, 30, 100, 400, u32::MAX] {
            lists.set_split(Split {
                slim_min,
                slim: true,
                hollow: true,
            });
            for spans in [false, true] {
                assert_eq!(
                    lists.build_any(&painter, &layer, &[2, 2], 64, 1 << 14, spans),
                    Ok(())
                );
                assert_eq!(drawn(&lists), wanted, "slim_min {slim_min}, spans {spans}");
                for item in lists.items.iter().filter(|item| item.slot != BARRIER) {
                    let records: Vec<u32> = if item.is_ordered() {
                        lists.order[item.first as usize..(item.first + item.count) as usize]
                            .iter()
                            .copied()
                            .filter(|&slot| slot != SKIP)
                            .collect()
                    } else {
                        (item.first..item.first + item.count).collect()
                    };
                    let slim = records.iter().all(|&r| slim_of[&(item.slot, r)]);
                    assert!(
                        item.is_full() || slim,
                        "a slim draw of full records: {item:?}"
                    );
                    assert!(
                        item.slot == 0 || !item.is_full(),
                        "this test's full entries are quads: {item:?}"
                    );
                }
            }
            draws.push(lists.items.len());
        }
        // More cut out at a lower threshold; at none, no marker.
        assert!(draws.windows(2).all(|pair| pair[0] >= pair[1]), "{draws:?}");
        assert!(draws[0] > draws[5], "{draws:?}");
    }

    /// A series entry of segment `seg`: one record at `first`, drawn with
    /// pipeline `pipe`.
    fn series(seg: u32, first: u32, pipe: u8) -> PRun {
        PRun {
            pipe,
            ..run(seg, SERIES, first, 1)
        }
    }

    /// Each draw's kind, pipeline index and the records it reads, spare slots left
    /// out.
    fn by_pipe(lists: &Lists) -> Vec<(u8, bool, u8, Vec<u32>)> {
        lists
            .items
            .iter()
            .map(|item| {
                let range = item.first as usize..(item.first + item.count) as usize;
                let records = if item.is_ordered() {
                    lists.order[range]
                        .iter()
                        .copied()
                        .filter(|&slot| slot != SKIP)
                        .collect()
                } else {
                    (item.first..item.first + item.count).collect()
                };
                (item.slot, item.is_ordered(), item.pipe, records)
            })
            .collect()
    }

    /// While the store holds series draws, a series bucket is cut where the
    /// pipeline changes, in painter's order: each sub-list draws with one
    /// pipeline, and each change costs one draw. A build told there are
    /// none walks the three kinds before series draws, a bucket each a
    /// layer, as a window with no chart does.
    #[test]
    fn series_pipelines_cut_their_bucket_in_painter_order() {
        use crate::kinds::{PIPE_AREA, PIPE_GENERAL, PIPE_LINE};
        let painter = [
            series(0, 10, PIPE_LINE),
            series(1, 20, PIPE_LINE),
            run(2, 0, 5, 1),
            series(3, 30, PIPE_AREA),
            series(4, 40, PIPE_GENERAL),
            series(5, 50, PIPE_LINE),
        ];
        let layer = [0; 6];
        for spans in [false, true] {
            let mut lists = spanned();
            let built = lists.build(&painter, &layer, &[0], 4096, 1 << 10, spans, false, true);
            assert_eq!(built, Ok(()));
            assert_eq!(
                (lists.kinds(), lists.unit_count.len()),
                (4, 4),
                "spans {spans}: every kind's bucket"
            );
            assert_eq!(
                by_pipe(&lists),
                [
                    (0, true, 0, vec![5]),
                    (SERIES, true, PIPE_LINE, vec![10, 20]),
                    (SERIES, true, PIPE_AREA, vec![30]),
                    (SERIES, true, PIPE_GENERAL, vec![40]),
                    (SERIES, true, PIPE_LINE, vec![50]),
                ],
                "spans {spans}"
            );
            // One pipeline throughout: one draw.
            let lines = painter.map(|entry| PRun {
                pipe: if entry.slot == SERIES { PIPE_LINE } else { 0 },
                ..entry
            });
            let built = lists.build(&lines, &layer, &[0], 4096, 1 << 10, spans, false, true);
            assert_eq!(built, Ok(()));
            assert_eq!(
                by_pipe(&lists),
                [
                    (0, true, 0, vec![5]),
                    (SERIES, true, PIPE_LINE, vec![10, 20, 30, 40, 50]),
                ],
                "spans {spans}"
            );
            let quad = [run(2, 0, 5, 1)];
            let built = lists.build(&quad, &[0], &[0], 4096, 1 << 10, spans, false, false);
            assert_eq!(built, Ok(()));
            assert_eq!(
                (lists.kinds(), lists.unit_count.len()),
                (3, 3),
                "spans {spans}: no series held, three kinds' buckets"
            );
            assert_eq!(
                by_pipe(&lists),
                [(0, true, 0, vec![5])],
                "spans {spans}, no series held"
            );
        }
    }

    /// A direct unit holds one series pipeline: a segment's series runs
    /// back to back join only within one, and a unit splits the bucket's
    /// pipelines as it splits its list.
    #[test]
    fn a_direct_series_unit_holds_one_pipeline() {
        use crate::kinds::{PIPE_AREA, PIPE_GENERAL, PIPE_LINE};
        let painter = [
            series(7, 100, PIPE_LINE),
            series(7, 101, PIPE_LINE),
            PRun {
                count: 2,
                ..series(7, 102, PIPE_AREA)
            },
            series(7, 104, PIPE_GENERAL),
            series(8, 200, PIPE_GENERAL),
        ];
        let layer = [0; 5];
        let mut lists = Lists::default();
        let built = lists.build(&painter, &layer, &[0], 2, 1 << 10, false, false, true);
        assert_eq!(built, Ok(()));
        assert_eq!(
            by_pipe(&lists),
            [
                (SERIES, false, PIPE_LINE, vec![100, 101]),
                (SERIES, false, PIPE_AREA, vec![102, 103]),
                (SERIES, true, PIPE_GENERAL, vec![104, 200]),
            ]
        );
    }

    /// A patch moves series entries within their sub-lists: each draw
    /// keeps its pipeline.
    #[test]
    fn a_patch_keeps_each_series_draw_s_pipeline() {
        use crate::kinds::{PIPE_AREA, PIPE_LINE};
        let mut painter: Vec<PRun> = (0..12)
            .map(|i| series(i, 10 * i, if i < 6 { PIPE_LINE } else { PIPE_AREA }))
            .collect();
        let mut lists = spanned();
        let built = lists.build(&painter, &[0; 12], &[0], 4096, 1 << 10, true, false, true);
        assert_eq!(built, Ok(()));
        let pipes = |lists: &Lists| -> Vec<u8> { lists.items.iter().map(|i| i.pipe).collect() };
        assert_eq!(pipes(&lists), [PIPE_LINE, PIPE_AREA]);
        painter[2].first = 900;
        painter[8].first = 950;
        assert_eq!(lists.patch(&painter, &[2, 8], 4096), Patch::Done);
        assert_eq!(pipes(&lists), [PIPE_LINE, PIPE_AREA]);
        check_spans(&lists, &painter);
        let lines: Vec<u32> = (0..6).map(|i| painter[i].first).collect();
        let areas: Vec<u32> = (6..12).map(|i| painter[i].first).collect();
        assert_eq!(
            by_pipe(&lists),
            [
                (SERIES, true, PIPE_LINE, lines),
                (SERIES, true, PIPE_AREA, areas),
            ]
        );
    }

    #[test]
    fn a_class_flip_turns_its_draw_full_or_slim_in_place() {
        // Records back to back, each entry its own segment's.
        let painter: Vec<PRun> = (0..20).map(|i| quad_run(i, i, 1, true)).collect();
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 20], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        assert!(!classes(&lists)[0].1, "slim");
        let (order, before) = (lists.order.clone(), drawn(&lists));
        // Its class alone changes: the draw turns full, and no slot is
        // rewritten.
        let mut full = painter.clone();
        full[4].class = PRun::FULL;
        assert_eq!(lists.patch(&full, &[4], 4096), Patch::Done);
        assert_eq!(classes(&lists), [(true, true, 25)]);
        assert!(lists.dirty.is_empty(), "nothing to upload");
        assert_eq!((&lists.order, drawn(&lists)), (&order, before));
        // Turned full and moved: the slots are rewritten as well.
        full[7] = quad_run(7, 900, 2, false);
        assert_eq!(lists.patch(&full, &[7], 4096), Patch::Done);
        assert!(classes(&lists)[0].1, "full");
        assert!(!lists.dirty.is_empty());
        check_spans(&lists, &full);
        check_classes(&lists, &full);
        // One of its two full entries turns slim: the full pipeline draws
        // it, and the other keeps the draw full.
        full[4].class = PRun::SLIM;
        assert_eq!(lists.patch(&full, &[4], 4096), Patch::Done);
        assert_eq!(classes(&lists), [(true, true, 25)]);
        assert!(lists.dirty.is_empty(), "nothing to upload");
        check_classes(&lists, &full);
        // The other turns slim and moves back: the draw turns slim again,
        // the slots rewritten.
        assert_eq!(lists.patch(&painter, &[7], 4096), Patch::Done);
        assert_eq!(classes(&lists), [(true, false, 25)]);
        assert!(!lists.dirty.is_empty());
        check_spans(&lists, &painter);
        check_classes(&lists, &painter);
        // Full and slim again, its records kept: in place both ways, no
        // slot rewritten.
        let order = lists.order.clone();
        for (slim, wanted) in [(false, true), (true, false)] {
            full = painter.clone();
            full[4].class = if slim { PRun::SLIM } else { PRun::FULL };
            assert_eq!(lists.patch(&full, &[4], 4096), Patch::Done);
            assert_eq!(classes(&lists), [(true, wanted, 25)]);
            assert!(lists.dirty.is_empty(), "nothing to upload");
            assert_eq!(lists.order, order);
            check_classes(&lists, &full);
        }
        // Run by run, only runs of one class merge.
        let mut full = painter.clone();
        full[4].class = PRun::FULL;
        lists.per_run(&full, true);
        assert_eq!(
            classes(&lists),
            [(false, false, 4), (false, true, 1), (false, false, 15)]
        );
    }

    #[test]
    fn patched_lists_with_markers_draw_slim_only_slim_records() {
        // At a threshold of four: a full entry, eight slim ones, a full
        // one, eight slim ones, a full one, each its own segment's with
        // room between their records: the slim blocks are cut out by
        // markers.
        let mut painter = vec![quad_run(0, 0, 1, false)];
        painter.extend((1..9).map(|i| quad_run(i, 10 * i, 1, true)));
        painter.push(quad_run(9, 200, 1, false));
        painter.extend((10..18).map(|i| quad_run(i, 300 + 10 * (i - 10), 1, true)));
        painter.push(quad_run(18, 500, 1, false));
        let split = Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        };
        let mut lists = spanned();
        lists.set_split(split);
        assert_eq!(
            lists.build_any(&painter, &[0; 19], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let held = |lists: &Lists| -> Vec<bool> {
            classes(lists)
                .into_iter()
                .map(|(_, full, _)| full)
                .collect()
        };
        assert_eq!(held(&lists), [true, false, true, false, true]);
        assert_eq!(lists.units.len(), 4, "four markers");
        let check = |lists: &Lists, painter: &[PRun]| {
            check_classes(lists, painter);
            let mut exact = Lists::default();
            exact.set_split(split);
            assert_eq!(
                exact.build_any(painter, &[0; 19], &[0], 4096, 1 << 10, false),
                Ok(())
            );
            assert_eq!(drawn(lists), drawn(&exact), "painter's order");
            check_spans(lists, painter);
            let slim_of: std::collections::HashMap<u32, bool> = painter
                .iter()
                .flat_map(|entry| {
                    (entry.first..entry.first + entry.count).map(|r| (r, entry.is_slim()))
                })
                .collect();
            for item in &lists.items {
                let records = &lists.order[item.first as usize..(item.first + item.count) as usize];
                assert!(
                    item.is_full() || records.iter().all(|r| *r == SKIP || slim_of[r]),
                    "a slim draw of a full record: {item:?}"
                );
            }
        };
        // A slim piece a patch makes holds five slots at a threshold of
        // four: four records' with a build's slack of a quarter more. Each
        // cut block holds nine slots, its fifth entry's two. Entry 3 grows
        // into the spare slot of entry 5, moving entry 4, which the same
        // frame turns full before its own patch: four slots before it and
        // four after, each under five, stay in its piece, so the first cut
        // block draws full; the second stays slim.
        painter[3] = quad_run(3, 600, 2, true);
        painter[4].class = PRun::FULL;
        assert_eq!(lists.patch(&painter, &[3, 4], 4096), Patch::Done);
        assert_eq!(held(&lists), [true, true, true, false, true]);
        check(&lists, &painter);
        // The full entry alone in its sub-list turns slim: that draw turns
        // slim again.
        painter[0].class = PRun::SLIM;
        assert_eq!(lists.patch(&painter, &[0], 4096), Patch::Done);
        assert_eq!(held(&lists), [false, true, true, false, true]);
        check(&lists, &painter);
        // An entry of the second block turns full, its records kept: the
        // two slots before it join its full piece, the six after it draw
        // slim, and no slot is rewritten.
        painter[12].class = PRun::FULL;
        assert_eq!(lists.patch(&painter, &[12], 4096), Patch::Done);
        assert!(lists.dirty.is_empty(), "nothing to upload");
        let cut = [false, true, true, true, false, true];
        assert_eq!(held(&lists), cut);
        check(&lists, &painter);
        // A second full entry there, three slots past the first and two
        // from the end: the block draws full. Then the first turns slim
        // (the six slots up to the second draw slim), then the second (the
        // block draws slim again).
        let whole = [false, true, true, true, true];
        let second = [false, true, true, false, true, true];
        let joined = [false, true, true, false, true];
        for (at, slim, wanted) in [
            (15, false, &whole[..]),
            (12, true, &second[..]),
            (15, true, &joined[..]),
        ] {
            painter[at].class = if slim { PRun::SLIM } else { PRun::FULL };
            assert_eq!(lists.patch(&painter, &[at as u32], 4096), Patch::Done);
            assert!(lists.dirty.is_empty(), "nothing to upload");
            assert_eq!(held(&lists), wanted, "entry {at} slim {slim}");
            check(&lists, &painter);
        }
        // The next build splits again: entries 0-3 (five records) before
        // the full 4, 5-8 (four) before the full 9, and 10-17 (eight)
        // before the full 18 draw slim.
        assert_eq!(
            lists.build_any(&painter, &[0; 19], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        assert_eq!(held(&lists), [false, true, false, true, false, true]);
        check(&lists, &painter);
    }

    #[test]
    fn a_roaming_full_entry_leaves_no_draw_full_behind() {
        // 240 one-record entries at a threshold of four, built with full
        // pairs (entries 24k and 24k + 3): the build cuts out the slim
        // blocks between pairs, so the list draws in 20 sub-lists, each
        // pair's holding two full entries. Half the pairs then turn wholly
        // slim and the others keep one; for 300 steps a full entry roams
        // (the one before turns slim, another full), now and then with a
        // kept entry flipping too. Every step patches with nothing to
        // upload, and each sub-list's draw is full exactly while it holds a
        // full entry.
        const N: u32 = 240;
        let mut painter: Vec<PRun> = (0..N).map(|i| quad_run(i, 2 * i, 1, true)).collect();
        for k in 0..N / 24 {
            painter[24 * k as usize].class = PRun::FULL;
            painter[24 * k as usize + 3].class = PRun::FULL;
        }
        let mut lists = spanned();
        lists.set_split(Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        });
        let layer = vec![0; N as usize];
        assert_eq!(
            lists.build_any(&painter, &layer, &[0], 4096, 1 << 12, true),
            Ok(())
        );
        let full_draws = |lists: &Lists| lists.items.iter().filter(|item| item.is_full()).count();
        assert_eq!((lists.items.len(), full_draws(&lists)), (20, 10));
        check_classes(&lists, &painter);
        let order = lists.order.clone();
        let mut changed: Vec<u32> = Vec::new();
        for k in 0..N / 24 {
            painter[24 * k as usize].class = PRun::SLIM;
            changed.push(24 * k);
            if k % 2 == 0 {
                painter[24 * k as usize + 3].class = PRun::SLIM;
                changed.push(24 * k + 3);
            }
        }
        assert_eq!(lists.patch(&painter, &changed, 4096), Patch::Done);
        assert_eq!(full_draws(&lists), 5, "the pairs left with one");
        check_classes(&lists, &painter);
        let mut state = 9u32;
        let mut step = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            state >> 8
        };
        let mut roaming = None;
        for round in 0..300 {
            changed.clear();
            if let Some(at) = roaming.take() {
                painter[at as usize].class = PRun::SLIM;
                changed.push(at);
            }
            let at = loop {
                let at = step() % N;
                if painter[at as usize].is_slim() && !changed.contains(&at) {
                    break at;
                }
            };
            painter[at as usize].class = PRun::FULL;
            changed.push(at);
            roaming = Some(at);
            if round % 7 == 0 {
                let kept = 24 * (step() % (N / 24)) + 3;
                if !changed.contains(&kept) {
                    painter[kept as usize].class ^= PRun::FULL;
                    changed.push(kept);
                }
            }
            changed.sort_unstable();
            assert_eq!(
                lists.patch(&painter, &changed, 4096),
                Patch::Done,
                "{round}"
            );
            assert!(lists.dirty.is_empty(), "round {round}: nothing to upload");
            check_classes(&lists, &painter);
            let full_entries = painter.iter().filter(|entry| entry.is_full()).count();
            assert!(full_draws(&lists) <= full_entries, "round {round}");
        }
        assert_eq!(lists.order, order, "no slot written");
    }

    #[test]
    fn a_grow_carries_the_counts_of_the_entries_it_moves() {
        // Six one-record entries in one list, the fourth full, with one
        // spare slot (the last entry's): one draw, full.
        let mut painter: Vec<PRun> = (0..6).map(|i| quad_run(i, 10 * i, 1, i != 3)).collect();
        let mut lists = spanned();
        lists.set_split(Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        });
        assert_eq!(
            lists.build_any(&painter, &[0; 6], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        assert_eq!(lists.order, [0, 10, 20, 30, 40, 50, SKIP]);
        let fulls = |lists: &Lists| -> Vec<bool> {
            lists.items.iter().map(|item| item.is_full()).collect()
        };
        assert_eq!(fulls(&lists), [true]);
        check_classes(&lists, &painter);
        // The first grows to two: the others, the full one among them, move
        // right, each with its count.
        painter[0].count = 2;
        assert_eq!(lists.patch(&painter, &[0], 4096), Patch::Done);
        assert_eq!(lists.order, [0, 1, 10, 20, 30, 40, 50]);
        check_classes(&lists, &painter);
        // Back to one, its span keeping the spare slot; then, in one frame,
        // the fifth turns full and the last grows: the entries before it,
        // the fifth counted already, move left into the spare slot.
        painter[0].count = 1;
        assert_eq!(lists.patch(&painter, &[0], 4096), Patch::Done);
        painter[4].class = PRun::FULL;
        painter[5].count = 2;
        assert_eq!(lists.patch(&painter, &[4, 5], 4096), Patch::Done);
        assert_eq!(lists.order, [0, 10, 20, 30, 40, 50, 51]);
        assert_eq!(fulls(&lists), [true]);
        check_classes(&lists, &painter);
        check_spans(&lists, &painter);
        // Both moved full entries turn slim: the draw turns slim again, and
        // no slot is rewritten.
        painter[3].class = PRun::SLIM;
        painter[4].class = PRun::SLIM;
        assert_eq!(lists.patch(&painter, &[3, 4], 4096), Patch::Done);
        assert!(lists.dirty.is_empty(), "nothing to upload");
        assert_eq!(fulls(&lists), [false]);
        check_classes(&lists, &painter);
    }

    #[test]
    fn a_hover_on_a_plain_page_draws_only_its_own_quads_full() {
        // 2,000 one-record entries, none full, built with spans: one
        // sub-list, one slim draw. At thresholds of 0, 1, 16, the default
        // and none (no split), an entry turns full (a hover) and back at the
        // page's ends and middle; then 50 turn full at once (pressed keys)
        // and slim again one by one. After each patch nothing is uploaded,
        // the pieces are those the threshold gives the spans as they
        // count, every record more than a slim piece's slots from each full
        // entry draws slim, and the draws are at most two more than the
        // full pieces. Then the keys are pressed again and entries grow
        // across the pieces' bounds.
        const N: u32 = 2000;
        let painter: Vec<PRun> = (0..N).map(|i| quad_run(i, 3 * i, 1, true)).collect();
        for slim_min in [0, 1, 16, SLIM_MIN, u32::MAX] {
            let mut lists = spanned();
            lists.set_split(Split {
                slim_min,
                slim: true,
                hollow: true,
            });
            // A slim piece holds this many slots: `slim_min` records' with a
            // build's slack, one at least (0 cuts as 1 does).
            let least = lists.least();
            let layer = vec![0; N as usize];
            assert_eq!(
                lists.build_any(&painter, &layer, &[0], 4096, 1 << 13, true),
                Ok(())
            );
            assert_eq!(classes(&lists), [(true, false, lists.ordered_instances())]);
            let order = lists.order.clone();
            let check = |lists: &Lists, painter: &[PRun], what: &str| {
                assert!(lists.dirty.is_empty(), "{what}: nothing to upload");
                assert_eq!(lists.order, order, "{what}: no slot written");
                check_classes(lists, painter);
                assert_eq!(pieces_of(lists, 0), canonical(lists, 0), "{what}");
                let full: Vec<u32> = (0..N).filter(|&i| !painter[i as usize].is_slim()).collect();
                for item in lists.items.iter().filter(|item| item.is_full()) {
                    for at in item.first..item.first + item.count {
                        let index = lists.owner[at as usize];
                        assert!(
                            full.iter().any(|&f| index.abs_diff(f) <= least),
                            "{what}: entry {index}, past {least} of every full one, draws full"
                        );
                    }
                }
                let full_pieces = lists.items.iter().filter(|item| item.is_full()).count();
                assert!(lists.items.len() <= 2 * full_pieces + 1, "{what}");
            };
            let mut hovered = painter.clone();
            for at in [0, 1, 7, N / 2, N - 2, N - 1] {
                for slim in [false, true] {
                    hovered[at as usize].class = if slim { PRun::SLIM } else { PRun::FULL };
                    assert_eq!(lists.patch(&hovered, &[at], 4096), Patch::Done);
                    check(
                        &lists,
                        &hovered,
                        &format!("{slim_min}: entry {at} slim {slim}"),
                    );
                }
                assert_eq!(lists.items.len(), 1, "{slim_min}: one slim draw again");
            }
            // Fifty pressed keys, some within the threshold of others.
            let mut keys: Vec<u32> = (0..50u32).map(|k| (k * k * 7 + k * 31) % N).collect();
            keys.sort_unstable();
            keys.dedup();
            for &key in &keys {
                hovered[key as usize].class = PRun::FULL;
            }
            assert_eq!(lists.patch(&hovered, &keys, 4096), Patch::Done);
            check(
                &lists,
                &hovered,
                &format!("{slim_min}: {} keys", keys.len()),
            );
            let most = lists.items.len();
            for (released, &key) in keys.iter().rev().step_by(3).chain(keys.iter()).enumerate() {
                if hovered[key as usize].is_slim() {
                    continue;
                }
                hovered[key as usize].class = PRun::SLIM;
                assert_eq!(lists.patch(&hovered, &[key], 4096), Patch::Done);
                check(&lists, &hovered, &format!("{slim_min}: release {released}"));
            }
            assert_eq!(lists.items.len(), 1, "{slim_min}: one slim draw again");
            eprintln!(
                "threshold {slim_min}: {} keys drew in {most} draws",
                keys.len()
            );
            // The keys pressed again; then, twice, every fifth key and every
            // 37th entry take a record more, their records moved: the grows
            // move entries across the pieces' bounds, which follow them.
            for &key in &keys {
                hovered[key as usize].class = PRun::FULL;
            }
            assert_eq!(lists.patch(&hovered, &keys, 4096), Patch::Done);
            check(&lists, &hovered, &format!("{slim_min}: keys again"));
            let mut grown: Vec<u32> = keys.iter().step_by(5).copied().collect();
            grown.extend((5..N).step_by(37));
            grown.sort_unstable();
            grown.dedup();
            for count in [2, 3] {
                for &at in &grown {
                    let entry = &mut hovered[at as usize];
                    (entry.first, entry.count) = (10_000 + 3 * at, count);
                }
                assert_eq!(lists.patch(&hovered, &grown, 4096), Patch::Done);
                check_classes(&lists, &hovered);
                check_spans(&lists, &hovered);
                let mut exact = Lists::default();
                exact.set_split(lists.split);
                assert_eq!(
                    exact.build_any(&hovered, &layer, &[0], 4096, 1 << 13, false),
                    Ok(())
                );
                assert_eq!(drawn(&lists), drawn(&exact), "{slim_min}: painter's order");
            }
        }
    }

    #[test]
    fn a_piece_keeps_its_bound_when_its_first_entry_empties() {
        // Twenty one-record entries in one slim draw at a threshold of four,
        // every fourth with a spare slot. The ninth turns full: the draw is
        // cut around it, the slim piece after it starting at the tenth. The
        // tenth's records go; then the ninth grows, twice, into the slots
        // after it. The tenth keeps a slot (an entry of no records gives up
        // all but one), so the piece it starts keeps its bound as it moves.
        let mut painter: Vec<PRun> = (0..20).map(|i| quad_run(i, i, 1, true)).collect();
        let mut lists = spanned();
        lists.set_split(Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        });
        assert_eq!(
            lists.build_any(&painter, &[0; 20], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let fulls = |lists: &Lists| -> Vec<bool> {
            lists.items.iter().map(|item| item.is_full()).collect()
        };
        painter[8].class = PRun::FULL;
        assert_eq!(lists.patch(&painter, &[8], 4096), Patch::Done);
        assert_eq!(fulls(&lists), [false, true, false]);
        painter[9].count = 0;
        assert_eq!(lists.patch(&painter, &[9], 4096), Patch::Done);
        check_classes(&lists, &painter);
        for count in [2, 3] {
            painter[8] = quad_run(8, 100, count, false);
            assert_eq!(lists.patch(&painter, &[8], 4096), Patch::Done);
            check_classes(&lists, &painter);
            check_spans(&lists, &painter);
        }
        assert_eq!(fulls(&lists), [false, true, false]);
    }

    #[test]
    fn pieces_beside_a_direct_unit_and_a_barrier_keep_painter_order() {
        // Two epochs at a threshold of four, all slim, built with spans. In
        // the first, layer 0's quads (one record each) are split by a direct
        // unit (entry 15, eight records) into two sub-lists, with lines
        // among them (one entry in five), and layer 1's quads (entries
        // 30-39) are the last draw before the barrier; in the second, quads
        // and lines again. Entries turn full one at a time, each beside
        // another draw: mid-list, at the end of the sub-list before the
        // unit (13) and the start of the one after it (16), in layer 1,
        // just before the barrier (39) and just after it (41); then slim
        // again in another order. After each patch nothing is uploaded, the
        // classes and pieces hold, no slim draw holds a full record, the
        // unit and the barrier keep their draws, and the lists draw what an
        // exact build draws.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        for i in 0..61u32 {
            painter.push(match i {
                15 => quad_run(i, 1000, 8, true),
                40 => PRun {
                    slot: BARRIER,
                    seg: i,
                    ..PRun::default()
                },
                _ if i % 5 == 4 && !(30..40).contains(&i) => run(i, 1, 10 * i, 1),
                _ => quad_run(i, 10 * i, 1, true),
            });
            layer.push(u32::from((30..40).contains(&i)));
        }
        let split = Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        };
        let mut lists = spanned();
        lists.set_split(split);
        assert_eq!(
            lists.build_any(&painter, &layer, &[1, 0], 8, 1 << 12, true),
            Ok(())
        );
        let others = |lists: &Lists| -> Vec<Item> {
            lists
                .items
                .iter()
                .filter(|item| !item.is_ordered())
                .copied()
                .collect()
        };
        let (order, kept) = (lists.order.clone(), others(&lists));
        assert_eq!(kept.len(), 2, "the unit and the barrier: {kept:?}");
        let mut exact = Lists::default();
        exact.set_split(split);
        let steps = [7, 13, 16, 35, 39, 41]
            .map(|at| (at, false))
            .into_iter()
            .chain([16, 41, 7, 39, 13, 35].map(|at| (at, true)));
        for (at, slim) in steps {
            painter[at as usize].class = if slim { PRun::SLIM } else { PRun::FULL };
            assert_eq!(lists.patch(&painter, &[at], 8), Patch::Done, "entry {at}");
            assert!(lists.dirty.is_empty(), "entry {at}: nothing to upload");
            assert_eq!(lists.order, order, "entry {at}: no slot written");
            check_classes(&lists, &painter);
            check_slim_draws(&lists, &painter);
            assert_eq!(others(&lists), kept, "entry {at}: the unit and the barrier");
            assert_eq!(
                exact.build_any(&painter, &layer, &[1, 0], 8, 1 << 12, false),
                Ok(())
            );
            assert_eq!(drawn(&lists), drawn(&exact), "entry {at}: painter's order");
        }
        assert!(
            lists.items.iter().all(|item| !item.is_full()),
            "all slim again"
        );
    }

    #[test]
    fn a_cut_without_room_for_its_draws_builds_again() {
        // Twenty one-record entries in one slim draw at a threshold of
        // four, the draws' room taken away. An entry that turns full
        // mid-list needs two draws more: the patch finds no room, makes none
        // (the frame path never allocates) and asks for a build with spans,
        // which draws what an exact build draws. Built with room again, the
        // next flip patches.
        let mut painter: Vec<PRun> = (0..20).map(|i| quad_run(i, i, 1, true)).collect();
        let mut lists = spanned();
        lists.set_split(Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        });
        assert_eq!(
            lists.build_any(&painter, &[0; 20], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        lists.items.shrink_to_fit();
        lists.starts.shrink_to_fit();
        let room = (lists.items.capacity(), lists.starts.capacity());
        painter[10].class = PRun::FULL;
        assert_eq!(lists.patch(&painter, &[10], 4096), Patch::Spans);
        assert_eq!(
            (lists.items.capacity(), lists.starts.capacity()),
            room,
            "no room made"
        );
        assert_eq!(lists.no_room, 1, "counted");
        assert_eq!(
            lists.build_any(&painter, &[0; 20], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        check_classes(&lists, &painter);
        check_spans(&lists, &painter);
        let mut exact = Lists::default();
        exact.set_split(lists.split);
        assert_eq!(
            exact.build_any(&painter, &[0; 20], &[0], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(drawn(&lists), drawn(&exact), "painter's order");
        painter[5].class = PRun::FULL;
        assert_eq!(lists.patch(&painter, &[5], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert_eq!(lists.no_room, 1);
    }

    #[test]
    fn a_full_run_cut_out_alone_grows_in_place() {
        // Forty one-record quads at a threshold of four, the twentieth full:
        // a build with spans cuts it out, a sub-list of one record, too few
        // for a slot of its share of the slack. Its floor slot lets it grow
        // to two records in place (a hover held while its control grows),
        // painter's order kept; with no room past the slack it has none,
        // and the grow builds again.
        let mut painter: Vec<PRun> = (0..40).map(|i| quad_run(i, i, 1, i != 20)).collect();
        for (capacity, cap, patch) in [(1 << 10, 2, Patch::Done), (50, 1, Patch::Spans)] {
            painter[20] = quad_run(20, 20, 1, false);
            let mut lists = spanned();
            lists.set_split(Split {
                slim_min: 4,
                slim: true,
                hollow: true,
            });
            let built = lists.build_any(&painter, &[0; 40], &[0], 4096, capacity, true);
            assert_eq!(built, Ok(()));
            assert!(lists.ordered_instances() <= capacity, "within {capacity}");
            let span = lists.span_of(20).expect("its span");
            assert_eq!((span.held, span.cap), (1, cap), "at {capacity}");
            painter[20] = quad_run(20, 1000, 2, false);
            assert_eq!(lists.patch(&painter, &[20], 4096), patch, "at {capacity}");
            if patch == Patch::Done {
                check_spans(&lists, &painter);
                check_classes(&lists, &painter);
                let mut exact = Lists::default();
                exact.set_split(lists.split);
                let built = exact.build_any(&painter, &[0; 40], &[0], 4096, capacity, false);
                assert_eq!(built, Ok(()));
                assert_eq!(drawn(&lists), drawn(&exact), "painter's order");
            }
        }
    }

    /// The draws' inset flags, quads' and lines' alike.
    fn insets(lists: &Lists) -> Vec<bool> {
        lists.items.iter().map(|item| item.is_inset()).collect()
    }

    /// A quad run that holds an inset shadow (so it is full).
    fn inset_run(seg: u32, first: u32, count: u32) -> PRun {
        PRun {
            class: PRun::FULL | PRun::INSET,
            ..run(seg, 0, first, count)
        }
    }

    /// A full quad draw takes the inset strip exactly when the build
    /// counted an inset entry in it: an ordered piece by its sub-list's
    /// count, a direct unit by its own runs, a run by run draw by its
    /// runs (merged ones joined). With the slim split off every full quad
    /// draw takes it, with the strip off none does, and lines never do.
    /// A patch counts no inset again: a piece a cut makes takes its
    /// sub-list's count as the build left it, an entry that gains or loses
    /// its inset in place leaves its draw's flag as it was (stale, which
    /// costs time and no pixel), and the next build counts it again.
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one walk over every draw shape the strip flag reaches"
    )]
    fn full_quad_draws_holding_an_inset_take_the_inset_strip() {
        let painter = [
            quad_run(0, 0, 1, false),
            quad_run(1, 10, 300, true),
            inset_run(2, 400, 1),
            // 10 slim records: they join the inset's draw.
            quad_run(3, 500, 10, true),
            quad_run(4, 600, 300, true),
            quad_run(5, 1000, 1, false),
            run(6, 1, 2000, 4),
        ];
        let mut lists = spanned();
        for spans in [false, true] {
            lists.set_split(AT_256);
            assert_eq!(
                lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, spans),
                Ok(())
            );
            let held: Vec<_> = classes(&lists)
                .into_iter()
                .map(|(ordered, full, _)| (ordered, full))
                .collect();
            assert_eq!(
                held,
                [
                    (true, true),
                    (true, false),
                    (true, true),
                    (true, false),
                    (true, true),
                    (true, false),
                ],
                "with spans {spans}"
            );
            assert_eq!(
                insets(&lists),
                [false, false, true, false, false, false],
                "with spans {spans}"
            );
            for (split, wanted) in [
                (
                    Split {
                        slim_min: 0,
                        slim: false,
                        hollow: true,
                    },
                    [true, false],
                ),
                (
                    Split {
                        slim_min: 0,
                        slim: false,
                        hollow: false,
                    },
                    [false, false],
                ),
            ] {
                lists.set_split(split);
                assert_eq!(
                    lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, spans),
                    Ok(())
                );
                assert_eq!(insets(&lists), wanted, "{split:?}, with spans {spans}");
            }
            lists.set_split(Split {
                hollow: false,
                ..AT_256
            });
            assert_eq!(
                lists.build_any(&painter, &[0; 7], &[0], 4096, 1 << 12, spans),
                Ok(())
            );
            assert!(insets(&lists).iter().all(|&inset| !inset), "strip off");
        }

        // Direct units (4 records or more): one with an inset run takes the
        // strip, a full one without and a slim one do not.
        let units = [
            quad_run(0, 0, 3, true),
            inset_run(0, 3, 2),
            quad_run(1, 10, 6, false),
            quad_run(2, 20, 6, true),
        ];
        let mut lists = Lists::default();
        lists.set_split(AT_256);
        assert_eq!(
            lists.build_any(&units, &[0; 4], &[0], 4, 1 << 12, false),
            Ok(())
        );
        let held: Vec<_> = lists
            .items
            .iter()
            .filter(|item| !item.is_ordered())
            .map(|item| (item.is_full(), item.is_inset(), item.count))
            .collect();
        assert_eq!(held, [(true, true, 5), (true, false, 6), (false, false, 6)]);

        // Run by run: merged runs join their flags.
        let runs = [
            quad_run(0, 0, 1, false),
            inset_run(1, 1, 1),
            quad_run(2, 2, 1, true),
            quad_run(3, 3, 1, false),
        ];
        lists.per_run(&runs, true);
        assert_eq!(
            classes(&lists),
            [(false, true, 2), (false, false, 1), (false, true, 1)]
        );
        assert_eq!(insets(&lists), [true, false, false]);
        lists.set_split(Split {
            slim_min: 0,
            slim: false,
            hollow: true,
        });
        lists.per_run(&runs, true);
        assert_eq!(insets(&lists), [true], "slim off: one full draw");

        // Patches. Forty one-record quads at a threshold of four, the
        // tenth an inset: built with spans, it is a sub-list of its own.
        let split = Split {
            slim_min: 4,
            slim: true,
            hollow: true,
        };
        let mut painter: Vec<PRun> = (0..40).map(|i| quad_run(i, i, 1, true)).collect();
        painter[10] = inset_run(10, 10, 1);
        let mut lists = spanned();
        lists.set_split(split);
        assert_eq!(
            lists.build_any(&painter, &[0; 40], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let piece_of = |lists: &Lists, index: u32| {
            let span = lists.span_of(index).expect("a span");
            lists.items[lists.piece_at(lists.pieces(span.sub()), span.pos)]
        };
        assert!(piece_of(&lists, 10).is_inset(), "the inset's piece");
        assert_eq!(insets(&lists).iter().filter(|&&inset| inset).count(), 1);
        // Entry 30 turns full, no inset: the cut's full piece takes its
        // sub-list's count, none.
        painter[30] = quad_run(30, 30, 1, false);
        assert_eq!(lists.patch(&painter, &[30], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert!(piece_of(&lists, 30).is_full() && !piece_of(&lists, 30).is_inset());
        // Entry 31 turns full with an inset: its piece is not counted again
        // (a stale clear: drawn with the 4-vertex strip).
        painter[31] = inset_run(31, 31, 1);
        assert_eq!(lists.patch(&painter, &[31], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert!(
            piece_of(&lists, 31).is_full() && !piece_of(&lists, 31).is_inset(),
            "stale clear"
        );
        // Entry 10 loses its inset in place, its class kept: its piece keeps
        // the strip (a stale set).
        painter[10] = quad_run(10, 10, 1, false);
        assert_eq!(lists.patch(&painter, &[10], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert!(piece_of(&lists, 10).is_inset(), "stale set");
        // A build counts both again.
        assert_eq!(
            lists.build_any(&painter, &[0; 40], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        assert!(
            piece_of(&lists, 31).is_inset() && !piece_of(&lists, 10).is_inset(),
            "built again"
        );
        // Entry 31 turns slim, its sub-list left with no full entry: the
        // join's one slim draw takes no strip.
        painter[30] = quad_run(30, 30, 1, true);
        painter[31] = quad_run(31, 31, 1, true);
        assert_eq!(lists.patch(&painter, &[30, 31], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert!(
            !piece_of(&lists, 31).is_full() && !piece_of(&lists, 31).is_inset(),
            "joined"
        );
        // Turning entry 31 full again cuts a full piece whose sub-list kept
        // its packed `SUB_INSET` bit across the count dropping to zero.
        painter[31] = quad_run(31, 31, 1, false);
        assert_eq!(lists.patch(&painter, &[31], 4096), Patch::Done);
        check_classes(&lists, &painter);
        assert!(
            piece_of(&lists, 31).is_full() && piece_of(&lists, 31).is_inset(),
            "SUB_INSET preserved across count reaching zero"
        );
    }

    #[test]
    fn a_build_with_no_full_entry_matches_one_that_looks() {
        // An all-slim painter list built without class work draws what a
        // build that reads each entry's class draws: the same draws, the
        // same slots.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        let mut state = 5u32;
        let mut step = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            state >> 8
        };
        let mut next = 0u32;
        for seg in 0..400u32 {
            let count = if step() % 60 == 0 { 70 } else { step() % 9 };
            painter.push(run(seg, (step() % 2) as u8, next, count));
            layer.push(step() % 3);
            next += count + 1;
        }
        for slim_min in [0, 4, 300] {
            for spans in [false, true] {
                let (mut quick, mut looked) = (spanned(), spanned());
                for lists in [&mut quick, &mut looked] {
                    lists.set_split(Split {
                        slim_min,
                        slim: true,
                        hollow: true,
                    });
                }
                assert_eq!(
                    quick.build(&painter, &layer, &[2], 64, 1 << 14, spans, false, false),
                    Ok(())
                );
                assert_eq!(
                    looked.build(&painter, &layer, &[2], 64, 1 << 14, spans, true, false),
                    Ok(())
                );
                assert_eq!(quick.items, looked.items, "{slim_min} {spans}");
                assert_eq!(quick.order, looked.order, "{slim_min} {spans}");
                assert!(quick.items.iter().all(|item| !item.is_full()));
            }
        }
    }

    #[test]
    fn a_build_that_cuts_new_blocks_grows_no_scratch() {
        // Built once with no block long enough to cut, then (as an
        // address-only frame builds: the same entries, new counts and
        // classes) with blocks cut out between full entries: the room
        // made on the first build holds the second's markers and draws.
        let base: Vec<PRun> = (0..64).map(|i| quad_run(i, 100 * i, 1, true)).collect();
        let mut lists = spanned();
        lists.set_split(Split {
            slim_min: 8,
            slim: true,
            hollow: true,
        });
        lists.reserve(1 << 12);
        assert_eq!(
            lists.build_any(&base, &[0; 64], &[0], 4096, 1 << 12, true),
            Ok(())
        );
        assert_eq!(lists.items.len(), 1, "no full entry: one draw");
        let room = lists.capacity();
        let mut painter = base.clone();
        for (i, entry) in painter.iter_mut().enumerate() {
            // Every fourth entry full, the others eight records each.
            if i % 4 == 0 {
                entry.class = PRun::FULL;
            } else {
                entry.count = 8;
            }
        }
        for spans in [true, false] {
            assert_eq!(
                lists.build_any(&painter, &[0; 64], &[0], 4096, 1 << 12, spans),
                Ok(())
            );
            assert!(lists.units.len() > 16, "markers: {}", lists.units.len());
            assert_eq!(lists.capacity(), room, "with spans {spans}");
        }
    }

    #[test]
    fn a_grow_takes_the_nearest_spare_slots() {
        // Six one-record entries in one list with a quarter's slack: one
        // spare slot, the last entry's.
        let mut painter: Vec<PRun> = (0..6).map(|i| run(i, 0, 10 * i, 1)).collect();
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 6], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        assert_eq!(lists.order, [0, 10, 20, 30, 40, 50, SKIP]);
        assert_eq!(lists.items[0].count, 7, "the draw reads the spare slot");
        assert_eq!(lists.spare_slots(), 1);
        // The first grows to two: the others move right into it.
        painter[0].count = 2;
        assert_eq!(lists.patch(&painter, &[0], 4096), Patch::Done);
        assert_eq!(lists.order, [0, 1, 10, 20, 30, 40, 50]);
        assert_eq!(lists.dirty, [(0, 7)]);
        check_spans(&lists, &painter);
        // Back to one: rewritten in its span, which keeps the spare slot.
        painter[0].count = 1;
        assert_eq!(lists.patch(&painter, &[0], 4096), Patch::Done);
        assert_eq!(lists.order, [0, SKIP, 10, 20, 30, 40, 50]);
        assert_eq!(lists.dirty, [(0, 2)]);
        // A new first record moves no other entry.
        painter[3].first = 99;
        assert_eq!(lists.patch(&painter, &[3], 4096), Patch::Done);
        assert_eq!(lists.order, [0, SKIP, 10, 20, 99, 40, 50]);
        assert_eq!(lists.dirty, [(4, 5)]);
        // The third grows by one: no spare slot on its right, so the
        // entries before it move left into the first's.
        painter[2].count = 2;
        assert_eq!(lists.patch(&painter, &[2], 4096), Patch::Done);
        assert_eq!(lists.order, [0, 10, 20, 21, 99, 40, 50]);
        assert_eq!(lists.dirty, [(0, 4)]);
        check_spans(&lists, &painter);
        // And by one more: no spare slot on either side.
        painter[2].count = 3;
        assert_eq!(lists.patch(&painter, &[2], 4096), Patch::Spans);
    }

    #[test]
    fn lists_without_room_build_again() {
        let painter: Vec<PRun> = (0..200).map(|i| run(i, 0, 10 * i, 1)).collect();
        // Exact lists hold no spans: built again with them.
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 200], &[0], 4096, 1 << 10, false),
            Ok(())
        );
        assert_eq!(lists.patch(&painter, &[3], 4096), Patch::Spans);
        // A list left more than half spare (and past the floor).
        assert_eq!(
            lists.build_any(&painter, &[0; 200], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let mut emptied = painter.clone();
        let changed: Vec<u32> = (0..120).collect();
        for entry in &mut emptied[..120] {
            entry.count = 0;
        }
        assert_eq!(lists.patch(&emptied, &changed, 4096), Patch::Spans);
        // An entry that held no records has no span.
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&emptied, &[0; 200], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let mut refilled = emptied.clone();
        refilled[5].count = 1;
        assert_eq!(lists.patch(&refilled, &[5], 4096), Patch::Spans);
        // Built with spans but a region with no room to spare: no slack,
        // and a grow finds no spare slot.
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 200], &[0], 4096, 200, true),
            Ok(())
        );
        assert_eq!(lists.ordered_instances(), 200);
        let mut grown = painter.clone();
        grown[7].count = 2;
        assert_eq!(lists.patch(&grown, &[7], 4096), Patch::Spans);
        // An entry whose kind changed belongs to another list.
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 200], &[0], 4096, 1 << 10, true),
            Ok(())
        );
        let mut swapped = painter.clone();
        swapped[9].slot = 1;
        assert_eq!(lists.patch(&swapped, &[9], 4096), Patch::Spans);
        assert_eq!(
            lists.patch(&painter, &[9], 4096),
            Patch::Done,
            "the same kind patches"
        );
    }

    #[test]
    fn segments_near_a_direct_unit_build_exactly() {
        // Two runs of three in one segment, one-record segments after them
        // for the room, and 8 the fewest records a unit holds: one run
        // grown to four (seven) patches; to five (eight, back to back: a
        // unit) no slack would let a patch take, so the lists build
        // exactly.
        let mut pair = vec![run(0, 0, 0, 3), run(0, 0, 3, 3)];
        pair.extend((1..40).map(|seg| run(seg, 0, 100 * seg, 1)));
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&pair, &[0; 41], &[0], 8, 1 << 10, true),
            Ok(())
        );
        let mut grown = pair.clone();
        grown[1].count = 4;
        assert_eq!(lists.patch(&grown, &[1], 8), Patch::Done, "seven records");
        grown[1].count = 5;
        assert_eq!(lists.patch(&grown, &[1], 8), Patch::Exact);
        // Built exactly: the unit's segment moving builds exactly again,
        // another segment's change with spans.
        assert_eq!(
            lists.build_any(&grown, &[0; 41], &[0], 8, 1 << 10, false),
            Ok(())
        );
        let ordered: Vec<_> = lists.items.iter().map(|item| item.is_ordered()).collect();
        assert_eq!(ordered, [false, true], "the unit, then the list");
        let mut moved = grown.clone();
        (moved[0].first, moved[1].first) = (50, 53);
        assert_eq!(lists.patch(&moved, &[0, 1], 8), Patch::Exact);
        moved[2].first = 60;
        assert_eq!(lists.patch(&moved, &[2], 8), Patch::Spans);
        assert_eq!(lists.patch(&moved, &[2, 1], 8), Patch::Exact);
        // Built with spans, the unit has no span: moved, it builds
        // exactly; cut below 8 it breaks, and builds with spans.
        assert_eq!(
            lists.build_any(&grown, &[0; 41], &[0], 8, 1 << 10, true),
            Ok(())
        );
        assert_eq!(lists.patch(&moved, &[0, 1], 8), Patch::Exact);
        let mut broken = grown.clone();
        broken[1].count = 4;
        assert_eq!(lists.patch(&broken, &[1], 8), Patch::Spans);
        // A patch that fails for want of room checks the entries after
        // the one that failed: one of them in the unit's segment, it
        // builds exactly.
        let mut lists = spanned();
        assert_eq!(lists.build_any(&pair, &[0; 41], &[0], 8, 45, true), Ok(()));
        assert_eq!(lists.spare_slots(), 0, "a region with no room to spare");
        let mut both = grown.clone();
        both[2].count = 2;
        assert_eq!(lists.patch(&both, &[2], 8), Patch::Spans);
        assert_eq!(lists.patch(&both, &[2, 1], 8), Patch::Exact);
    }

    #[test]
    fn staged_ranges_are_sorted_widened_and_merged() {
        let painter: Vec<PRun> = (0..50).map(|i| run(i, 0, i, 1)).collect();
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 50], &[0], 4096, 50, true),
            Ok(())
        );
        lists.dirty = vec![(30, 40), (12, 13), (0, 1), (10, 11), (49, 50)];
        assert!(lists.stage_ranges());
        assert_eq!(lists.dirty, [(0, 4), (10, 16), (30, 40), (46, 50)]);
        assert_eq!(lists.dirty_bytes(), 4 * (4 + 6 + 10 + 4));
        lists.dirty = (0..=STAGED_RANGES as u32)
            .map(|i| (i * 8, i * 8 + 1))
            .collect();
        lists.dirty.retain(|&(_, end)| end <= 50);
        assert!(lists.stage_ranges(), "{} ranges", lists.dirty.len());
        // Past the most a staged patch writes.
        let painter: Vec<PRun> = (0..1000).map(|i| run(i, 0, i, 1)).collect();
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter, &[0; 1000], &[0], 4096, 1000, true),
            Ok(())
        );
        lists.dirty = (0..=STAGED_RANGES as u32)
            .map(|i| (i * 8, i * 8 + 1))
            .collect();
        assert!(!lists.stage_ranges());
        // A list shorter than one staged write.
        let mut lists = spanned();
        assert_eq!(
            lists.build_any(&painter[..3], &[0; 3], &[0], 4096, 3, true),
            Ok(())
        );
        lists.dirty = vec![(0, 1)];
        assert!(!lists.stage_ranges());
    }

    #[test]
    fn skip_is_the_shaders_spare_slot() {
        let common = include_str!("../shaders/common.wgsl");
        assert!(
            common.contains(&format!("const KUI_SKIP: u32 = {SKIP:#x}u;")),
            "common.wgsl names SKIP"
        );
        let quad = include_str!("../shaders/quad.wgsl");
        for (kind, entry) in [
            (quad, "fn vs_ordered("),
            (quad, "fn vs_ordered_slim("),
            (include_str!("../shaders/line.wgsl"), "fn vs_ordered("),
        ] {
            let ordered = kind
                .split(entry)
                .nth(1)
                .and_then(|rest| rest.split("\n}\n").next())
                .expect("each kind has its ordered entry points");
            let test = ordered.find("kui_skipped(record)").expect("tests SKIP");
            let read = ordered.find("_vertex(vertex, record").expect("reads");
            assert!(test < read, "{entry} tests SKIP before it reads");
        }
        // Series draws, each pipeline's: a spare slot reads no record
        // (record 0 would draw again, a second blend over its pixels).
        for entry in [
            "fn vs_ordered(",
            "fn vs_ordered_line(",
            "fn vs_ordered_area(",
        ] {
            let series = crate::kinds::SERIES_WGSL
                .split(entry)
                .nth(1)
                .and_then(|rest| rest.split("\n}\n").next())
                .expect("each series pipeline has its ordered entry point");
            let skip = series
                .split("if kui_skipped(record) {")
                .nth(1)
                .and_then(|rest| rest.split('}').next())
                .expect("tests SKIP");
            assert!(
                !skip.contains("series_vertex(") && !skip.contains("kui_series_draws"),
                "{entry}: a spare slot reads no series record: {skip}"
            );
            assert!(
                series.contains("series_vertex(record, vi)"),
                "{entry} reads its record"
            );
        }
    }
}
