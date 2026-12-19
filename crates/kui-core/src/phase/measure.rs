//! The Measure runner: each node's committed entry, the commit that hits
//! it or runs the child, nested runs on the log stack, and the edge
//! commits they defer.
//!
//! A commit of a child under constraints `c` skips the child's run if and
//! only if its Measure bit is clear and `c` equals its committed
//! constraints: only the committed entry answers a commit (F-9's fix). A
//! run is a nested call with its own log level, so `Rd::record` is the
//! same in every lane; its read list is committed after the outermost run
//! returns, from a deferred buffer, since every level borrows the edges.
//!
//! **Dry queries** ([`query`], design §8) answer a child's size without
//! committing it: its measure runs in dry mode, where its own commits are
//! queries too and its queued writes are dropped (counted). Four rules
//! keep them sound:
//! 1. a dry run's reads are logged at its charge's level: the nearest
//!    commit run, which a change of them re-runs;
//! 2. each node a dry run measured gets a `dry_used` bit, and a Measure
//!    mark on it walks up, clearing the bits and marking each parent, so
//!    a mount, an unmount or a climb inside a queried subtree reaches the
//!    caller;
//! 3. the spare holds a dry result for the outermost run and the charge
//!    that asked: a repeat there answers, a later run asks again;
//! 4. a query at the child's committed constraints is answered by the
//!    committed entry, which is stamped; if the same run then commits the
//!    child under other constraints, or unmeasures it, the query is run
//!    for real first, under the committed ones.
//!
//! Nested runs take the calling thread's stack, so a thread that lays out
//! needs a stack sized for [`MAX_NESTING`] levels (F-169); a dry run is one
//! level, like a run.

use super::cx::{Log, MeasureCx, Queue, Rd};
use super::edges::Edges;
use super::memo::Memos;
use super::state::States;
use super::text::WindowText;
use super::{BUILDS_PER_FRAME, Body, Built, MAX_ROUNDS, MEASURE, Tree};
use crate::cells::Rows;

#[cfg(feature = "mutants")]
use crate::layout::snap_size;
use crate::layout::{BoxProps, Constraints, ParentData, ShrinkItem, Size, fit, snap};
use crate::node::{LaneBits, NodeId, NodeTable};
use crate::visits::Visits;

/// Runs nest at most this deep, on the stack of the thread that lays out:
/// a level is a few native frames, measured at about 0.7 KB in a release
/// build and 2.4 KB in a dev build, so the cap takes about 0.7 MB and
/// 2.5 MB. A thread spawned with Rust's default 2 MB stack would overflow
/// in a dev build before the cap's panic, so every thread KUI spawns to
/// lay out is given an explicit 8 MB stack from a named constant (F-169).
pub(crate) const MAX_NESTING: usize = 1024;

/// Whether layout mutant `$mutant` is planted in `$layout`: never without
/// the `mutants` feature.
macro_rules! planted {
    ($layout:expr, $mutant:ident) => {{
        #[cfg(feature = "mutants")]
        let planted = $layout.planted(LayoutMutant::$mutant);
        #[cfg(not(feature = "mutants"))]
        let planted = {
            let _ = &$layout;
            false
        };
        planted
    }};
}

/// A planted layout bug, for the incremental oracle's tests
/// ([`super::Phases::plant_layout`]).
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMutant {
    /// The commit before last is kept as a spare, and a commit under its
    /// constraints hits it, though the subtree was laid out since under
    /// others (F-9).
    CommitHitsPrevious,
    /// A clean committed child hits under any constraints.
    HitIgnoresConstraints,
    /// A size change does not mark the parent's Measure.
    NoClimb,
    /// A mount marks neither the parent's Measure nor its Place.
    NoParentMark,
    /// New parent data marks neither the parent's Measure nor its Place.
    NoDataMark,
    /// An unchanged size marks the parent's Measure too.
    CutoffNeverStops,
    /// No commit hits.
    NeverHits,
    /// A commit under the spare's constraints hits the spare, whatever
    /// run and charge it holds a dry answer for.
    CommitHitsSpare,
    /// A dry run's reads go to a log of their own, which nothing commits.
    DryReadNotCharged,
    /// A dry hit is never run for real, when its child is committed under
    /// other constraints or unmeasured.
    DryHitNeverLate,
    /// A Measure mark on a node a dry run measured walks no further.
    NoDryWalk,
    /// The spare answers a query of its constraints in any run, for any
    /// charge.
    SpareOutlivesRun,
    /// New constraints of a node whose Build read them list no Build.
    NoSecondRound,
    /// Text measured at another pixel width runs no Paint at an unchanged
    /// size (F-211c).
    NoTextRepaint,
    /// Measure's text is shaped with no width (F-211c).
    TextIgnoresWidth,
    /// The Measure runner ignores node-level `BoxProps` (`F-427`).
    BoxIgnored,
    /// Changing a node's `BoxProps` marks nothing (`F-427`).
    BoxNoMark,
    /// A cache hit on a boxed node returns a wrongly clamped size (`F-427`).
    BoxOnHit,
    /// `measure::run` compares outer constraints instead of inner constraints
    /// for `reads_constraints` and text repaint (`F-427`).
    BoxKeepsOuterCompare,
}

/// High bit of [`BoxStore::index`]: a box was removed since the node's last
/// commit run while that commit ran under other inner constraints (kept
/// across a re-add), forcing both the `reads_constraints` Build request and
/// text repaint compares true on that one run.
pub(crate) const BOX_REBOX: u32 = 1 << 31;
/// Low 31 bits of [`BoxStore::index`]: `0` = no box; `1..` = 1-based slot
/// index into [`BoxStore::slots`].
pub(crate) const BOX_SLOT_MASK: u32 = !BOX_REBOX;

/// One live slab entry for a node carrying [`BoxProps`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct BoxSlot {
    /// Sanitized (NaN-free) box props.
    pub(crate) props: BoxProps,
    /// Inner constraints of the node's last commit (`None` before its first
    /// commit or once unmeasured).
    pub(crate) inner: Option<Constraints>,
}

/// Cold per-window storage for node-level [`BoxProps`]: a per-node index
/// column (`0` = no box and no rebox) plus a free-list slab of [`BoxSlot`]s.
/// Boxed on `Tree` so `size_of::<Phases>()` stays pinned.
#[derive(Debug, Default)]
pub(crate) struct BoxStore {
    /// Per-node slot index (`0` = none) OR'd with [`BOX_REBOX`].
    pub(crate) index: Vec<u32>,
    /// Live and recycled slab slots (addressed 1-based by `index & BOX_SLOT_MASK`).
    pub(crate) slots: Vec<BoxSlot>,
    /// Recycled 1-based slot indices.
    pub(crate) free: Vec<u32>,
    /// Count of mounted nodes whose `index[i] != 0` (either carrying a box or
    /// carrying `BOX_REBOX`). When `0`, Measure skips every box check in one
    /// branch (`Nest::boxes == None`).
    pub(crate) active_or_rebox: u32,
    /// [`LayoutMutant::BoxNoMark`] is planted.
    #[cfg(feature = "mutants")]
    pub(crate) no_box_mark: bool,
}

impl BoxStore {
    pub(crate) fn with_capacity(nodes: usize) -> Self {
        Self {
            index: Vec::with_capacity(nodes),
            slots: Vec::new(),
            free: Vec::new(),
            active_or_rebox: 0,
            #[cfg(feature = "mutants")]
            no_box_mark: false,
        }
    }

