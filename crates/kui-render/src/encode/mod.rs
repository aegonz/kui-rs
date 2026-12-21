//! The encode: draw-order layers, the order lists and the passes that
//! draw them.
//!
//! A frame's encode is three steps.
//! - **Prepare** ([`Encoder::prepare`]): the store's painter list is
//!   brought up to date and the layers (`layers`) are updated for what
//!   changed. The draw lists (`lists`) wait for a build when the painter
//!   list's structure or a layer changed, and the next frame drawn whole
//!   builds them ([`Encoder::build_stale`]): a frame drawn in damaged rects
//!   never reads them (F-771). When only entries' first records or counts
//!   changed, lists that are current are patched in place where they have
//!   room (counted `order_patches`), on any frame; lists with no room wait
//!   for a build with slack, or an exact one when slack would not help
//!   (counted `order_relayouts`). Lists that wait for a build are not
//!   patched; an address change on lists that wait for an exact build asks
//!   for a build with slack instead, as its failed patch would have, unless
//!   slack would not help (F-855). Theme, scroll and tick frames build
//!   nothing.
//! - **The order ring** ([`Encoder::ring_write`]): rebuilt lists go to one
//!   of three regions of the ring slab, each tagged with the last
//!   submission that reads it. The region is one no running submission
//!   reads, written in place; when the GPU is behind on all of them, the
//!   oldest, staged. Unchanged lists keep their region. Patched lists keep
//!   theirs too ([`Encoder::patch_write`]): the rewritten slots are written
//!   in place when no running submission reads it, else staged into it;
//!   a short list, or one past [`lists::STAGED_RANGES`] ranges, goes whole
//!   to another region instead (counted `order_patch_fallbacks`).
//! - **Record** ([`Encoder::record`]): the first pass clears the retained
//!   target; each effect barrier ends the pass and starts one that loads
//!   it. Each draw is one instanced 4-vertex strip, `vs_ordered` over its
//!   span of the ring or `vs_direct` over a direct unit's records; items
//!   side by side that one pipeline draws are one draw.
//! - **Damage** (`damage`): a frame drawn with
//!   [`crate::WindowRenderer::render`] redraws only the rects its changes
//!   damaged, through lists of its own in the ring's damage areas; or
//!   nothing, when nothing changed. It reads the layering, never the full
//!   lists, so it neither builds nor records them: lists it leaves waiting
//!   are built by the next frame drawn whole.
//!
//! Lists that pass a ring region grow the ring (a transition frame,
//! counted `ring_grows`: the GPU is waited for and the slab replaced) to
//! the next power of two that holds them, or to the most the device binds
//! when that is less. Past the most the device binds,
//! they fall back to direct draws run by run (counted `order_overflows`).

mod damage;
mod layers;
mod lists;
mod timer;

pub use damage::DamageStats;
pub(crate) use damage::{DAMAGE_AREAS, DAMAGE_SLOTS, Full, Gathered};

pub(crate) use timer::GpuTimer;

use std::ops::Range;

use kui_records::KindId;
pub use layers::{CutFallback, CutFallbacks};
use layers::{LayerInput, LayerReport, Layering};
pub(crate) use lists::Item;
#[cfg(feature = "testing")]
pub(crate) use lists::Split;
use lists::{Lists, Patch, kinds_of};

use crate::gpu::Pass;
use crate::kinds::{CHART_FREE, DRAWN, Groups, Kinds, QUAD_SLOT, SLOTTED, vertices};
use crate::store::{BARRIER, EMITTER, PRun, Rows, Store, changes_capacity};
use crate::upload::{Fence, Sink};

/// The fewest records a direct unit holds by default: a segment's run of
/// one kind and layer at least this long draws with `vs_direct` at its
/// block instead of through the order list.
pub const DIRECT_MIN: u32 = 4096;

/// The fewest consecutive slim quad records drawn slim between full runs.
///
/// That is the default, for a block of slim quad runs between full runs of
/// one list. A shorter block joins the full draw, so a page that mixes the
/// two takes a bounded number of draws, never one a run: a list's stretch
/// of `n` ordered records between its direct units (or the list's ends)
/// draws at most `2n / SLIM_MIN + 1` times. A patch cuts a slim draw around
/// an entry that turns full (slim, full, slim; a slim remainder shorter
/// than `SLIM_MIN` records would be, with a build's most slack, stays full)
/// and joins the pieces again once it turns slim, with no slot written. Its
/// slim pieces hold that many slots when made, so flips keep a sub-list
/// within the same bound in its slots; a grow may shrink a slim piece
/// later, and a patch that finds no room for its draws builds again. The
/// next build cuts slim blocks out again.
/// The bench scenes `quad_mix/{small,large}/b{128,256,512,1024}` measure
/// the split against no split.
///
/// Measured on `rrect/145k` with every (B+1)-th quad a gradient (R2a-n S5
/// revision 4, not a quiet window):
/// - a slim record takes about 4.2 ns less GPU time than a full one;
/// - a block drawn on its own costs about 0.45 µs: its draw, the full draw
///   it splits, and two pipeline switches.
///
/// So the split breaks even near 110 records. At B = 128 it was within
/// noise of one full draw, and at 256 it was 24 % faster.
///
/// Revision 5 (a quiet window, GPU plus CPU encode and submit, p50): the
/// split beat no split in every round at B = 512 and 1,024 on small quads,
/// but on large quads (about 24 x 24 px) only at 1,024 (B = 512 lost a
/// round, 795 µs against 723 µs). So the default is 1,024.
///
/// Glyphs share it (1.13b B2), the plain glyph pipeline as slim and the
/// colour one as full. Plain text drawn by the colour pipeline costs more
/// GPU time: +21.6 % on the 2,000 glyph labels' normal path (about 17.6 ns
/// a glyph), +0.4 % turned and +5.7 % for the labels over quads (a quiet
/// window, 8 rounds, 2026-12-08, on wgpu 30.0.2; not read again since KUI
/// moved to wgpu 31: the merge's timing check counts instructions, and the
/// acceptance run reads the emoji row's GPU time, not the two pipelines'
/// difference).
/// That is the price plain text pays inside an emoji layer: a plain block
/// there stays in the colour draw unless it holds `SLIM_MIN` records.
///
/// Glyphs keep 1,024 (5 rounds, 2026-12-10; builds held, the machine not
/// quiet: load 3 to 25, WindowServer 41 to 51 %). 2,000 labels, an emoji
/// label every 2nd to 256th (plain blocks of 8 to 2,040 records), on the
/// snapped root row and turned, offscreen at 120 Hz, every block cut
/// against none cut, GPU p50. The rule set beforehand asked for a win in
/// unchanged and in changing frames and found none, but its control failed:
/// a run reads the scene's own time, repeating to 0.01 ms, or that plus up
/// to 1.31 ms (the same on every scene and arm; cause not found), and the
/// changing root-row frames were mostly the second kind. Unchanged frames,
/// on the repeating time: on the root row a cut costs 14 %, 9 %, 4 % and
/// 2 % at 8, 24, 72 and 248 records and saves 13 % and 15 % at 1,016 and
/// 2,040 (1.58 ms kept, 1.30 ms for plain text alone); turned it never
/// pays (+14 % to +16 % up to 248, +3 % at 1,016, +1 % at 2,040). So the
/// 26 records the 0.45 µs cut predicts do not hold for glyphs: the root
/// row breaks even between 248 and 1,016 records, a turned row past 2,040,
/// and 1,024 sits between. A cheaper colour shader (one weighted filter
/// for both formats) read -20 % on the root row and +9 % turned, and was
/// dropped. A lower minimum needs blocks between 248 and 1,016 measured,
/// and changing frames read without the added 1.31 ms.
pub const SLIM_MIN: u32 = 1024;