    /// True when no node carries a box or a pending `BOX_REBOX` bit.
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.active_or_rebox == 0
    }

    /// Ensure `index` covers `idx` and reset it to `0` at mount.
    #[inline]
    pub(crate) fn on_mount(&mut self, idx: usize) {
        if self.index.len() <= idx {
            self.index.resize(idx + 1, 0);
        }
        debug_assert_eq!(
            self.index[idx], 0,
            "unmounted node slot {idx} still held a live box or rebox entry"
        );
        self.index[idx] = 0;
    }

    /// Recycle any slab entry held by unmounted node `idx`.
    #[inline]
    pub(crate) fn release(&mut self, idx: usize) {
        if let Some(entry) = self.index.get_mut(idx) {
            let old = *entry;
            if old != 0 {
                *entry = 0;
                debug_assert!(self.active_or_rebox > 0);
                self.active_or_rebox -= 1;
                let slot = old & BOX_SLOT_MASK;
                if slot != 0 {
                    self.free.push(slot);
                }
            }
        }
    }

    /// Stored `BoxProps` for `idx` (`BoxProps::NONE` when unboxed).
    #[inline]
    pub(crate) fn props(&self, idx: usize) -> BoxProps {
        let slot = self.index.get(idx).copied().unwrap_or(0) & BOX_SLOT_MASK;
        if slot == 0 {
            BoxProps::NONE
        } else {
            self.slots[(slot - 1) as usize].props
        }
    }

    /// Inner constraints of `idx`'s last commit given its outer `committed`
    /// constraints (`None` when uncommitted).
    #[inline]
    pub(crate) fn committed_inner(
        &self,
        idx: usize,
        committed: Option<Constraints>,
    ) -> Option<Constraints> {
        let outer = committed?;
        let slot = self.index.get(idx).copied().unwrap_or(0) & BOX_SLOT_MASK;
        if slot == 0 {
            Some(outer)
        } else {
            self.slots[(slot - 1) as usize].inner.or(Some(outer))
        }
    }

    /// Allocate a 1-based slab slot (reusing `free` first) initialized with
    /// `props` and `inner`.
    pub(crate) fn alloc(&mut self, props: BoxProps, inner: Option<Constraints>) -> u32 {
        let slot_val = BoxSlot { props, inner };
        if let Some(slot) = self.free.pop() {
            self.slots[(slot - 1) as usize] = slot_val;
            slot
        } else {
            self.slots.push(slot_val);
            // Every slot can come back to `free` at once (an unmount frame),
            // so `free` grows here, beside `slots`, never in `release`.
            if self.free.capacity() < self.slots.capacity() {
                self.free
                    .reserve_exact(self.slots.capacity() - self.free.len());
            }
            let slot = u32::try_from(self.slots.len()).expect("fewer than 2^31 boxed nodes");
            debug_assert!(
                slot & BOX_REBOX == 0,
                "box slab overflowed 31-bit slot index"
            );
            slot
        }
    }
}

/// Apply node `raw_box`'s [`BoxProps`] to `c` on the grid of `scale`. Out of
/// line and cold so unboxed nodes pay a single `u32 == 0` test in `run`.
#[cold]
#[inline(never)]
fn boxed_inner(
    boxes: &BoxStore,
    raw_box: u32,
    c: Constraints,
    scale: f32,
    visits: Option<&mut Visits>,
) -> Constraints {
    let slot = raw_box & BOX_SLOT_MASK;
    if slot == 0 {
        return c;
    }
    let props = boxes.slots[(slot - 1) as usize].props;
    let inner = props.within(c).snap(scale);
    debug_assert!(
        inner.is_valid(),
        "boxed inner constraints invalid: {inner:?}"
    );
    #[cfg(debug_assertions)]
    if let Some(visits) = visits
        && props.overridden_by_tight(c)
    {
        visits.overridden_box();
    }
    #[cfg(not(debug_assertions))]
    let _ = visits;
    inner
}

/// Record `inner` on node `i`'s slab slot, clear [`BOX_REBOX`], and return
/// `(prev_inner, reboxed)`. Out of line and cold.
#[cold]
#[inline(never)]
fn commit_box_inner(
    boxes: &mut BoxStore,
    i: usize,
    raw_box: u32,
    inner: Constraints,
) -> (Option<Constraints>, bool) {
    let slot = raw_box & BOX_SLOT_MASK;
    let reboxed = (raw_box & BOX_REBOX) != 0;
    boxes.index[i] = slot;
    if slot == 0 {
        if raw_box != 0 {
            debug_assert!(boxes.active_or_rebox > 0);
            boxes.active_or_rebox -= 1;
        }
        (None, reboxed)
    } else {
        let prev = boxes.slots[(slot - 1) as usize].inner.replace(inner);
        (prev, reboxed)
    }
}

/// Clear stored `inner` and [`BOX_REBOX`] when a boxed node is unmeasured.
#[cold]
#[inline(never)]
fn unmeasure_box(boxes: &mut BoxStore, i: usize, raw_box: u32) {
    let slot = raw_box & BOX_SLOT_MASK;
    boxes.index[i] = slot;
    if slot == 0 {
        if raw_box != 0 {
            debug_assert!(boxes.active_or_rebox > 0);
            boxes.active_or_rebox -= 1;
        }
    } else {
        boxes.slots[(slot - 1) as usize].inner = None;
    }
}

/// Sentinel stored in [`Entry::baseline`] and [`Touched::baseline`] when a
/// node declared no baseline, holding [`Entry`] at 48 bytes alongside an
/// 8-byte [`ParentData`]. Always compared with [`baseline_changed`] (`to_bits`).
pub(crate) const NO_BASELINE: f32 = f32::NAN;

/// Decode a stored baseline (`NO_BASELINE` -> `None`, finite value -> `Some`).
#[inline]
pub(crate) const fn decode_baseline(raw: f32) -> Option<f32> {
    if raw.is_nan() { None } else { Some(raw) }
}

/// Encode an optional finite baseline (`None` -> [`NO_BASELINE`]), normalizing
/// `-0.0` to `+0.0` so bit comparison treats equal zero baselines identically.
#[inline]
pub(crate) fn encode_baseline(baseline: Option<f32>) -> f32 {
    match baseline {
        Some(y) if y.is_finite() => {
            if y == 0.0 {
                0.0
            } else {
                y
            }
        }
        _ => NO_BASELINE,
    }
}

/// Whether two encoded baselines differ, compared by bits so
/// `NO_BASELINE` equals `NO_BASELINE`.
#[inline]
pub(crate) const fn baseline_changed(a: f32, b: f32) -> bool {
    a.to_bits() != b.to_bits()
}

/// A node's layout entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry {
    /// The constraints of its last commit, under which its subtree was
    /// committed: `None` before its first commit, and once unmeasured. Its
    /// size is its rect's.
    pub(crate) committed: Option<Constraints>,
    /// The outermost run that last committed it: a second commit in one
    /// run panics.
    pub(crate) run: u32,
    /// The frame it was last touched in: its state at that frame's start
    /// is in [`Layout::touched`].
    pub(crate) touched: u32,
    /// The frame it last moved in: [`Layout::moved`] holds it once.
    pub(crate) moved: u32,
    /// What it tells its parent's layout (8 bytes: flex, fit, self-alignment,
    /// shrink, grid spans and flags).
    pub(crate) data: ParentData,
    /// Its first baseline from its top, on the grid, as its last commit
    /// declared it ([`MeasureCx::set_baseline`]), or [`NO_BASELINE`] (`f32::NAN`)
    /// when none: a declared output the cutoff compares via [`baseline_changed`].
    pub(crate) baseline: f32,
    /// Its Build read its constraints since it last built
    /// ([`super::BuildCx::constraints`]): new ones list its Build (F-132).
    pub(crate) reads_constraints: bool,
    /// Its last run measured text at another pixel width than the commit
    /// before: its shape's lines can change at an unchanged size, so its
    /// Paint runs (taken at the frame's end of Measure).
    pub(crate) repaint: bool,
    /// It or a node below it declared a segment
    /// ([`crate::node::NodeFlags::PAINTS`]), so a move of it re-records or
    /// re-places something: only then is the move listed for Paint
    /// ([`Layout::paint_moved`]). Set at mount up the ancestors and never
    /// cleared: an unmount leaves it, which costs only a walk that finds
    /// nothing.
    pub(crate) paints: bool,
    /// Its body's [`super::Body::init`] is owed: it runs once, at the
    /// node's first Build, which reads this byte on the line it already
    /// writes ([`crate::node::MountSpec::init`]).
    pub(crate) init_owed: bool,
    /// The commit before last ([`LayoutMutant::CommitHitsPrevious`]).
    #[cfg(feature = "mutants")]
    pub(crate) previous: Option<(Constraints, Size)>,
}

// The entries a commit sweeps: what a Measure that asks for its Build
// keeps out of them (its stamp and ask are in `Dry`).
#[cfg(not(feature = "mutants"))]
const _: () = assert!(size_of::<Entry>() == 48);

impl Entry {
    /// Never committed.
    pub(crate) const NONE: Self = Self {
        committed: None,
        run: 0,
        touched: 0,
        moved: 0,
        data: ParentData::NONE,
        baseline: NO_BASELINE,
        reads_constraints: false,
        repaint: false,
        paints: false,
        init_owed: false,
        #[cfg(feature = "mutants")]
        previous: None,
    };
}

/// The commit run a dry run's reads are charged to: its node, and the log
/// level its reads are recorded at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Charge {
    pub(crate) node: NodeId,
    pub(crate) level: usize,
}

/// A dry answer, kept for the outermost run and the charge that asked
/// (rule 3).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spare {
    c: Constraints,
    size: Size,
    baseline: Option<f32>,
    run: u32,
    charge: u32,
}

/// What a node's [`MeasureCx::request_build`] got, listed in
/// [`Layout::requests`] once: in a round when granted, in the frame when
/// refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Ask {
    /// No ask is listed.
    #[default]
    None,
    /// Granted in this round: its Build runs in the next round, and its
    /// Measure after it.
    Granted,
    /// Refused in this round: its Measure runs next frame instead.
    Refused,
    /// Refused in an earlier round of this frame, its Measure deferred:
    /// every later ask in the frame is refused too (it built twice, or no
    /// round follows) and lists nothing.
    Retried,
}

/// A node's layout state off the commit path, apart from its entry: its
/// dry-query state (only dry queries read it: the spare, and the stamp of
/// a dry query its committed entry answered, rule 4), and the Build stamp
/// and ask that only Build and [`MeasureCx::request_build`] read. Kept
/// out of [`Entry`], so the entries a commit sweeps stay as small, and in
/// 64 bytes, as before the stamp and the ask moved in.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Dry {
    spare: Option<Spare>,
    /// The run a dry query was answered by the committed entry in, and
    /// that query's charge, its level in 16 bits ([`MAX_NESTING`] fits).
    hit: Option<(u32, NodeId, u16)>,
    /// When it last built, the stamp Build enters a node by, and its ask.
    pub(crate) built: Built,
}

// A release build's layout; a debug `NodeId` carries a tag.
#[cfg(all(not(debug_assertions), not(feature = "mutants")))]
const _: () = assert!(size_of::<Dry>() == 64);

const _: () = assert!(MAX_NESTING <= u16::MAX as usize);

impl Dry {
    /// Forget the runs' stamps (their count wrapped), keeping the Build
    /// stamp and the ask, which count frames and rounds.
    pub(crate) fn forget_runs(&mut self) {
        self.spare = None;
        self.hit = None;
    }
}

/// A node's state at the frame's start: its size (`None`: uncommitted)
/// and encoded baseline ([`NO_BASELINE`] when none).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Touched {
    pub(crate) node: NodeId,
    pub(crate) size: Option<Size>,
    pub(crate) baseline: f32,
}

/// A read list waiting for the outermost run to return.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deferred {
    pub(crate) node: NodeId,
    pub(crate) keep: u32,
    pub(crate) start: u32,
    pub(crate) len: u32,
}

/// Buffers the Measure lane keeps across frames ([`Layout::scratch`]).
#[derive(Debug, Default)]
pub(crate) struct Scratch {
    /// The bytes [`MeasureCx::text_args`] formats into: kept, so a label
    /// grows it once.
    pub(crate) text: String,
    /// `Flex`'s shrink spill buffers, for a row with more shrinkable
    /// children than its inline array holds: a run takes one
    /// ([`MeasureCx::take_shrink_spill`]) and gives it back, so a row nested
    /// in another's dry query takes a second, and each allocates only until
    /// it has grown to the widest row that takes it.
    pub(crate) shrink: Vec<Vec<ShrinkItem>>,
    /// What sleeping nodes whose Build read their constraints were last
    /// committed under ([`super::sleep`]).
    pub(crate) kept: super::sleep::Kept,
}

/// The window's layout state beside its tree.
#[derive(Debug)]
pub(crate) struct Layout {
    /// Every root's constraints: tight to the viewport's logical size.
    pub(crate) root: Constraints,
    /// Device pixels per logical unit.
    pub(crate) scale: f32,
    /// The scale changed: the next Measure pass misses every hit.
    pub(crate) rescale: bool,
    /// This Measure pass misses every hit.
    pub(crate) all_miss: bool,
    /// The outermost run's number (0: never).
    pub(crate) run: u32,
    /// The frame's number.
    pub(crate) frame: u32,
    /// A scale change made this frame's first Measure pass miss every
    /// hit: every node measured counts as resized.
    pub(crate) rescaled: bool,
    /// This frame's nodes whose entry a run or an unmeasure touched, each
    /// once, with its state at the frame's start.
    pub(crate) touched: Vec<Touched>,
    /// This frame's nodes whose size changed ([`super::Phases::resized`]).
    pub(crate) resized: Vec<NodeId>,
    /// One of them was committed at the frame's start and is not at its
    /// end: a hide, which can hide a one-shot (F-621).
    pub(crate) hides: bool,
    /// One of them was not committed at the frame's start and is at its
    /// end: a show or a first layout, which can show a hidden one-shot
    /// (F-621).
    pub(crate) shows: bool,
    /// This frame's nodes whose offset changed ([`super::Phases::moved`]).
    pub(crate) moved: Vec<NodeId>,
    /// The ones of them that paint or hold a node that paints
    /// ([`Entry::paints`]): the moves Paint walks.
    pub(crate) paint_moved: Vec<NodeId>,
    /// Read lists the current outermost run's nested runs left.
    pub(crate) commits: Vec<Deferred>,
    /// Their tails, back to back.
    pub(crate) tails: Vec<u32>,
    /// Nodes whose Build read their constraints and that were committed
    /// under new ones, and nodes whose Measure asked for their Build
    /// ([`MeasureCx::request_build`], once a round, its answer in
    /// [`Built::ask`]): the next round's Builds (F-132), but for the refused
    /// asks, whose Measures run next frame. Reserved with the window
    /// ([`deferred`], F-742); a frame with more grows it until they fit,
    /// and it keeps that room.
    pub(crate) requests: Vec<NodeId>,
    /// The frame's layout round, from 1 (F-132).
    pub(crate) round: u8,
    /// The last run that asked a dry query (0: none): only in it may a
    /// commit owe a late run (rule 4), checked on a commit's miss path.
    pub(crate) asked: u32,
    /// A clean node's committed size may be stale in this frame, so a late
    /// run may answer otherwise than its entry did: a Measure mark was
    /// deferred to the next frame (a Measure reader of a write applied at
    /// or after Measure's boundary, with strict phase writes off), or a
    /// Measure's ask for its Build was granted (its size stands until that
    /// Build's Measure, and a dry run, whose ask is refused, may measure
    /// otherwise).
    pub(crate) stale_sizes: bool,
    /// A Measure hid a node that had a layout (a parent's run did not
    /// measure a committed child), or the focus went to a node with no
    /// layout, since the input last checked: the hover re-test after the
    /// frame ends the press, capture and wheel sequence on a hidden node
    /// and moves a hidden focus ([`super::Phases::rehover`]). It stays set
    /// across frames until that re-test runs, and the re-test sets it again
    /// while the focus still has no layout.
    pub(crate) hid: bool,
    /// Buffers Measure keeps across frames, boxed so `size_of::<Phases>()`
    /// stays pinned.
    pub(crate) scratch: Box<Scratch>,
    /// Text verb calls in a window with no text engine
    /// ([`super::Phases::textless_measures`]).
    pub(crate) textless: u64,
    /// The last overflow counted ([`super::Phases::last_overflow`]).
    #[cfg(any(test, feature = "counters"))]
    pub(crate) last_overflow: Option<crate::visits::Overflow>,
    #[cfg(feature = "mutants")]
    pub(crate) mutant: Option<LayoutMutant>,
}

/// The most deferred read lists ([`Layout::commits`]) and Build requests
/// ([`Layout::requests`]) a window reserves room for, whatever its node
/// count. A resize fills the touched, resized and moved lists, but only a
/// frame whose runs change many nodes' reads, or rebuild many nodes that
/// read their constraints (a tier crossing), fills these, and a first
/// layout, whose every reading node defers its first list (a frame that
/// mounts, which allocates anyway). At the cap the deferred lists take
/// 20 KiB (a [`Deferred`] is 20 bytes, 24 in a debug build, whose ids
/// carry a tag) and the requests 8 KiB (12 KiB debug). A frame that lists
/// more grows them until they fit, and they keep that room.
const DEFERRED: usize = 1_024;

/// The reads a deferred list's tail is reserved for: [`Layout::tails`]
/// holds each list's reads back to back, so the node count does not bound
/// it. At the cap that is 4,096 reads, 16 KiB.
const DEFERRED_READS: usize = 4;

/// The deferred lists and Build requests a window of `nodes` nodes
/// reserves room for: one a node, up to [`DEFERRED`].
pub(crate) fn deferred(nodes: usize) -> usize {
    nodes.min(DEFERRED)
}