/// Regions of the order ring.
pub(crate) const RING_REGIONS: usize = 3;

/// Instances a ring region holds when the window is made (3 MB for the
/// three), enough for a scene of about 250,000 ordered instances without a
/// grow; it grows when a frame's lists need more.
pub(crate) const RING_START: u32 = 1 << 18;

/// A patched list this short (64 KB) goes whole to a region no running
/// submission reads, when the GPU reads its own, rather than staged into
/// it: copying it costs less than taking the staging ring, which may wait
/// for the GPU.
const WHOLE_FRESH_SLOTS: u32 = 1 << 14;

/// Cumulative encode counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EncodeStats {
    /// Draw-list builds, each on a frame drawn whole: the painter list's
    /// structure or a layer changed, or (`order_relayouts`) entries'
    /// addresses changed and the lists had no room for them, on that frame
    /// or one drawn in damaged rects since the last build.
    pub list_builds: u64,
    /// Frames whose draw lists were patched in place: only entries' first
    /// records or counts changed, and the lists had room for them.
    pub order_patches: u64,
    /// Frames whose entries' addresses alone changed, and the lists must be
    /// built again (on the next frame drawn whole). With slack when they
    /// were built without it (after a structural or layer change), an
    /// entry had no span (it held no records, or was in a direct unit), a
    /// grow found no spare slot in reach or a list was left more than half
    /// spare. Exactly when a changed entry's segment held `DIRECT_MIN`
    /// records of its kind (no slack lets such a frame patch), or more
    /// entries changed than a frame notes. Lists already waiting for a
    /// build try no patch, and count nothing here.
    pub order_relayouts: u64,
    /// Patched frames whose list went whole to another region because the
    /// GPU read its own: the list was short and a region was free, or its
    /// rewritten slots were more ranges than a staged write takes.
    pub order_patch_fallbacks: u64,
    /// Footprints computed, of runs and of container groups.
    pub footprint_writes: u64,
    /// Layer offsets computed, of runs and of container groups.
    pub layer_writes: u64,
    /// Container groups' entries carried across structural frames.
    pub entries_carried: u64,
    /// Container groups structural frames kept whole, unvisited
    /// ([`FrameReport::groups_kept`](crate::FrameReport::groups_kept)).
    pub groups_kept: u64,
    /// The layering's fallbacks to layering whole ([`FrameReport::layer_fallbacks`](crate::FrameReport::layer_fallbacks)).
    pub layer_fallbacks: u64,
    /// Structural frames that patched the last cut in the store's windows
    /// ([`FrameReport::cut_patched`](crate::FrameReport::cut_patched)).
    pub cuts_patched: u64,
    /// Structural frames that cut the painter list again, by why they did
    /// not patch ([`FrameReport::cut_fallback`](crate::FrameReport::cut_fallback)).
    pub cut_fallbacks: CutFallbacks,
    /// Bytes written to the order ring.
    pub order_bytes: u64,
    /// Order-list writes staged: a whole list because the GPU was still
    /// reading every other ring region, or a patch's ranges because it was
    /// still reading theirs.
    pub order_staged: u64,
    /// Order-ring growths: a build's lists passed a ring region, so the
    /// ring was replaced by a larger one (a transition frame).
    pub ring_grows: u64,
    /// List builds whose order lists passed the largest ring region the
    /// device binds: those frames draw run by run, merging runs whose
    /// records follow each other.
    pub order_overflows: u64,
    /// Effect barriers encoded: each ends a pass and loads the target in
    /// the next.
    pub effect_barriers: u64,
    /// Passes that set the slotted bind group: each drew a kind read
    /// through the slot table or the series ranges (glyphs, series draws),
    /// and set the group once, before its first such draw. A pass with
    /// none sets nothing.
    pub slotted_sets: u64,
    /// Flips of the kinds the draw lists walk: up to every kind when the
    /// store brings its first series draw, which builds the lists again,
    /// and back to the chart-free kinds at the first build after its last
    /// series draw goes.
    pub kind_flips: u64,
    /// Test builds only (`testing`): the vertices the draws asked for, each
    /// draw's strip times its instances.
    #[cfg(any(test, feature = "testing"))]
    pub vertices: u64,
    /// Test builds only (`testing`): pipeline switches inside a pass from
    /// a pipeline over one bind-group set to one over another, each of
    /// which makes wgpu bind a group again. A pass makes at most one, at
    /// its first slotted draw after other kinds: from then on it draws
    /// every kind with pipelines over both groups.
    #[cfg(any(test, feature = "testing"))]
    pub group_switches: u64,
    /// Test builds only (`testing`): full quad draws encoded with the inset
    /// strip (ten vertices a record), each holding an inset shadow when
    /// its lists were built (a patch keeps the flag); in the overlay band
    /// it counts the items flagged for it as the band is built, not the
    /// draws a frame makes of them.
    #[cfg(any(test, feature = "testing"))]
    pub hollow_draws: u64,
    /// Test builds only (`testing`): of `order_relayouts`, the frames whose
    /// patch cut or joined a draw and found no room for its pieces.
    #[cfg(any(test, feature = "testing"))]
    pub piece_no_room: u64,
    /// Test builds only (`testing`): the patches whose pieces followed the
    /// entries a grow moved.
    #[cfg(any(test, feature = "testing"))]
    pub piece_follows: u64,
}

/// How a window encodes its draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncodeMode {
    /// Layered order lists: the product.
    #[default]
    Layered,
    /// One `vs_direct` draw per run in painter's order: the reference
    /// renderer, for tests and the bench only.
    PerRun,
}

/// The ring's regions and which one the current lists are in.
#[derive(Debug)]
struct OrderRing {
    region_instances: u32,
    /// The most instances a region may grow to.
    most: u32,
    /// The region size a build asked for: the window grows the ring to it.
    wanted: Option<u32>,
    /// Per region: the last submission that reads it, or that carries a
    /// staged copy into it (0: none).
    tags: [u64; RING_REGIONS],
    current: usize,
    /// The frame's write into the current region is staged: its copy goes
    /// out with a later submission, which tags the region even when the
    /// frame does not read it (drawn in damaged rects, or not drawn), so no
    /// later frame writes the region in place before the copy has run.
    staged: bool,
}

/// Where the frame's order list goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RingWrite {
    /// The region's byte offset in the ring slab.
    pub(crate) offset: u64,
    /// No running submission reads the region: write it in place.
    pub(crate) fresh: bool,
    /// Only the slots the frame's patch rewrote, else the whole list.
    pub(crate) ranges: bool,
}

/// A draw-list item as tests compare it: (slot, ordered, full, first,
/// count).
#[cfg(feature = "testing")]
pub type DrawListItem = (u8, bool, bool, u32, u32);