// The sizes the room's docs give: an id is 8 bytes, 12 in a debug build.
const _: () = {
    let id = if cfg!(debug_assertions) { 12 } else { 8 };
    assert!(size_of::<Touched>() == id + 16);
    assert!(size_of::<Deferred>() == id + 12);
};

impl Layout {
    /// A window's layout state, its frame lists reserved for `nodes`
    /// nodes, so a window whose first layouts were small does not grow
    /// them on its first big resize or crossing (F-742). The touched,
    /// resized and moved lists (and the moves Paint walks) hold each node
    /// at most once a frame, so they get room for the window's declared
    /// nodes (`Config::nodes`, room, not a limit), as the walk does: 48
    /// bytes a node (a [`Touched`] is 24, each id 8; 64 in a debug build),
    /// Room for `kept` table slots and `shown` awake nodes. `touched` and
    /// `resized` receive both the outgoing (hidden) and incoming (shown)
    /// pages in a single switch frame, so they reserve `(2 * shown).min(kept)`
    /// (zero mid-switch allocation while scaling with the active page, not
    /// total pages). The deferred read lists and their tails, and the Build
    /// requests, get [`deferred`]'s room. Nothing is written until a frame
    /// lists it.
    pub(crate) fn new(kept: usize, shown: usize) -> Self {
        let deferred = deferred(shown);
        let switch = shown.saturating_mul(2).min(kept);
        Self {
            root: Constraints::tight(Size::ZERO),
            scale: 1.0,
            rescale: false,
            all_miss: false,
            rescaled: false,
            run: 0,
            frame: 0,
            touched: Vec::with_capacity(switch),
            resized: Vec::with_capacity(switch),
            hides: false,
            shows: false,
            moved: Vec::with_capacity(shown),
            paint_moved: Vec::with_capacity(shown),
            commits: Vec::with_capacity(deferred),
            tails: Vec::with_capacity(deferred * DEFERRED_READS),
            requests: Vec::with_capacity(deferred),
            round: 1,
            asked: 0,
            stale_sizes: false,
            hid: false,
            scratch: Box::default(),
            textless: 0,
            #[cfg(any(test, feature = "counters"))]
            last_overflow: None,
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// Room for `awake` nodes (and `(2 * awake).min(slots)` for `touched` and
    /// `resized`, which hold both hidden and shown pages during a switch) at
    /// the end of a frame that mounted or grew awake high-water (F-746): a
    /// window grows them in that frame, not in its first resize or crossing.
    /// A reserve that grows a list doubles it.
    pub(crate) fn fit(&mut self, slots: usize, awake: usize) {
        use super::reserve_to;
        let switch = awake.saturating_mul(2).min(slots);
        reserve_to(&mut self.touched, switch);
        reserve_to(&mut self.resized, switch);
        reserve_to(&mut self.moved, awake);
        reserve_to(&mut self.paint_moved, awake);
        let deferred = deferred(awake);
        reserve_to(&mut self.commits, deferred);
        reserve_to(&mut self.tails, deferred * DEFERRED_READS);
        reserve_to(&mut self.requests, deferred);
    }

    /// Whether `mutant` is planted.
    #[cfg(feature = "mutants")]
    pub(crate) fn planted(&self, mutant: LayoutMutant) -> bool {
        self.mutant == Some(mutant)
    }

    /// Note `node`'s state at the frame's start, once a frame.
    fn touch(&mut self, entries: &mut [Entry], rects: &[[f32; 4]], node: NodeId) {
        let i = node.index() as usize;
        if entries[i].touched != self.frame {
            entries[i].touched = self.frame;
            self.touched.push(Touched {
                node,
                size: entries[i].committed.map(|_| rect_size(&rects[i])),
                baseline: entries[i].baseline,
            });
        }
    }

    fn defer(&mut self, node: NodeId, keep: u32, tail: &[u32]) {
        let start = u32::try_from(self.tails.len()).expect("fewer than 2^32 deferred reads");
        self.tails.extend_from_slice(tail);
        self.commits.push(Deferred {
            node,
            keep,
            start,
            len: tail.len() as u32,
        });
    }
}

/// A rect's size.
pub(crate) const fn rect_size(rect: &[f32; 4]) -> Size {
    Size::new(rect[2], rect[3])
}

/// What a Measure run borrows: the window shared, and the layout columns
/// and counts mutably. Its level is the log level the runs it makes use.
pub(crate) struct Nest<'a> {
    pub(crate) rows: &'a Rows,
    pub(crate) states: &'a States,
    pub(crate) memos: &'a Memos,
    pub(crate) edges: &'a Edges,
    pub(crate) table: &'a NodeTable,
    pub(crate) bodies: &'a [Option<Box<dyn Body>>],
    pub(crate) levels: &'a [Log],
    pub(crate) rects: &'a mut [[f32; 4]],
    pub(crate) entries: &'a mut [Entry],
    pub(crate) dry: &'a mut [Dry],
    pub(crate) dry_used: &'a mut [bool],
    pub(crate) boxes: Option<&'a mut BoxStore>,
    pub(crate) layout: &'a mut Layout,
    pub(crate) visits: &'a mut Visits,
    /// The window's text engine and per-node handle cache, for the text verbs
    /// (`None`: no [`super::Config::text`]).
    pub(crate) text: Option<&'a mut WindowText>,
    pub(crate) level: usize,
}

impl Nest<'_> {
    /// The borrow a run's own children are committed through: one level
    /// deeper.
    pub(crate) fn deeper(&mut self) -> Nest<'_> {
        Nest {
            rows: self.rows,
            states: self.states,
            memos: self.memos,
            edges: self.edges,
            table: self.table,
            bodies: self.bodies,
            levels: self.levels,
            rects: self.rects,
            entries: self.entries,
            dry: self.dry,
            dry_used: self.dry_used,
            boxes: self.boxes.as_deref_mut(),
            layout: self.layout,
            visits: self.visits,
            text: self.text.as_deref_mut(),
            level: self.level + 1,
        }
    }

    /// Whether `child`'s committed entry may answer: no pass-wide miss,
    /// its Measure bit clear, and committed.
    fn eligible(&self, child: NodeId) -> bool {
        if self.layout.all_miss || planted!(self.layout, NeverHits) {
            return false;
        }
        let measure = LaneBits::from_bits(1 << MEASURE);
        let clean = self
            .table
            .node(child)
            .is_some_and(|node| !node.lanes().contains(measure));
        clean && self.entries[child.index() as usize].committed.is_some()
    }

    /// Whether `child`'s committed entry answers under `c`: it may, and
    /// `c` is its committed constraints.
    fn answers(&self, child: NodeId, c: Constraints) -> bool {
        self.eligible(child) && self.entries[child.index() as usize].committed == Some(c)
    }

    /// The committed size, when `child`'s entry answers a commit under
    /// `c`: its Measure bit is clear (`clean`, read by the caller) and `c`
    /// is its committed constraints. Always inline (measured: a call here
    /// costs the layout workloads about 3 %).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn hit(&mut self, child: NodeId, c: Constraints, clean: bool) -> Option<Size> {
        if !clean || self.layout.all_miss || planted!(self.layout, NeverHits) {
            return None;
        }
        let i = child.index() as usize;
        let committed = self.entries[i].committed?;
        if committed == c || planted!(self.layout, HitIgnoresConstraints) {
            #[cfg(feature = "mutants")]
            if self.layout.planted(LayoutMutant::BoxOnHit) {
                return Some(self.mutant_box_on_hit(i, committed));
            }
            return Some(rect_size(&self.rects[i]));
        }
        self.mutant_hit(i, c)
    }

    /// [`LayoutMutant::BoxOnHit`]: on a cache hit of a boxed node, wrongly
    /// clamp against the raw box bounds (ignoring parent constraints) or
    /// inner minimum instead of returning the committed rect size untouched.
    #[cfg(feature = "mutants")]
    fn mutant_box_on_hit(&self, i: usize, committed: Constraints) -> Size {
        let size = rect_size(&self.rects[i]);
        let Some(boxes) = self.boxes.as_deref() else {
            return size;
        };
        let slot = boxes.index[i] & BOX_SLOT_MASK;
        if slot == 0 {
            return size;
        }
        let slot_ref = boxes.slots[(slot - 1) as usize];
        let p = slot_ref.props;
        let raw_clamped = snap_size(
            Size::new(
                size.width.max(p.min.width).min(p.max.width),
                size.height.max(p.min.height).min(p.max.height),
            ),
            self.layout.scale,
        );
        if raw_clamped != size {
            raw_clamped
        } else {
            let inner = slot_ref.inner.unwrap_or(committed);
            if inner.min != size {
                inner.min
            } else {
                Size::new(size.width + 1.0 / self.layout.scale, size.height)
            }
        }
    }

    /// [`LayoutMutant::CommitHitsPrevious`]: the commit before last
    /// answers a commit under its constraints, and takes the committed
    /// entry's place. [`LayoutMutant::CommitHitsSpare`]: so does the
    /// spare.
    #[cfg(feature = "mutants")]
    fn mutant_hit(&mut self, i: usize, c: Constraints) -> Option<Size> {
        let entry = &mut self.entries[i];
        let found = if self.layout.planted(LayoutMutant::CommitHitsPrevious) {
            entry.previous.filter(|(previous, _)| *previous == c)
        } else if self.layout.planted(LayoutMutant::CommitHitsSpare) {
            self.dry[i]
                .spare
                .filter(|spare| spare.c == c)
                .map(|spare| (spare.c, spare.size))
        } else {
            None
        };
        let (c, size) = found?;
        entry.previous = entry.committed.map(|c| (c, rect_size(&self.rects[i])));
        entry.committed = Some(c);
        self.rects[i][2] = size.width;
        self.rects[i][3] = size.height;
        Some(size)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unnecessary_wraps, clippy::unused_self)]
    const fn mutant_hit(&self, _i: usize, _c: Constraints) -> Option<Size> {
        None
    }

    /// Keep the commit being replaced as the previous one
    /// ([`LayoutMutant::CommitHitsPrevious`]).
    #[cfg(feature = "mutants")]
    fn keep_previous(&mut self, i: usize) {
        if self.layout.planted(LayoutMutant::CommitHitsPrevious) {
            let entry = &mut self.entries[i];
            entry.previous = entry.committed.map(|c| (c, rect_size(&self.rects[i])));
        }
    }

    #[cfg(not(feature = "mutants"))]
    const fn keep_previous(&self, _i: usize) {}

    /// Keep what `node`, which sleeps and whose Build read its constraints,
    /// is committed under, as it loses that ([`super::sleep::Kept`]).
    #[cold]
    #[inline(never)]
    fn keep_constraints(&mut self, node: NodeId) {
        let i = node.index() as usize;
        let outer = self.entries[i].committed;
        let inner = match self.boxes.as_deref() {
            Some(boxes) => boxes.committed_inner(i, outer),
            None => outer,
        };
        if let Some(c) = inner {
            self.layout.scratch.kept.keep(self.table, node, c);
        }
    }
}

/// Commit `child` under `c` (on the grid) in its parent's run: its
/// committed size when its entry answers (`clean`: its Measure bit is
/// clear), a run otherwise. Before a run,
/// in a run that asked a dry query, a dry hit of this run is run for real
/// first when `c` is not its constraints (rule 4): a hit needs no check,
/// since its constraints are the committed ones.
///
/// # Panics
///
/// When this outermost run committed `child` already: a parent measures
/// each child once a run.
// Always inline (measured: a call here costs the layout workloads about
// 3 %): a commit makes no call it did not make before dry queries.
#[allow(clippy::inline_always)]
#[inline(always)]
pub(crate) fn commit(
    nest: &mut Nest<'_>,
    queue: &mut Queue,
    child: NodeId,
    c: Constraints,
    clean: bool,
) -> Size {
    let i = child.index() as usize;
    let run = nest.layout.run;
    assert!(
        nest.entries[i].run != run,
        "{child:?} was measured twice in one run of its parent: a parent measures each child \
         once a run, since a second commit could truncate the first one's reads"
    );
    nest.entries[i].run = run;
    if let Some(size) = nest.hit(child, c, clean) {
        nest.visits.layout_hit();
        return size;
    }
    miss(nest, queue, child, c)
}

/// A commit's miss: [`run`], after rule 4's late run when this run asked a
/// dry query. One call, as a miss made before dry queries, so a hit's path
/// keeps no more registers.
#[inline(never)]
fn miss(nest: &mut Nest<'_>, queue: &mut Queue, child: NodeId, c: Constraints) -> Size {
    if nest.layout.asked == nest.layout.run {
        late(nest, queue, child, Some(c));
    }
    run(nest, queue, child, c)
}

/// Answer a dry query of `child` under `c` (on the grid) for `charge`:
/// the committed entry at its own constraints, stamped (rule 4), unless a
/// dry hit of this run is another charge's; the spare, when this run and
/// charge left it under `c` (rule 3); otherwise a dry run, kept as the
/// spare. Returns the size and baseline.
pub(crate) fn query(
    nest: &mut Nest<'_>,
    queue: &mut Queue,
    charge: Charge,
    child: NodeId,
    c: Constraints,
) -> (Size, Option<f32>) {
    let i = child.index() as usize;
    let run = nest.layout.run;
    nest.layout.asked = run;
    let other = nest.dry[i]
        .hit
        .is_some_and(|(at, by, _)| at == run && by != charge.node);
    if !other && nest.answers(child, c) {
        nest.dry[i].hit = Some((run, charge.node, charge.level as u16));
        nest.visits.layout_hit();
        return (
            rect_size(&nest.rects[i]),
            decode_baseline(nest.entries[i].baseline),
        );
    }
    let outlives = planted!(nest.layout, SpareOutlivesRun);
    if let Some(spare) = nest.dry[i].spare
        && spare.c == c
        && (outlives || (spare.run == run && spare.charge == charge.node.index()))
    {
        nest.visits.layout_hit();
        return (spare.size, spare.baseline);
    }
    let (size, baseline) = dry_run(nest, queue, charge, child, c);
    nest.dry[i].spare = Some(Spare {
        c,
        size,
        baseline,
        run,
        charge: charge.node.index(),
    });
    (size, baseline)
}

/// Rule 4's late run: when `node`'s committed entry answered a dry query
/// in this run and is about to be committed under other constraints (or,
/// with `None`, unmeasured), run that query for real under the committed
/// constraints first, charged as it was. Its size is the one answered,
/// unless a size may be stale this frame ([`Layout::stale_sizes`]: an entry
/// re-measured later, next frame through rule 2's walk or in a later
/// round). Out of line: a commit's path stays as
/// short as before dry queries.
#[cold]
#[inline(never)]
fn late(nest: &mut Nest<'_>, queue: &mut Queue, node: NodeId, c: Option<Constraints>) {
    let i = node.index() as usize;
    let Some((run, by, level)) = nest.dry[i].hit else {
        return;
    };
    let charge = Charge {
        node: by,
        level: usize::from(level),
    };
    let Some(committed) = nest.entries[i].committed else {
        return;
    };
    if run != nest.layout.run || c == Some(committed) {
        return;
    }
    nest.dry[i].hit = None;
    if planted!(nest.layout, DryHitNeverLate) {
        return;
    }
    let (size, _) = dry_run(nest, queue, charge, node, committed);
    debug_assert!(
        nest.layout.stale_sizes || size == rect_size(&nest.rects[i]),
        "{node:?}'s late dry run under {committed:?} gave {size:?}, but its entry answered {:?}",
        rect_size(&nest.rects[i])
    );
}

/// Run `node`'s measure in dry mode under `c`: its reads logged at
/// `charge`'s level (rule 1), its `dry_used` bit set (rule 2), its own
/// commits answered as queries and its queued writes dropped. Returns the
/// size, clamped and rounded, and the baseline, rounded.
///
/// # Panics
///
/// Past [`MAX_NESTING`] levels.
fn dry_run(
    nest: &mut Nest<'_>,
    queue: &mut Queue,
    charge: Charge,
    node: NodeId,
    c: Constraints,
) -> (Size, Option<f32>) {
    let level = nest.level;
    assert!(
        level < MAX_NESTING,
        "layout nests {level} runs deep at {node:?}, past the cap of {MAX_NESTING} levels: a \
         tree this deep cannot lay out"
    );
    debug_assert!(charge.level < level, "a charge is an enclosing run");
    let i = node.index() as usize;
    if let Some(boxes) = nest.boxes.as_deref()
        && (boxes.index[i] & BOX_SLOT_MASK) != 0
    {
        return dry_run_boxed(nest, queue, charge, node, c);
    }
    nest.visits.dry_run();
    nest.dry_used[i] = true;
    let (rows, states, memos, edges, levels, bodies) = (
        nest.rows,
        nest.states,
        nest.memos,
        nest.edges,
        nest.levels,
        nest.bodies,
    );
    let (log, prev) = if planted!(nest.layout, DryReadNotCharged) {
        levels[level].reset();
        (&levels[level], edges.fwd(node, MEASURE))
    } else {
        (&levels[charge.level], edges.fwd(charge.node, MEASURE))
    };
    let body = bodies[i].as_deref().expect("a mounted node has its body");
    let mut cx = MeasureCx::new(node, c, queue, nest.deeper(), Some(charge));
    let raw = body.measure(&Rd::new(rows, states, memos, prev, log, node), &mut cx);
    let baseline = cx.declared();
    debug_assert!(
        !raw.width.is_nan() && !raw.height.is_nan() && c.constrain(raw).is_finite(),
        "{node:?} measured {raw:?} under {c:?}: a size must be finite"
    );
    let scale = nest.layout.scale;
    (fit(raw, c, scale), on_grid(baseline, scale))
}