/// What [`Encoder::prepare`] and [`Encoder::build_stale`] did this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prepared {
    pub(crate) layers: LayerReport,
    /// The lists were built again.
    pub(crate) rebuilt: bool,
    /// The lists were patched in place.
    pub(crate) patched: bool,
    /// The build only frames not drawn whole asked for (`metrics`).
    #[cfg(feature = "metrics")]
    pub(crate) deferred: bool,
}

impl Prepared {
    /// Its lists' and layering's counters into a frame's `report`.
    pub(crate) const fn report(&self, report: &mut crate::FrameReport) {
        report.lists_built = self.rebuilt;
        report.lists_patched = self.patched;
        #[cfg(feature = "metrics")]
        {
            report.lists_built_deferred = self.deferred;
        }
        let layers = &self.layers;
        report.footprint_writes = layers.footprints;
        report.layer_writes = layers.layers;
        report.entries_walked = layers.walked;
        report.groups_visited = layers.groups;
        report.entries_carried = layers.carried;
        report.groups_kept = layers.kept;
        report.layer_fallbacks = layers.fallbacks;
        report.layer_queries = layers.queries;
        report.cut_patched = layers.patched;
        report.cut_fallback = layers.fallback;
        report.groups_moved = layers.moved;
    }
}

/// What [`Encoder::record`] encoded.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recorded {
    pub(crate) draws: u32,
    /// Of `draws`, the full quad pipeline's.
    pub(crate) full_draws: u32,
    /// Of `draws`, the colour glyph pipeline's.
    pub(crate) color_draws: u32,
    pub(crate) instances: u32,
    pub(crate) barriers: u32,
    /// Passes that set the slotted group.
    pub(crate) slotted_sets: u32,
    /// Switches between pipelines over different group sets (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) group_switches: u32,
    /// The vertices the draws asked for (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) vertices: u64,
    /// Draws with the inset strip (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) hollow_draws: u32,
}

/// A window's encode state: its layers, lists and order ring.
#[derive(Debug)]
pub(crate) struct Encoder {
    layering: Layering,
    lists: Lists,
    ring: OrderRing,
    direct_min: u32,
    max_rows: usize,
    /// The lists must be built again before a frame draws them whole: the
    /// first frame, a setting or mode switch, or a frame whose structure,
    /// layers or addresses changed past what a patch takes. They may be
    /// half patched (a patch that failed partway); no patch is tried on
    /// them, and nothing draws them or writes them to the ring until the
    /// build (a frame's report still reads their counts).
    stale: bool,
    /// The build the stale lists wait for is with spans and slack: a
    /// failed patch asked for room, or an address change would have on
    /// the exact lists they wait for.
    stale_spans: bool,
    /// The last build was with spans: a ring growth builds the same way.
    spans: bool,
    /// The store held series draws at the last [`Self::prepare`]: a build
    /// cuts each series bucket where the pipeline changes, so each series
    /// draw takes its own pipeline. Without it every series draw takes the
    /// pipeline that draws them all.
    pub(crate) series: bool,
    /// A frame not drawn whole left the lists stale (`metrics`: reports
    /// `lists_built_deferred`).
    #[cfg(feature = "metrics")]
    deferred: bool,
    /// This frame's own changes ask for a build, as they did before builds
    /// waited for a frame drawn whole (`metrics`).
    #[cfg(feature = "metrics")]
    marked: bool,
    /// The last update's visits for the bases and absolute layers
    /// ([`LayerReport::rebased`]). For tests.
    #[cfg(feature = "testing")]
    rebased: u32,
    mode: EncodeMode,
    /// The frame's order list, padded to 16 bytes when shorter.
    pad: [u32; 4],
    /// The damage of a frame drawn with `render`, and its redraw.
    damage: damage::Damage,
    pub(crate) stats: EncodeStats,
}

impl Encoder {
    /// An encoder for a ring of `region_instances` per region (it grows up
    /// to `most`), direct units of at least [`DIRECT_MIN`] records,
    /// `max_rows` rows and `max_runs` painter entries.
    pub(crate) fn new(region_instances: u32, most: u32, max_rows: u32, max_runs: u32) -> Self {
        let mut lists = Lists::default();
        lists.reserve(region_instances);
        let runs = max_runs as usize;
        lists.reserve_spans(runs, changes_capacity(runs));
        Self {
            layering: Layering::default(),
            lists,
            ring: OrderRing {
                region_instances,
                most: most.max(region_instances),
                wanted: None,
                tags: [0; RING_REGIONS],
                current: 0,
                staged: false,
            },
            direct_min: DIRECT_MIN,
            max_rows: max_rows as usize,
            stale: true,
            stale_spans: false,
            spans: false,
            series: false,
            #[cfg(feature = "metrics")]
            deferred: false,
            #[cfg(feature = "metrics")]
            marked: false,
            #[cfg(feature = "testing")]
            rebased: 0,
            mode: EncodeMode::Layered,
            pad: [0; 4],
            damage: damage::Damage::new(max_rows as usize),
            stats: EncodeStats::default(),
        }
    }

    /// The ring slab's size in bytes: its list regions, then its damage
    /// areas.
    pub(crate) fn ring_bytes(region_instances: u32) -> u64 {
        (RING_REGIONS as u64 * u64::from(region_instances.max(4))
            + DAMAGE_AREAS as u64 * u64::from(DAMAGE_SLOTS))
            * 4
    }