/// Out-of-line [`dry_run`] for a node carrying [`BoxProps`], keeping the common
/// unboxed path free of `inner` spills and extra branches.
#[cold]
#[inline(never)]
fn dry_run_boxed(
    nest: &mut Nest<'_>,
    queue: &mut Queue,
    charge: Charge,
    node: NodeId,
    c: Constraints,
) -> (Size, Option<f32>) {
    let level = nest.level;
    let i = node.index() as usize;
    nest.visits.dry_run();
    nest.dry_used[i] = true;
    let (rows, states, memos, edges, levels, bodies) = (
        nest.rows,
        nest.states,
        nest.memos,
        nest.edges,
        nest.levels,
        nest.bodies,
    );
    let (log, prev) = if planted!(nest.layout, DryReadNotCharged) {
        levels[level].reset();
        (&levels[level], edges.fwd(node, MEASURE))
    } else {
        (&levels[charge.level], edges.fwd(charge.node, MEASURE))
    };
    let body = bodies[i].as_deref().expect("a mounted node has its body");
    let scale = nest.layout.scale;
    let boxes = nest.boxes.as_deref().expect("boxed node has store");
    let raw_box = boxes.index[i];
    let inner = if planted!(nest.layout, BoxIgnored) {
        c
    } else {
        boxed_inner(boxes, raw_box, c, scale, None)
    };
    let mut cx = MeasureCx::new(node, inner, queue, nest.deeper(), Some(charge));
    let raw = body.measure(&Rd::new(rows, states, memos, prev, log, node), &mut cx);
    let baseline = cx.declared();
    debug_assert!(
        !raw.width.is_nan() && !raw.height.is_nan() && inner.constrain(raw).is_finite(),
        "{node:?} measured {raw:?} under {inner:?}: a size must be finite"
    );
    (fit(raw, inner, scale), on_grid(baseline, scale))
}

/// A declared baseline on the grid of `scale`; one that is not finite is
/// none (a debug build stops at it).
fn on_grid(baseline: Option<f32>, scale: f32) -> Option<f32> {
    let baseline = baseline?;
    debug_assert!(
        baseline.is_finite(),
        "a baseline must be finite, not {baseline}"
    );
    baseline.is_finite().then(|| snap(baseline, scale))
}

/// Run `node`'s measure under `c` at `nest`'s level and commit it: the
/// entry, the size (clamped and rounded), the baseline, the unmeasured
/// children, and the read list (deferred). New constraints of a node whose
/// Build read them list its Build (F-132).
///
/// # Panics
///
/// Past [`MAX_NESTING`] levels.
pub(crate) fn run(nest: &mut Nest<'_>, queue: &mut Queue, node: NodeId, c: Constraints) -> Size {
    let level = nest.level;
    assert!(
        level < MAX_NESTING,
        "layout nests {level} runs deep at {node:?}, past the cap of {MAX_NESTING} levels: a \
         tree this deep cannot lay out"
    );
    let i = node.index() as usize;
    if let Some(boxes) = nest.boxes.as_deref()
        && boxes.index[i] != 0
    {
        return run_boxed(nest, queue, node, c);
    }
    nest.layout.touch(nest.entries, nest.rects, node);
    let (rows, states, memos, edges, levels, bodies) = (
        nest.rows,
        nest.states,
        nest.memos,
        nest.edges,
        nest.levels,
        nest.bodies,
    );
    let log = &levels[level];
    log.reset();
    let prev = edges.fwd(node, MEASURE);
    let body = bodies[i].as_deref().expect("a mounted node has its body");
    nest.visits.node(MEASURE);
    let (raw, baseline, shaped) = {
        let mut cx = MeasureCx::new(node, c, queue, nest.deeper(), None);
        let raw = body.measure(&Rd::new(rows, states, memos, prev, log, node), &mut cx);
        (raw, cx.declared(), cx.shaped())
    };
    unmeasure_unvisited(nest, queue, node);
    debug_assert!(
        !raw.width.is_nan() && !raw.height.is_nan() && c.constrain(raw).is_finite(),
        "{node:?} measured {raw:?} under {c:?}: a size must be finite (a release build takes \
         the constraints' min)"
    );
    let scale = nest.layout.scale;
    let size = fit(raw, c, scale);
    nest.keep_previous(i);
    let entry = &mut nest.entries[i];
    // A first commit after no layout forgets what was kept for the node
    // while it slept, whether or not its Build read it since: kept, it
    // would answer a later hide.
    let as_kept = entry.committed.is_none() && nest.layout.scratch.kept.took(node, c);
    if entry.reads_constraints
        && entry.committed != Some(c)
        && !planted!(nest.layout, NoSecondRound)
        && !as_kept
    {
        entry.reads_constraints = false;
        nest.layout.requests.push(node);
    }
    // Text shaped at another width can break its lines otherwise at the
    // same size: its Paint runs. With no commit before (a first commit, or
    // one unmeasured earlier this frame) it is flagged too: a true first
    // commit is resized anyway. Committed widths are on the grid, so they
    // differ exactly when their pixels do (a scale change repaints
    // everything).
    if shaped
        && entry
            .committed
            .is_none_or(|before| before.max.width != c.max.width)
        && !planted!(nest.layout, NoTextRepaint)
    {
        entry.repaint = true;
    }
    entry.committed = Some(c);
    entry.baseline = encode_baseline(on_grid(baseline, scale));
    entry.run = nest.layout.run;
    nest.rects[i][2] = size.width;
    nest.rects[i][3] = size.height;
    let keep = log.cursor.get();
    if log.diverged.get() || keep as usize != prev.len() {
        nest.layout.defer(node, keep, &log.tail.borrow());
    }
    size
}

/// Out-of-line [`run`] for a node carrying [`BoxProps`] or a pending
/// [`BOX_REBOX`] bit, keeping the common unboxed path free of `inner`/`rebox`
/// register spills and extra branches.
#[cold]
#[inline(never)]
fn run_boxed(nest: &mut Nest<'_>, queue: &mut Queue, node: NodeId, c: Constraints) -> Size {
    let level = nest.level;
    let i = node.index() as usize;
    nest.layout.touch(nest.entries, nest.rects, node);
    let scale = nest.layout.scale;
    let raw_box = nest.boxes.as_deref().expect("boxed node has store").index[i];
    let inner = if planted!(nest.layout, BoxIgnored) {
        c
    } else {
        let boxes = nest.boxes.as_deref().expect("boxed node has store");
        boxed_inner(boxes, raw_box, c, scale, Some(nest.visits))
    };
    let (rows, states, memos, edges, levels, bodies) = (
        nest.rows,
        nest.states,
        nest.memos,
        nest.edges,
        nest.levels,
        nest.bodies,
    );
    let log = &levels[level];
    log.reset();
    let prev = edges.fwd(node, MEASURE);
    let body = bodies[i].as_deref().expect("a mounted node has its body");
    nest.visits.node(MEASURE);
    let (raw, baseline, shaped) = {
        let mut cx = MeasureCx::new(node, inner, queue, nest.deeper(), None);
        let raw = body.measure(&Rd::new(rows, states, memos, prev, log, node), &mut cx);
        (raw, cx.declared(), cx.shaped())
    };
    unmeasure_unvisited(nest, queue, node);
    debug_assert!(
        !raw.width.is_nan() && !raw.height.is_nan() && inner.constrain(raw).is_finite(),
        "{node:?} measured {raw:?} under {inner:?}: a size must be finite (a release build takes \
         the constraints' min)"
    );
    let size = fit(raw, inner, scale);
    nest.keep_previous(i);
    let entry = &mut nest.entries[i];
    let boxes = nest.boxes.as_deref_mut().expect("boxed node has store");
    let (cmp_prev, cmp_new, reboxed) = if planted!(nest.layout, BoxKeepsOuterCompare) {
        let _ = commit_box_inner(boxes, i, raw_box, inner);
        (entry.committed, c, false)
    } else {
        let (prev_inner, reboxed) = commit_box_inner(boxes, i, raw_box, inner);
        (prev_inner, inner, reboxed)
    };
    // As in `run`: kept inner constraints go at the first commit after no
    // layout.
    let as_kept = entry.committed.is_none() && nest.layout.scratch.kept.took(node, cmp_new);
    if entry.reads_constraints
        && (reboxed || cmp_prev != Some(cmp_new))
        && !planted!(nest.layout, NoSecondRound)
        && !as_kept
    {
        entry.reads_constraints = false;
        nest.layout.requests.push(node);
    }
    if shaped
        && (reboxed || cmp_prev.is_none_or(|before| before.max.width != cmp_new.max.width))
        && !planted!(nest.layout, NoTextRepaint)
    {
        entry.repaint = true;
    }
    entry.committed = Some(c);
    entry.baseline = encode_baseline(on_grid(baseline, scale));
    entry.run = nest.layout.run;
    nest.rects[i][2] = size.width;
    nest.rects[i][3] = size.height;
    let keep = log.cursor.get();
    if log.diverged.get() || keep as usize != prev.len() {
        nest.layout.defer(node, keep, &log.tail.borrow());
    }
    size
}