    /// The fewest records a direct unit holds; the next frame drawn whole
    /// builds its lists again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_direct_min(&mut self, direct_min: u32) {
        self.direct_min = direct_min.max(1);
        self.stale_again(false);
    }

    /// How the lists split buckets between the slim and full pipelines;
    /// the next frame drawn whole builds its lists again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_split(&mut self, split: Split) {
        self.lists.set_split(split);
        self.damage.set_split(split);
        self.stale_again(false);
    }

    /// The split [`Self::set_split`] set last. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn split(&self) -> Split {
        self.lists.split()
    }

    /// The overlay band's `items` as just built: with the inset strip off
    /// ([`Split::hollow`]) none takes it, else those that do are counted
    /// ([`EncodeStats::hollow_draws`]). For tests: the band draws outside
    /// the lists.
    #[cfg(feature = "testing")]
    pub(crate) fn hollow_band(&mut self, items: &mut [Item]) {
        let hollow = self.lists.split().hollow;
        for item in items {
            if !hollow {
                item.set_inset(false);
            }
            self.stats.hollow_draws += u64::from(item.is_inset());
        }
    }

    /// The most instances a ring region may grow to (at least its size
    /// now), in place of the device's binding limit; the next frame drawn
    /// whole builds its lists again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_ring_most(&mut self, most: u32) {
        self.ring.most = most.max(self.ring.region_instances);
        self.stale_again(false);
    }

    /// The lists wait for a build, with `spans` and slack or exact, before
    /// a frame draws them whole.
    const fn stale_again(&mut self, spans: bool) {
        self.stale = true;
        self.stale_spans = spans;
    }

    /// The region size the last build asked the ring to grow to.
    pub(crate) fn take_ring_growth(&mut self) -> Option<u32> {
        self.ring.wanted.take()
    }

    /// The ring slab now holds regions of `region_instances`, none read by
    /// a running submission: build the lists again into it, from the
    /// painter list with `full_entries` entries drawn full.
    pub(crate) fn ring_grown(
        &mut self,
        region_instances: u32,
        painter: &[PRun],
        full_entries: u32,
    ) {
        self.ring.region_instances = region_instances;
        self.ring.tags = [0; RING_REGIONS];
        self.ring.current = 0;
        self.ring.staged = false;
        self.damage.ring_grown();
        self.lists.reserve(region_instances);
        self.stats.ring_grows += 1;
        self.build(painter, full_entries > 0, false, self.spans);
    }

    /// Build the lists into the current ring regions, with `spans` and
    /// slack or exact; `any_full`, the painter list may hold an entry drawn
    /// full. One that passes a region asks the ring to grow (`may_grow`)
    /// when it can, and draws run by run for now.
    fn build(&mut self, painter: &[PRun], any_full: bool, may_grow: bool, spans: bool) {
        self.spans = spans;
        // Each epoch's highest layer exact, as the buckets are sized from it
        // (F-771 step 3).
        self.layering.exact_max();
        // The kinds this build walks: a flip either way is counted.
        self.stats.kind_flips += u64::from(self.lists.kinds() != kinds_of(self.series));
        let built = self.lists.build(
            painter,
            &self.layering.layer,
            &self.layering.max_layer,
            self.direct_min,
            self.ring.region_instances,
            spans,
            any_full,
            self.series,
        );
        if let Err(needed) = built {
            let most = u64::from(self.ring.most);
            if may_grow && needed <= most {
                // The next power of two, or the most a region may hold
                // when that is less and still holds the lists.
                let region = needed.next_power_of_two().min(most);
                self.ring.wanted = Some(u32::try_from(region).unwrap_or(self.ring.most));
            } else {
                self.stats.order_overflows += 1;
            }
            self.lists.per_run(painter, true);
        }
    }

    /// Switch how the window encodes; the next frame builds its lists
    /// again. Whether the mode changed: the layering then starts over, and
    /// the caller marks the store's runs stale (their cached footprints
    /// missed the frames drawn in the other mode).
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn set_mode(&mut self, mode: EncodeMode) -> bool {
        if mode == self.mode {
            return false;
        }
        self.mode = mode;
        self.stale_again(false);
        self.layering = Layering::default();
        true
    }

    /// The store's painter list and layers brought up to date, and the
    /// lists patched in place when only addresses changed and they have
    /// room; otherwise left to wait for a build, which the next frame drawn
    /// whole makes ([`Self::build_stale`]). The per-run reference builds
    /// its lists here.
    pub(crate) fn prepare(&mut self, store: &mut Store, rows: &Rows) -> Prepared {
        let changes = store.refresh();
        self.series = store.holds_series();
        let mut prepared = Prepared::default();
        #[cfg(feature = "metrics")]
        {
            self.marked = false;
        }
        #[cfg(feature = "testing")]
        {
            self.rebased = 0;
        }
        if self.mode == EncodeMode::PerRun {
            store.layered();
            if changes.structure || changes.addresses || self.stale {
                self.lists.per_run(store.painter(), false);
                self.stale = false;
                #[cfg(feature = "metrics")]
                {
                    self.deferred = false;
                }
                prepared.rebuilt = true;
            }
            return prepared;
        }
        let input = store.layering_input();
        prepared.layers = self.layering.update(
            LayerInput {
                changes,
                geometry: input.geometry,
                painter: input.painter,
                runs: input.runs,
                vacated: input.vacated,
                reshaped: input.reshaped,
                windows: input.windows,
            },
            rows,
            self.max_rows,
        );
        store.layered();
        #[cfg(feature = "testing")]
        {
            self.rebased = prepared.layers.rebased;
        }
        self.stats.footprint_writes += u64::from(prepared.layers.footprints);
        self.stats.layer_writes += u64::from(prepared.layers.layers);
        self.stats.entries_carried += u64::from(prepared.layers.carried);
        self.stats.groups_kept += u64::from(prepared.layers.kept);
        self.stats.layer_fallbacks += u64::from(prepared.layers.fallbacks);
        self.stats.cuts_patched += u64::from(prepared.layers.patched);
        if let Some(why) = prepared.layers.fallback {
            self.stats.cut_fallbacks.note(why);
        }
        // The lists walk the kinds of their last build: a chart-free
        // window's, those before the series draws. The store's first series
        // draw flips them to every kind, and needs no build of its own: it
        // comes with a structural change, which builds them again. The flip
        // back waits for the next build, which the last series draw's going
        // makes anyway. Each build counts the flip it makes
        // ([`Self::build`]).
        debug_assert!(
            !self.series
                || self.lists.kinds() != CHART_FREE as u32
                || changes.structure
                || prepared.layers.changed
                || self.stale,
            "the store's first series draw came with no structural change: a new run or \
             segment is spliced into the painter list, and a run whose kind changes in place \
             is readdressed and grouped again (`Store::place_runs`; the store test \
             `a_kind_swap_with_equal_counts_reads_its_addresses_again` pins it), each of which \
             builds the lists"
        );
        if changes.structure || prepared.layers.changed {
            // Built again exactly, as after any structural or layer change.
            self.stale_again(false);
            #[cfg(feature = "metrics")]
            {
                self.marked = true;
            }
            return prepared;
        }
        if !changes.addresses || self.stale {
            // Nothing the lists hold changed, or they wait for a build
            // already: a patch of stale lists is not tried.
            #[cfg(feature = "metrics")]
            {
                // Had the waiting exact build been made when it was asked
                // for, this frame's patch would have failed on it and built
                // again: the build is this frame's own too.
                self.marked = changes.addresses && !self.stale_spans;
            }
            if changes.addresses && !self.stale_spans {
                // A patch of the exact lists that wait would have failed (no
                // exact list has room) and asked for a build with slack,
                // unless slack would not help: the build that waits takes
                // the room, so the next such frame patches the built lists
                // instead of building them again (F-855). A wish for room
                // already made is kept; while the answer is exact, each such
                // frame asks again (at most the store's notes, read as a
                // patch of exact lists reads them).
                self.stale_spans = store.readdressed().is_some_and(|changed| {
                    Lists::rebuild(store.painter(), changed, self.direct_min) == Patch::Spans
                });
            }
            return prepared;
        }
        // Only entries' first records or counts changed: patched in place
        // where the lists have room, else built again (with slack, unless
        // no slack would let such a frame patch). Past the changes the
        // store notes, built exactly. A failed patch may leave the lists
        // half patched: the build writes them whole.
        let patch = store.readdressed().map_or(Patch::Exact, |changed| {
            self.lists.patch(store.painter(), changed, self.direct_min)
        });
        #[cfg(any(test, feature = "testing"))]
        {
            self.stats.piece_no_room = u64::from(self.lists.no_room);
            self.stats.piece_follows = u64::from(self.lists.follows);
        }
        if patch == Patch::Done {
            prepared.patched = true;
            self.stats.order_patches += 1;
            return prepared;
        }
        self.stats.order_relayouts += 1;
        self.stale_again(patch == Patch::Spans);
        #[cfg(feature = "metrics")]
        {
            self.marked = true;
        }
        prepared
    }

    /// A frame drawn whole (`whole`) reads the lists: build them when they
    /// wait for a build, from the painter list with `full_entries` entries
    /// drawn full, and say so in `prepared`. A frame drawn in damaged rects,
    /// or not drawn, builds nothing and leaves them waiting.
    pub(crate) fn build_stale(
        &mut self,
        whole: bool,
        prepared: &mut Prepared,
        painter: &[PRun],
        full_entries: u32,
    ) {
        if !self.stale {
            return;
        }
        if !whole {
            #[cfg(feature = "metrics")]
            {
                self.deferred = true;
            }
            return;
        }
        #[cfg(feature = "metrics")]
        {
            prepared.deferred = std::mem::take(&mut self.deferred) && !self.marked;
        }
        self.stale = false;
        prepared.rebuilt = true;
        self.stats.list_builds += 1;
        self.build(painter, full_entries > 0, true, self.stale_spans);
    }

    /// The frame's staged write into the current ring region, if it made
    /// one, goes out with submission `carrier`: tag the region with it.
    /// For frames that do not read the region (drawn in damaged rects, or
    /// not drawn).
    pub(crate) fn ring_carried(&mut self, carrier: u64) {
        if std::mem::take(&mut self.ring.staged) {
            let tag = &mut self.ring.tags[self.ring.current];
            *tag = (*tag).max(carrier);
        }
    }

    /// Total `Containers::update` `geom()` evaluations performed so far.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) const fn geom_calls(&self) -> u64 {
        self.layering.geom_calls()
    }

    /// The submission the current ring region is tagged with. For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn ring_current_tag(&self) -> u64 {
        self.ring.tags[self.ring.current]
    }

    /// Whether the window draws with the layered lists, whose layering
    /// damage reads: the per-run reference redraws whole.
    pub(crate) fn layered(&self) -> bool {
        self.mode == EncodeMode::Layered
    }

    /// Every structural frame cuts the painter list again, none patches
    /// the last cut (F-771 step 4a). For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn set_cuts_only(&mut self, on: bool) {
        self.layering.cuts_only = on;
    }

    /// Each painter entry's absolute layer.
    #[cfg(feature = "testing")]
    pub(crate) fn layers(&self) -> &[u32] {
        &self.layering.layer
    }

    /// The last update's visits for the bases and absolute layers. For
    /// tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn groups_rebased(&self) -> u32 {
        self.rebased
    }

    /// Groups the last cut kept whole, not rebased by it or by an update
    /// since, whose base is not 0. For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn kept_based(&self) -> u32 {
        self.layering.kept_based()
    }

    /// The window groups the last patched cut kept whole. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_kept(&self) -> u32 {
        self.layering.window_kept()
    }

    /// Of those, the top groups with a base and a child. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_tops_based(&self) -> u32 {
        self.layering.window_tops_based()
    }

    /// The old child groups the last patched cut vacated. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_departed(&self) -> u32 {
        self.layering.window_departed()
    }

    /// Each painter entry's epoch (its group's; 0 for a barrier). For
    /// tests.
    #[cfg(feature = "testing")]
    pub(crate) fn epochs(&self) -> Vec<u32> {
        (0..self.layering.layer.len() as u32)
            .map(|p| self.layering.epoch_of(p))
            .collect()
    }

    /// The buckets the lists' last build sized. For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn buckets_built(&self) -> usize {
        self.lists.buckets_built()
    }

    /// The kinds the lists' last build walked ([`Lists::kinds`]). For
    /// tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn kinds_built(&self) -> u32 {
        self.lists.kinds()
    }

    /// Whether the lists wait for a build. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn lists_waiting(&self) -> bool {
        self.stale
    }

    /// The lists wait for a build of the kind the last one was (with spans
    /// and slack, or exact). For tests: the next frame drawn whole builds
    /// what a fresh build of the same painter list and layers gives.
    #[cfg(feature = "testing")]
    pub(crate) const fn build_again(&mut self) {
        self.stale_again(self.spans);
    }

    /// The order list and the items. For tests.
    #[cfg(feature = "testing")]
    pub(crate) fn draw_lists(&self) -> (Vec<u32>, Vec<DrawListItem>) {
        let items = self.lists.items.iter();
        (
            self.lists.order.clone(),
            items
                .map(|item| {
                    (
                        item.slot,
                        item.is_ordered(),
                        item.is_full(),
                        item.first,
                        item.count,
                    )
                })
                .collect(),
        )
    }

    /// Slots in the current order list: instances, spare ones included.
    pub(crate) fn ordered_instances(&self) -> u32 {
        self.lists.ordered_instances()
    }

    /// Of those, the spare slots: they draw nothing.
    pub(crate) fn spare_slots(&self) -> u32 {
        self.lists.spare_slots()
    }

    /// Choose the region a rebuilt order list goes to, with `fence`: one no
    /// running submission reads (other than the current one), else the
    /// oldest. `None` when the list is empty.
    pub(crate) fn ring_write(&mut self, fence: Fence) -> Option<RingWrite> {
        self.ring.staged = false;
        if self.lists.order.is_empty() {
            return None;
        }
        let others = (0..RING_REGIONS).filter(|&r| r != self.ring.current);
        let region = others
            .clone()
            .find(|&r| self.ring.tags[r] <= fence.done)
            .or_else(|| others.min_by_key(|&r| self.ring.tags[r]))
            .expect("three regions");
        let fresh = self.ring.tags[region] <= fence.done;
        if !fresh {
            self.stats.order_staged += 1;
        }
        self.ring.current = region;
        self.ring.staged = !fresh;
        Some(RingWrite {
            offset: self.region_offset(region),
            fresh,
            ranges: false,
        })
    }

    /// Where a patched frame's rewritten slots go, with `fence`: into the
    /// current region, in place when no running submission reads it. When
    /// one does, a list of at most [`WHOLE_FRESH_SLOTS`] goes whole to a
    /// region none reads, if there is one; else the slots are staged as
    /// merged ranges of at least 16 bytes when they are at most
    /// [`lists::STAGED_RANGES`]; else the whole list goes where
    /// [`Self::ring_write`] places a build's. Each whole write is counted
    /// `order_patch_fallbacks`. `None` when nothing was rewritten.
    pub(crate) fn patch_write(&mut self, fence: Fence) -> Option<RingWrite> {
        self.ring.staged = false;
        if self.lists.dirty.is_empty() {
            return None;
        }
        let current = self.ring.current;
        let offset = self.region_offset(current);
        if self.ring.tags[current] <= fence.done {
            return Some(RingWrite {
                offset,
                fresh: true,
                ranges: true,
            });
        }
        let free = (0..RING_REGIONS).any(|r| r != current && self.ring.tags[r] <= fence.done);
        if free && self.lists.ordered_instances() <= WHOLE_FRESH_SLOTS {
            self.stats.order_patch_fallbacks += 1;
            return self.ring_write(fence);
        }
        if self.lists.stage_ranges() {
            self.stats.order_staged += 1;
            self.ring.staged = true;
            return Some(RingWrite {
                offset,
                fresh: false,
                ranges: true,
            });
        }
        self.stats.order_patch_fallbacks += 1;
        self.ring_write(fence)
    }

    /// Region `region`'s byte offset in the ring slab.
    fn region_offset(&self, region: usize) -> u64 {
        region as u64 * u64::from(self.ring.region_instances) * 4
    }

    /// The bytes `write` takes: the whole list's, padded to 16 when
    /// shorter, or the rewritten ranges'.
    pub(crate) fn order_bound(&self, write: RingWrite) -> u64 {
        if write.ranges {
            self.lists.dirty_bytes()
        } else {
            u64::from(self.lists.ordered_instances()).max(4) * 4
        }
    }

    /// Write the frame's order-list bytes through `sink` as `write` says:
    /// the whole list at its region (padded to 16 bytes when shorter, as
    /// every staged write is at least 16, so the ring takes exactly 4
    /// bytes a slot from 4 slots up), or each rewritten range at its place
    /// in the current one. The bytes written.
    pub(crate) fn write_order(&mut self, write: RingWrite, sink: &mut dyn Sink) -> u64 {
        let order = &self.lists.order;
        let mut written = 0;
        if write.ranges {
            for &(start, end) in &self.lists.dirty {
                let bytes: &[u8] = bytemuck::cast_slice(&order[start as usize..end as usize]);
                sink.write(write.offset + u64::from(start) * 4, bytes);
                written += bytes.len() as u64;
            }
        } else {
            let bytes: &[u8] = if order.len() < self.pad.len() {
                self.pad = [0; 4];
                self.pad[..order.len()].copy_from_slice(order);
                bytemuck::cast_slice(&self.pad)
            } else {
                bytemuck::cast_slice(order)
            };
            sink.write(write.offset, bytes);
            written = bytes.len() as u64;
        }
        self.stats.order_bytes += written;
        written
    }

    /// Encode the frame's passes into `view` for the submission `open`:
    /// the current region is tagged with it. When `extent` is smaller than
    /// `texture_size` (a screen-sized backing texture), pass 0 loads the
    /// attachment and fills `extent` under a scissor rather than clearing the
    /// whole backing texture.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        extent: (u32, u32),
        texture_size: (u32, u32),
        clear: wgpu::Color,
        kinds: &Kinds,
        groups: &Groups,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        open: u64,
    ) -> Recorded {
        if !self.lists.order.is_empty() {
            self.ring.tags[self.ring.current] = open;
        }
        self.ring.staged = false;
        let base = self.ring.current as u32 * self.ring.region_instances;
        let items = &self.lists.items;
        let passes = items.iter().filter(|item| item.slot == BARRIER).count() + 1;
        let oversized = extent != texture_size;
        let mut recorded = Recorded {
            barriers: passes as u32 - 1,
            ..Recorded::default()
        };
        for (index, chunk) in items.split(|item| item.slot == BARRIER).enumerate() {
            let writes = timestamps
                .as_ref()
                .map(|writes| wgpu::RenderPassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: if index == 0 {
                        writes.beginning_of_pass_write_index
                    } else {
                        None
                    },
                    end_of_pass_write_index: if index + 1 == passes {
                        writes.end_of_pass_write_index
                    } else {
                        None
                    },
                });
            let load = if index == 0 && !oversized {
                wgpu::LoadOp::Clear(clear)
            } else {
                wgpu::LoadOp::Load
            };
            let mut pass = Pass::begin(
                encoder,
                &wgpu::RenderPassDescriptor {
                    label: Some("kui frame"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: writes,
                    occlusion_query_set: None,
                    multiview_mask: None,
                },
            );
            let mut bound = Bound {
                per_run: self.mode == EncodeMode::PerRun,
                ..Bound::default()
            };
            if oversized {
                pass.viewport(extent);
                pass.scissor([0, 0, extent.0, extent.1]);
                if index == 0 {
                    pass.bind(&kinds.fill, &groups.main);
                    pass.triangle();
                    recorded.draws += 1;
                    bound.pipeline = Some(FILL_KEY);
                    #[cfg(any(test, feature = "testing"))]
                    {
                        bound.groups = kinds.groups_of(&kinds.fill);
                    }
                }
            }
            draw_items(
                &mut pass,
                chunk,
                kinds,
                groups,
                base,
                &mut bound,
                &mut recorded,
            );
        }
        recorded.count(&mut self.stats);
        recorded
    }
}