/// [`MeasureCx::request_build`] in a commit run of `node`: list it in
/// [`Layout::requests`], its answer in [`Built::ask`], once a round, and
/// once a frame after a refusal. Granted while the round is not the
/// frame's last and the node built at most once this frame: the next
/// round is new, so the once-a-round rule (F-153) cannot refuse that
/// Build. A round's asks of one node all get the same answer: neither the
/// round nor the node's Builds change during a Measure pass; and a node
/// refused once is refused for the rest of the frame. Out of line and
/// cold: only a body that asks reaches it.
#[cold]
#[inline(never)]
pub(crate) fn request_build(nest: &mut Nest<'_>, node: NodeId) -> bool {
    let layout = &mut *nest.layout;
    let dry = &mut nest.dry[node.index() as usize];
    let builds = dry.built.entries(layout.frame);
    let granted = layout.round < MAX_ROUNDS && builds < BUILDS_PER_FRAME;
    debug_assert!(
        granted || layout.round > 1,
        "a refusal needs a node that built twice or the last round, so a round past the first"
    );
    let ask = if granted { Ask::Granted } else { Ask::Refused };
    match dry.built.ask {
        Ask::None => {
            layout.requests.push(node);
            dry.built.ask = ask;
        }
        Ask::Retried => debug_assert!(!granted, "a node refused once is refused for the frame"),
        listed => debug_assert_eq!(listed, ask, "a round's asks of one node get one answer"),
    }
    // The size this run commits stands until the granted Build's Measure.
    layout.stale_sizes |= granted;
    granted
}

/// After `parent`'s run: each child it did not commit, and was committed,
/// is unmeasured with its subtree (entry cleared, size 0), so the subtree
/// paints nothing and never climbs; a dry hit of this run among them is run
/// for real first (rule 4). Offsets stay: Place leaves an unmeasured
/// child where it was, so showing it again moves nothing that did not
/// move. Input hears of it at the re-test after the frame
/// ([`Layout::hid`]). O(the children), and the subtree once.
fn unmeasure_unvisited(nest: &mut Nest<'_>, queue: &mut Queue, parent: NodeId) {
    let table = nest.table;
    let Some(children) = table.children(parent) else {
        return;
    };
    let run = nest.layout.run;
    for child in children {
        let entry = &nest.entries[child.index() as usize];
        if entry.run == run || entry.committed.is_none() {
            continue;
        }
        nest.layout.hid = true;
        for node in table.preorder(child).into_iter().flatten() {
            let i = node.index() as usize;
            if nest.entries[i].committed.is_none() {
                continue;
            }
            // One level below the parent's run, as its children's runs.
            if nest.layout.asked == nest.layout.run {
                late(&mut nest.deeper(), queue, node, None);
            }
            nest.layout.touch(nest.entries, nest.rects, node);
            if nest.entries[i].reads_constraints && Tree::asleep(table, node) {
                nest.keep_constraints(node);
            }
            nest.entries[i].committed = None;
            nest.entries[i].baseline = NO_BASELINE;
            if let Some(boxes) = nest.boxes.as_deref_mut() {
                let raw_box = boxes.index[i];
                if raw_box != 0 {
                    unmeasure_box(boxes, i, raw_box);
                }
            }
            nest.rects[i][2] = 0.0;
            nest.rects[i][3] = 0.0;
        }
    }
}

#[cfg(test)]
mod growth_tests {
    //! The frame lists' room (F-742, F-746).

    use std::time::Instant;

    use kui_records::FrameDelta;

    use crate::cells::Local;
    use crate::layout::{Flex, Size};
    use crate::node::{MountSpec, NodeKind, SegmentSpec};
    use crate::phase::{Body, BuildCx, Config, MeasureCx, PaintCx, Phases, Rd, StateId, lane};
    use crate::slots::At;

    crate::state! {
        /// What a [`Tile`]'s Measure reads.
        struct Cells {
            reads: [Local<u32>; 4],
        }
    }

    /// A column's tile: as wide as the column and taller when narrow. Its
    /// Build reads its constraints, so each resize requests it; its
    /// Measure reads four cells, in the other order when narrow, so a
    /// crossing defers its list with four reads; and its Paint asks for
    /// its Props.
    struct Tile(StateId<Cells>);