/// A pipeline's key: `(slot, pipe, ordered|full)` ([`Item::pipeline_key`]),
/// or [`BARRIER`] for the fill / left-dimmed sentinels. The band's emitter
/// keys ([`EMITTER`]) use the third byte for "under the modal"
/// (`draw_band`): an emitter never reads the order list.
type PipelineKey = (u8, u8, u8);

/// The pipeline key of the fill: no kind's, and it binds the main group.
const FILL_KEY: PipelineKey = (BARRIER, 0, 1);
/// The key a band pass holds once it leaves its dimmed items: no item's, so
/// the next one switches pipelines and keeps the groups bound.
const LEFT_DIMMED: PipelineKey = (BARRIER, 0, 2);

/// What a pass has bound so far.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Bound {
    /// The pipeline's key; none: nor the main group.
    pub(crate) pipeline: Option<PipelineKey>,
    /// The slotted group is set.
    pub(crate) slotted: bool,
    /// The series group is set.
    pub(crate) series: bool,
    /// The per-run reference ([`EncodeMode::PerRun`]) draws: one draw per
    /// item, so no item joins the open draw.
    pub(crate) per_run: bool,
    /// The vertices of one record's strip in the bound pipeline
    /// ([`crate::kinds::vertices`]).
    pub(crate) vertices: u32,
    /// The bound pipeline's group count; 0: none bound (test builds).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) groups: usize,
}

/// Encode draws of a pass, `bound` what it has bound so far. A pipeline is
/// bound when the kind, the list read or the pipeline (slim or full: for
/// glyphs, plain or colour; for series draws, the pipeline index) changes; the main
/// group with the pass's first, and the slotted group once, before the
/// pass's first draw of a slotted kind. From then on the
/// pass draws every kind with pipelines over both groups, so no switch
/// makes wgpu bind one again.
///
/// An item drawn by the bound pipeline whose instances follow the open
/// draw's extends it: one draw over both reads the same instances in the
/// same order with the same bindings and clip, so it blends as the two
/// would. So pieces and sub-lists of one class that lie side by side (a
/// slim piece after a cut, and the slim sub-list after it) are one draw.
/// The open draw is encoded before a switch and when the call ends (the
/// damage path calls once per scissored rect). The per-run reference joins
/// none ([`Bound::per_run`]).
#[expect(
    clippy::inline_always,
    reason = "a shim over draw_items_as::<false>: the retained passes keep today's one call"
)]
#[inline(always)]
fn draw_items(
    pass: &mut Pass<'_>,
    items: &[Item],
    kinds: &Kinds,
    groups: &Groups,
    base: u32,
    bound: &mut Bound,
    recorded: &mut Recorded,
) {
    draw_items_as::<false>(pass, items, kinds, groups, base, bound, recorded);
}