    impl Body for Tile {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = cx.constraints();
        }

        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = cx.constraints();
            let reads = &rd.state(self.0).reads;
            let wide = c.max.width >= 700.0;
            let mut extra = 0;
            for k in 0..4 {
                let cell = &reads[if wide { k } else { 3 - k }];
                extra = *rd.local(cell);
            }
            c.constrain(Size::new(c.max.width, 4.0 + extra as f32))
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            cx.request_props();
        }
    }

    /// A [`Tile`] whose Measure reads one cell when wide and another when
    /// narrow, so a crossing moves every tile's read to a source no tile
    /// read before.
    struct Switch(StateId<Cells>);

    impl Body for Switch {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let _ = cx.constraints();
        }

        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = cx.constraints();
            let narrow = usize::from(c.max.width < 700.0);
            let extra = *rd.local(&rd.state(self.0).reads[narrow]);
            c.constrain(Size::new(c.max.width, 4.0 + extra as f32))
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            cx.request_props();
        }
    }

    /// The length and capacity of each list kui-core reserves for a
    /// frame's growth (F-519's, F-742's and F-746's), after a frame and its
    /// re-test: Layout's seven, the refit list, the Props asks, the lanes'
    /// eight work lists (from [`WORK`]), the painter's five, the moved
    /// subtree's walk, the phase queue's order ([`ORDER`]) and the read
    /// edges' two arenas (from [`ARENAS`]).
    fn lists(phases: &Phases) -> Lists {
        let layout = &phases.layout;
        let asks = &phases.tree.paint.scratch.props_asks;
        let mut lists = vec![
            (layout.touched.len(), layout.touched.capacity()),
            (layout.resized.len(), layout.resized.capacity()),
            (layout.moved.len(), layout.moved.capacity()),
            (layout.paint_moved.len(), layout.paint_moved.capacity()),
            (layout.commits.len(), layout.commits.capacity()),
            (layout.tails.len(), layout.tails.capacity()),
            (layout.requests.len(), layout.requests.capacity()),
            phases.refit_room(),
            (asks.len(), asks.capacity()),
        ];
        lists.extend(phases.tree.work.room());
        lists.extend(phases.tree.paint.room());
        lists.push((phases.walk.len(), phases.walk.capacity()));
        lists.push(phases.queue.room());
        lists.extend(phases.edges.arena_room());
        lists
    }

    /// Each list's length and capacity, in [`lists`]' order.
    type Lists = Vec<(usize, usize)>;

    /// Where the lanes' work lists start in [`lists`].
    const WORK: usize = 9;

    /// Where the phase queue's order is in [`lists`].
    const ORDER: usize = WORK + 14;

    /// Where the read edges' arenas start in [`lists`]: they hold reads,
    /// not nodes, so they grow as the tiles first read and are not
    /// reserved with the window.
    const ARENAS: usize = ORDER + 1;

    /// The lists that hold at most one entry a node a frame: room for every
    /// slot is room enough (the deferred lists, their tails, the refit list
    /// and the Props asks are capped or sized otherwise).
    fn per_node(list: usize) -> bool {
        list < 4 || (WORK..ORDER).contains(&list)
    }

    /// A column of 64 tiles (`tile` makes each) mounted one a frame, in a
    /// window that declares `nodes` nodes: the lists when made, after the
    /// mounts, and after each of four rounds of a resize, a crossing and a
    /// resize back. Every list keeps its capacity from the mounts on, and
    /// its length round to round; an arena's length from the second round,
    /// as the first crossing may take room in it once.
    fn gradual<B: Body>(
        nodes: usize,
        tile: impl Fn(StateId<Cells>) -> B,
    ) -> (Phases, Lists, Lists, Vec<Vec<Lists>>) {
        let config = Config {
            nodes,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, Flex::column());
        let reserved = lists(&phases);
        phases.set_viewport(800, 600, 1.0);
        let now = Instant::now();
        let cells = phases.lease().insert_state(|cx| Cells {
            reads: [cx.local(2), cx.local(0), cx.local(0), cx.local(0)],
        });
        let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        let mut delta = FrameDelta::new();
        for _ in 0..64 {
            {
                let mut lease = phases.lease();
                let root = lease.root();
                lease
                    .mount(Some(root), At::End, spec, tile(cells))
                    .expect("a tile");
            }
            phases.frame(false, &mut delta);
            delta.reset();
            phases.rehover(now);
        }
        assert_eq!(phases.hit_indexes(), 1, "the column indexes its tiles");
        let grown = lists(&phases);
        let rounds: Vec<Vec<_>> = (0..4)
            .map(|_| {
                [820, 600, 800]
                    .into_iter()
                    .map(|width| {
                        phases.set_viewport(width, 600, 1.0);
                        phases.frame(false, &mut delta);
                        delta.reset();
                        phases.rehover(now);
                        lists(&phases)
                    })
                    .collect()
            })
            .collect();
        for (round, steps) in rounds.iter().enumerate() {
            for (step, lists) in steps.iter().enumerate() {
                for (list, (&(len, capacity), &(_, held))) in lists.iter().zip(&grown).enumerate() {
                    assert_eq!(capacity, held, "round {round}, step {step}, list {list}");
                    assert!(len <= capacity);
                    let arena = list >= ARENAS;
                    if round > 0 || !arena {
                        let first = rounds[usize::from(arena)][step][list].0;
                        assert_eq!(
                            len, first,
                            "round {round}, step {step}, list {list}'s length"
                        );
                    }
                }
            }
        }
        // The first resize listed every tile.
        assert_eq!(rounds[0][0][0].0, 65, "touched: the tiles and the column");
        assert!(
            !phases.tree.work.mounted,
            "the mounts' frames fitted the lists"
        );
        (phases, reserved, grown, rounds)
    }

    /// A window reserves its frame lists with it, and a window whose 64
    /// tiles came one a frame, so no list held them all before, keeps each
    /// list's capacity through its first resize and crossing and rounds
    /// after, and each list's length the same every round: no list grows a
    /// little every frame in room reserved ahead, which a warm round's
    /// allocation count could not see. No pointer is in the window. The
    /// lanes' work lists are among them (F-746): before, such a window grew
    /// them on its first resize, a node at a time having listed only a few.
    /// So are the read edges' arenas, which the adds grew.
    #[test]
    fn the_frame_lists_are_reserved_and_hold_steady() {
        let (_, reserved, grown, _) = gradual(256, Tile);
        for (list, (_, capacity)) in reserved.iter().enumerate() {
            let room = match list {
                5 => 4 * 256,
                7 | ARENAS.. => continue,
                8 => crate::paint::props_asks(256),
                _ => 256,
            };
            assert!(*capacity >= room, "list {list}: {capacity}");
        }
        // The adds' re-test reserved the refit list: two a leaf of the
        // index's capacity, 64 (the index is built at 33 tiles), exactly, so
        // room that follows the leaves instead fails.
        assert_eq!(grown[7].1, 128, "refits: {:?}", grown[7]);
        for (list, (&(_, capacity), &(_, held))) in reserved.iter().zip(&grown).enumerate() {
            if list != 7 && list < ARENAS {
                assert_eq!(
                    capacity, held,
                    "list {list}: the adds grew no reserved list"
                );
            }
        }
    }

    /// A window that declares fewer nodes than it mounts gives its frame
    /// lists room for the node table's slots at the end of each frame that
    /// mounts, so it too keeps every list's capacity through its first
    /// resize and crossing (F-746). Before, its first resize grew every
    /// list that holds a node a frame past the declared count.
    #[test]
    fn a_window_past_its_declared_nodes_fits_its_lists_as_it_mounts() {
        let (phases, reserved, grown, _) = gradual(16, Tile);
        let slots = phases.tree.table.slots() as usize;
        assert!(slots > 64, "{slots} slots");
        for (list, (&(_, made), &(_, capacity))) in reserved.iter().zip(&grown).enumerate() {
            if per_node(list) {
                assert!(made < slots, "list {list}: made with {made}");
                assert!(
                    capacity >= slots,
                    "list {list}: {capacity} for {slots} slots"
                );
            }
        }
        assert!(
            grown[8].1 >= crate::paint::props_asks(slots),
            "asks: {:?}",
            grown[8]
        );
        assert!(
            grown[ORDER].1 >= crate::paint::props_asks(slots),
            "order: {:?}",
            grown[ORDER]
        );
    }

    /// A crossing that moves every tile's read to a source no tile read
    /// before grows the new source's reverse span through its classes while
    /// the old source's span is still held, so it needs a span of a class
    /// the free lists lack. The room each mount frame leaves the arenas
    /// takes it, and neither arena grows (F-746). Before, that first
    /// crossing grew the reverse arena.
    #[test]
    fn a_crossing_that_moves_every_read_grows_no_edge_arena() {
        let (_, _, grown, rounds) = gradual(256, Switch);
        let rev = ARENAS + 1;
        let (held, room) = grown[rev];
        let crossed = rounds[0][1][rev].0;
        assert!(
            crossed > held,
            "the crossing took new spans: {held} -> {crossed} entries in {room}"
        );
    }

    /// A leaf as wide as its column.
    struct Leaf;

    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = cx.constraints();
            c.constrain(Size::new(c.max.width, 10.0))
        }
    }

    /// Mounts and unmounts between two frames, far more than the window
    /// ever lists, leave each work list near the nodes listed in it, though
    /// its room is the window's declared nodes: an unmount drops the lists'
    /// stale entries once they may be half of them, not when a list's room
    /// is full (F-185 with F-746's room). Without that drop, a 66-node
    /// window carried up to 4,096 stale entries a lane into its next
    /// frame.
    #[test]
    fn churn_between_frames_leaves_each_work_list_near_its_listed_nodes() {
        let config = Config::default();
        let nodes = config.nodes;
        let mut phases = Phases::new(config, || {}, Flex::column());
        phases.set_viewport(800, 600, 1.0);
        let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        {
            let mut lease = phases.lease();
            let root = lease.root();
            for _ in 0..64 {
                lease
                    .mount(Some(root), At::End, spec, Leaf)
                    .expect("a leaf");
            }
        }
        let mut delta = FrameDelta::new();
        phases.frame(false, &mut delta);
        delta.reset();
        let before = phases.tree.work.room()[0].0;
        {
            let mut lease = phases.lease();
            let root = lease.root();
            lease
                .mount(Some(root), At::End, spec, Leaf)
                .expect("a leaf");
        }
        assert!(
            phases.tree.work.room()[0].0 > before,
            "a mount lists its leaf: the churn lists each of its leaves"
        );
        {
            let mut lease = phases.lease();
            let root = lease.root();
            for _ in 0..1_000 {
                let leaf = lease
                    .mount(Some(root), At::End, spec, Leaf)
                    .expect("a leaf");
                lease.unmount(leaf).expect("a mounted leaf");
            }
        }
        let room = phases.tree.work.room();
        for (list, &(len, capacity)) in room[..6].iter().enumerate() {
            // The root and the leaf mounted before the churn are listed; the
            // rest is stale, under what they or MIN_DROP bound.
            assert!(
                len <= 2 * crate::phase::MIN_DROP,
                "list {list}: {len} entries, 2 nodes listed"
            );
            assert!(capacity >= nodes, "list {list} keeps its room: {capacity}");
        }
        phases.frame(false, &mut delta);
    }
}