/// [`draw_items`], with the dimmed pipelines when `DIMMED` (overlay-band
/// items under a modal, which draw directly only). A const parameter, so
/// the retained passes' copy has no test for it.
fn draw_items_as<const DIMMED: bool>(
    pass: &mut Pass<'_>,
    items: &[Item],
    kinds: &Kinds,
    groups: &Groups,
    base: u32,
    bound: &mut Bound,
    recorded: &mut Recorded,
) {
    // The open draw, and whether it holds an inset shadow: a full quad
    // draw that does takes the inset strip, so a draw joined from items
    // takes it when any of them holds one.
    let mut open: Option<(Range<u32>, bool)> = None;
    for item in items {
        let key = item.pipeline_key();
        let ordered = item.is_ordered();
        let full = item.is_full();
        let item_inset = item.is_inset();
        debug_assert!(
            !item_inset || (item.slot == QUAD_SLOT && full),
            "only a full quad draw takes the inset strip"
        );
        let first = if ordered {
            base + item.first
        } else {
            item.first
        };
        recorded.instances += item.count;
        if !bound.per_run
            && let Some((draw, inset)) = &mut open
            && bound.pipeline == Some(key)
            && draw.end == first
        {
            draw.end += item.count;
            *inset |= item_inset;
            continue;
        }
        if let Some((draw, inset)) = open.take() {
            draw_open(pass, bound.vertices, draw, inset, recorded);
        }
        if bound.pipeline != Some(key) {
            let slot = item.slot as usize;
            let pipeline = if DIMMED {
                debug_assert!(!ordered, "the band draws directly");
                kinds.dimmed_pipeline(slot, item.pipe, full, bound.slotted)
            } else {
                kinds.pipeline(slot, item.pipe, ordered, full, bound.slotted)
            };
            #[cfg(any(test, feature = "testing"))]
            {
                let over = kinds.groups_of(pipeline);
                if bound.groups != 0 && bound.groups != over {
                    recorded.group_switches += 1;
                }
                bound.groups = over;
            }
            if bound.pipeline.is_none() {
                pass.bind(pipeline, &groups.main);
            } else {
                pass.switch(pipeline);
            }
            if !bound.slotted && SLOTTED.contains(item.slot as usize) {
                pass.set_group(kui_records::bindings::SLOTTED_GROUP, &groups.slotted);
                bound.slotted = true;
                recorded.slotted_sets += 1;
            }
            if !bound.series && item.slot == crate::kinds::SERIES {
                let series = groups
                    .series
                    .as_ref()
                    .expect("a series draw has its bind group");
                pass.set_group(kui_records::bindings::SERIES_GROUP, series);
                bound.series = true;
            }
            bound.pipeline = Some(key);
            bound.vertices = vertices(item.slot, item.pipe);
        }
        open = Some((first..first + item.count, item_inset));
        recorded.draws += 1;
        let kind = DRAWN.get(item.slot as usize);
        recorded.full_draws += u32::from(full && kind == Some(&KindId::Quad));
        recorded.color_draws += u32::from(full && kind == Some(&KindId::Glyph));
    }
    if let Some((draw, inset)) = open {
        draw_open(pass, bound.vertices, draw, inset, recorded);
    }
}

/// Encode the open draw `draw`: with the inset strip when it holds an inset
/// shadow ([`Item::is_inset`], 10 vertices a record), else strips of `vertices`.
#[inline]
fn draw_open(
    pass: &mut Pass<'_>,
    vertices: u32,
    draw: Range<u32>,
    inset: bool,
    recorded: &mut Recorded,
) {
    let drawn = if inset { 10 } else { vertices };
    #[cfg(any(test, feature = "testing"))]
    {
        recorded.vertices += u64::from(drawn) * u64::from(draw.end - draw.start);
        recorded.hollow_draws += u32::from(inset);
    }
    #[cfg(not(any(test, feature = "testing")))]
    let _ = (drawn, recorded);
    if inset {
        pass.draw_hollow(draw);
    } else {
        pass.draw_strips(vertices, draw);
    }
}

impl Recorded {
    /// Count what the passes recorded into `stats`.
    fn count(&self, stats: &mut EncodeStats) {
        stats.effect_barriers += u64::from(self.barriers);
        stats.slotted_sets += u64::from(self.slotted_sets);
        #[cfg(any(test, feature = "testing"))]
        {
            stats.group_switches += u64::from(self.group_switches);
            stats.vertices += self.vertices;
            stats.hollow_draws += u64::from(self.hollow_draws);
        }
    }
}

/// Build merged direct (`vs_direct`) and closed-form emitter draw items for
/// overlay-band runs in painter's order at `planned_ns`. Expired, empty, or
/// not-yet-started emitters, and loops invisible at display `scale`
/// ([`crate::store::is_invisible_loop`]), are culled on the CPU. Reuses `out`'s allocation
/// (0 steady-frame allocations). Returns whether any emitter item was emitted.
///
/// A quad item draws with the full pipeline when an entry of it holds a
/// full record ([`PRun::is_full`]), else the slim one, and side-by-side
/// entries merge within one class (and a series draw's pipeline) only. The lists' split knob does not
/// reach the band: a record draws the same with either pipeline.
///
/// `BARRIER` (`KindId::Effect`) runs are skipped: backdrop effects require an
/// intermediate retained-target snapshot and are not supported in the overlay
/// band.
///
/// `modal` is the painter entry where the topmost modal root's first
/// segment starts, if a dim names one: the items built from the entries
/// before it are the ones under the modal ([`BandItems::dimmed`]), and no
/// item joins entries from both sides.
pub(crate) fn build_band_items(
    painter: &[PRun],
    emitters: &[kui_records::EmitterRec],
    planned_ns: u64,
    scale: f32,
    modal: Option<u32>,
    out: &mut Vec<Item>,
) -> BandItems {
    out.clear();
    let mut has_emitters = false;
    let modal = modal.map_or(usize::MAX, |entry| entry as usize);
    let mut split = None;
    for (at, entry) in painter.iter().enumerate() {
        if at == modal {
            split = Some(out.len());
        }
        if entry.slot == BARRIER || entry.count == 0 {
            continue;
        }
        if entry.slot == EMITTER {
            for rec_idx in entry.first..entry.first + entry.count {
                let Some(rec) = emitters.get(rec_idx as usize) else {
                    continue;
                };
                if !rec.is_drawing_at(planned_ns) || crate::store::is_invisible_loop(rec, scale) {
                    continue;
                }
                let instances = rec.draw_instances();
                if instances == 0 {
                    continue;
                }
                has_emitters = true;
                out.push(Item::new(
                    EMITTER,
                    false,
                    false,
                    0,
                    false,
                    rec_idx << 6,
                    instances,
                ));
            }
            continue;
        }
        // Its class, as the main lists take a direct unit's: a quad entry
        // with a full record draws with the full pipeline.
        let full = entry.is_full();
        let inset = entry.is_inset();
        let at_split = split == Some(out.len());
        if let Some(last) = out.last_mut()
            && !at_split
            && last.slot == entry.slot
            && last.is_full() == full
            && last.pipe == entry.pipe
            && last.first + last.count == entry.first
        {
            last.count += entry.count;
            last.or_inset(inset);
            continue;
        }
        out.push(Item::new(
            entry.slot,
            false,
            full,
            entry.pipe,
            inset,
            entry.first,
            entry.count,
        ));
    }
    // A modal whose segments hold no entry and come last: all under it.
    let dimmed = split.unwrap_or(if modal == painter.len() { out.len() } else { 0 });
    BandItems {
        has_emitters,
        dimmed,
    }
}

/// What [`build_band_items`] found besides the items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BandItems {
    /// At least one emitter item.
    pub(crate) has_emitters: bool,
    /// How many items, from the first, lie under the modal: 0 with none.
    pub(crate) dimmed: usize,
}

/// Encode the overlay band's direct draws and closed-form emitter draws into
/// an already-open render pass (right after the retained target composite
/// triangle, in the same pass, preserving exact painter's order). Each item
/// is its own [`draw_items`] call, which ends its open draw, so no two band
/// items join one draw.
///
/// The first `dimmed` items lie under a modal: they draw with the dimmed
/// pipelines, which take the blend constant the composite set (`1 - dim`),
/// and the rest as usual, so the switch happens once, at `dimmed`.
#[cold]
#[inline(never)]
pub(crate) fn draw_band(
    pass: &mut Pass<'_>,
    items: &[Item],
    kinds: &Kinds,
    groups: &Groups,
    dimmed: usize,
) {
    let mut bound = Bound::default();
    let mut recorded = Recorded::default();
    for (index, item) in items.iter().enumerate() {
        let under = index < dimmed;
        if index == dimmed && dimmed > 0 && bound.pipeline.is_some_and(|key| key.0 != EMITTER) {
            // Past the modal's start: a key no item has, so the next item
            // switches to its own pipeline over the groups already bound.
            bound.pipeline = Some(LEFT_DIMMED);
        }
        if item.slot == EMITTER {
            if let Some(emitter_group) = groups.emitter.as_ref() {
                let emitter_key = (EMITTER, 0, u8::from(under));
                if bound.pipeline != Some(emitter_key) {
                    let pipeline = if under {
                        &kinds.emitter_dimmed
                    } else {
                        &kinds.emitter
                    };
                    pass.bind_at(
                        pipeline,
                        kui_records::bindings::emitter::GROUP,
                        emitter_group,
                    );
                    bound.pipeline = Some(emitter_key);
                    bound.slotted = false;
                    bound.series = false;
                    #[cfg(any(test, feature = "testing"))]
                    {
                        bound.groups = 1;
                    }
                }
                draw_open(
                    pass,
                    4,
                    item.first..item.first + item.count,
                    false,
                    &mut recorded,
                );
                recorded.draws += 1;
                recorded.instances += item.count;
            }
            continue;
        }
        if bound.pipeline.is_some_and(|key| key.0 == EMITTER) {
            // Re-entering retained-kind pipelines: group 0 held `groups.emitter`.
            bound.pipeline = None;
            #[cfg(any(test, feature = "testing"))]
            {
                bound.groups = 0;
            }
        }
        let item = std::slice::from_ref(item);
        if under {
            draw_items_as::<true>(pass, item, kinds, groups, 0, &mut bound, &mut recorded);
        } else {
            draw_items_as::<false>(pass, item, kinds, groups, 0, &mut bound, &mut recorded);
        }
    }
}

#[cfg(test)]
mod band_split_tests {
    use super::{BandItems, Item, build_band_items};
    use crate::kinds::{PIPE_AREA, PIPE_LINE, SERIES};
    use crate::store::{BARRIER, PRun};

    /// One quad entry of segment `seg`, its records `first..first + count`.
    fn quad(seg: u32, first: u32, count: u32) -> PRun {
        PRun {
            first,
            count,
            run: seg,
            seg,
            slot: 0,
            pipe: 0,
            class: PRun::SLIM,
        }
    }

    /// Side-by-side series entries join only within one pipeline: each
    /// draws with its own.
    #[test]
    fn band_series_entries_join_within_one_pipeline() {
        let series = |first, count, pipe| PRun {
            slot: SERIES,
            pipe,
            ..quad(1, first, count)
        };
        let painter = [
            series(0, 2, PIPE_LINE),
            series(2, 1, PIPE_LINE),
            series(3, 2, PIPE_AREA),
            series(5, 1, PIPE_LINE),
        ];
        let mut out = Vec::new();
        build_band_items(&painter, &[], 0, 1.0, None, &mut out);
        let got: Vec<_> = out
            .iter()
            .map(|item| (item.first, item.count, item.pipe))
            .collect();
        assert_eq!(
            got,
            [(0, 3, PIPE_LINE), (3, 2, PIPE_AREA), (5, 1, PIPE_LINE)]
        );
    }

    fn build(painter: &[PRun], modal: Option<u32>) -> (Vec<(u32, u32)>, BandItems) {
        let mut out = Vec::new();
        let found = build_band_items(painter, &[], 0, 1.0, modal, &mut out);
        let spans = out
            .iter()
            .map(|&Item { first, count, .. }| (first, count))
            .collect();
        (spans, found)
    }

    /// A band item takes the inset strip when an entry it holds has an
    /// inset (merged entries join their flags); a slim entry never joins a
    /// full one.
    #[test]
    fn a_band_item_holding_an_inset_takes_the_inset_strip() {
        let full = |seg, first, inset| PRun {
            class: if inset {
                PRun::FULL | PRun::INSET
            } else {
                PRun::FULL
            },
            ..quad(seg, first, 1)
        };
        let painter = [
            full(1, 0, false),
            full(2, 1, true),
            quad(3, 2, 1),
            full(4, 3, false),
        ];
        let mut out = Vec::new();
        build_band_items(&painter, &[], 0, 1.0, None, &mut out);
        let held: Vec<_> = out
            .iter()
            .map(|item| (item.is_full(), item.is_inset(), item.count))
            .collect();
        assert_eq!(held, [(true, true, 2), (false, false, 1), (true, false, 1)]);
    }

    /// Four side-by-side quad entries join into one item with no modal;
    /// a modal at any entry splits them there and only there, an empty
    /// or barrier entry at the split included; a modal at the first entry
    /// dims nothing, one past the last dims everything.
    #[test]
    fn a_modal_splits_the_band_where_it_starts_and_nothing_joins_across() {
        let painter = [quad(1, 0, 2), quad(2, 2, 3), quad(3, 5, 1), quad(4, 6, 4)];
        let (spans, found) = build(&painter, None);
        assert_eq!((spans, found.dimmed), (vec![(0, 10)], 0));
        for (modal, want) in [
            (1, vec![(0, 2), (2, 8)]),
            (2, vec![(0, 5), (5, 5)]),
            (3, vec![(0, 6), (6, 4)]),
        ] {
            let (spans, found) = build(&painter, Some(modal));
            assert_eq!(spans, want, "modal at entry {modal}");
            assert_eq!(found.dimmed, 1, "modal at entry {modal}");
        }
        let (spans, found) = build(&painter, Some(0));
        assert_eq!((spans, found.dimmed), (vec![(0, 10)], 0), "modal first");
        let (spans, found) = build(&painter, Some(4));
        assert_eq!(
            (spans, found.dimmed),
            (vec![(0, 10)], 1),
            "modal last, empty"
        );
        // An empty segment and a barrier where the modal starts.
        let mut gap = painter.to_vec();
        gap.insert(2, quad(9, 5, 0));
        gap.insert(
            3,
            PRun {
                slot: BARRIER,
                ..quad(9, 0, 0)
            },
        );
        let (spans, found) = build(&gap, Some(2));
        assert_eq!(
            (spans, found.dimmed),
            (vec![(0, 5), (5, 5)], 1),
            "empty start"
        );
        assert!(!found.has_emitters);
        // A barrier that holds a run (a backdrop effect, which the band
        // skips) where the modal starts: a sheet whose first run is one.
        let mut backdrop = painter.to_vec();
        backdrop.insert(
            2,
            PRun {
                slot: BARRIER,
                ..quad(9, 0, 1)
            },
        );
        let (spans, found) = build(&backdrop, Some(2));
        assert_eq!(
            (spans, found.dimmed),
            (vec![(0, 5), (5, 5)], 1),
            "a backdrop start"
        );
    }
}
