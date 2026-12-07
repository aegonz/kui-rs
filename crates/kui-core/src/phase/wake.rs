//! Paint wakes: a node that declared [`NodeFlags::WAKES`] asks, from its
//! Paint, to paint again in the first frame that samples at or after an
//! instant ([`super::PaintCx::repaint_at`]).
//!
//! One wake per node: each Paint restates it (the earliest ask of the
//! node's latest Paint; a Paint that asks nothing clears it). A mounted
//! `WAKES` node holds an entry, reserved at mount, and its Paint, kept
//! apart from the plain nodes' ([`crate::paint::Painter::paint_kept`]),
//! stores its ask there: a node without `WAKES` pays nothing at its Paint.
//! At the Place→Paint
//! boundary of a sampled frame, when the earliest pending wake is due, one
//! scan marks every due entry's Paint ([`Wakes::fire`]); the values stay
//! (restate, not clear) and each marked Paint stores its next one. An
//! entry whose node is out of view (scrolled, moved or clipped out, or
//! hidden: its parent's run did not measure it) is culled (its wake asks
//! for no frame) while it is pending; a node back in view paints in that
//! frame when its wake is due. The wakes that may fire are kept apart, in
//! one array (`live`), so the fire scan and the earliest read nothing else.
//!
//! Times are nanoseconds from the window's base instant
//! ([`crate::time::PaintTime`]), signed (a test clock may sample before
//! it); [`NONE`] is no wake. All on the window's UI thread: no lock and no
//! atomic.
//!
//! [`NodeFlags::WAKES`]: crate::node::NodeFlags::WAKES

use std::fmt;

use crate::layout::Size;
use crate::node::NodeId;
use crate::time::{WallAnchor, WallSource};

/// No wake.
pub(crate) const NONE: i64 = crate::time::NO_WAKE;

/// A whole 64-entry block's earliest wake is owed a recompute (an entry that
/// held it was cleared, raised, culled or removed; F-633). Lower than every
/// sample (`BLOCK_STALE <= sample`), so [`Wakes::fire`] never skips a stale
/// block and heals it on the next scan.
pub(crate) const BLOCK_STALE: i64 = i64::MIN;

/// A node with no wake entry ([`Wakes::slot`]).
pub(crate) const NO_SLOT: u32 = u32::MAX;

/// The changes of a child offset whose nodes the table keeps
/// ([`Wakes::scrolled_since`], F-630): a frame's scroll is one change,
/// a nested port's scroll handed on to its outer port two.
pub(crate) const SCROLL_LOG: usize = 2;

/// No node in [`Wakes::scrolled_since`]'s list: past every node index.
pub(crate) const NO_PORT: u32 = u32::MAX;

/// The wake table's counts so far (tests and the timing tool read them).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeStats {
    /// Stores: Paints of a `WAKES` node.
    pub stores: u64,
    /// View tests (`node_in_view` climbs): one when a wake turns pending,
    /// then one per pending entry under what a layout moved or resized
    /// (F-621) or under a node whose child offset changed (a scroll,
    /// F-630), or every pending entry on a new viewport or when a scoped
    /// re-cull takes the whole pass.
    pub climbs: u64,
    /// Nodes the scoped re-culls' walks visited (F-621, F-630).
    pub walked: u64,
    /// Paints marked by due wakes.
    pub fired: u64,
    /// Scans of the table at a boundary (a wake was due, or the earliest
    /// was owed).
    pub scans: u64,
    /// Asks from a node mounted without `WAKES`, dropped (a debug build
    /// stops at the first).
    pub dropped: u64,
}

/// The window's wall-time anchor, injected source, and mounted `WALL` readers
/// (held inside boxed [`Wakes`] so `Phases` does not grow; MT-7b).
pub(crate) struct Wall {
    source: Option<Box<dyn WallSource>>,
    anchor: Option<WallAnchor>,
    readers: Vec<NodeId>,
}

impl fmt::Debug for Wall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wall")
            .field("has_source", &self.source.is_some())
            .field("anchor", &self.anchor)
            .field("readers", &self.readers.len())
            .finish()
    }
}

impl Wall {
    const fn new() -> Self {
        Self {
            source: None,
            anchor: None,
            readers: Vec::new(),
        }
    }
}

/// The window's wake entries and their earliest pending time (boxed in
/// `Tree`).
#[derive(Debug)]
pub(crate) struct Wakes {
    /// The node index whose Props bumped the scroll epoch
    /// (`Tree::offset_epoch`) to `e`, at `e % SCROLL_LOG`, or [`NO_PORT`]
    /// (F-630): a change of a node's child offset moves the views of its
    /// descendants alone. A Props call that changes its node's offset
    /// twice is logged once, at its last change: the slot of its first
    /// keeps an older node, which costs a walk, never a missed one.
    scrolled: [u32; SCROLL_LOG],
    /// Each node's entry, by node index, or [`NO_SLOT`]: read only for a
    /// `WAKES` node's Paint and unmount. Reserved for the window's nodes;
    /// it grows only at a `WAKES` mount past its length.
    slot_of: Vec<u32>,
    /// The entries in each node's subtree, its own included, by node index
    /// (0 past the end): a move of a node, or a resize of one that clips,
    /// can change the view of these only (F-621). Exact: a mount in a
    /// reused slot starts at 0 (a new node has no descendants and keeps
    /// its parent for life), an entry's mount adds one up its ancestors,
    /// and an unmount takes its subtree's count off them. Reserved as
    /// `slot_of` is.
    below: Vec<u32>,
    /// Each entry's node.
    pub(crate) nodes: Vec<NodeId>,
    /// Each entry's wake, or [`NONE`].
    pub(crate) at: Vec<i64>,
    /// Each entry's wake while it is pending and its node in view, else
    /// [`NONE`]: always `at` or `NONE`, and `NONE` when `at` is. A pending
    /// entry whose `live` is `NONE` is culled: its wake asks for no frame.
    /// The fire scan and the earliest read this array alone (F-621).
    pub(crate) live: Vec<i64>,
    /// The earliest live wake in each whole 64-entry block (`live.len() / 64`
    /// entries), or [`BLOCK_STALE`] when owed a recompute (F-633): exact
    /// unless stale, and after a fire, the earliest of those not due, as
    /// `earliest` is. [`Wakes::fire`] skips any block whose earliest is past
    /// the sample.
    pub(crate) block_earliest: Vec<i64>,
    /// The earliest wake among pending entries in view, or [`NONE`];
    /// exact unless `stale`. After a fire, the earliest of those not due.
    pub(crate) earliest: i64,
    /// `earliest` is owed a recompute: an entry that held it was cleared,
    /// raised, culled or unmounted.
    pub(crate) stale: bool,
    /// Entries with a wake.
    pub(crate) pending: u32,
    /// The scroll epoch (`Tree::offset_epoch`) the pending entries' views
    /// were last tested at.
    pub(crate) seen_epoch: u64,
    /// The window's viewport, in points, for the view tests.
    pub(crate) viewport: Size,
    /// The viewport every pending entry's view was last tested at (a
    /// whole re-cull, or the first pending entry's own test): while
    /// `viewport` differs, the next re-cull tests every pending entry, not
    /// only those under what moved (F-621). A viewport changed and changed
    /// back between two frames owes nothing.
    pub(crate) tested_viewport: Size,
    pub(crate) stats: WakeStats,
    /// Whole blocks scanned by [`Self::fire`] (tests read it to prove blocks
    /// with nothing due are skipped; absent from release builds).
    #[cfg(test)]
    pub(crate) blocks_scanned: u64,
    /// Whole blocks scanned by [`Self::resettle`] (tests read it).
    #[cfg(test)]
    pub(crate) resettle_blocks_scanned: u64,
    /// Test hook (F-636): force the whole re-cull pass instead of scoped
    /// layout or scroll walks.
    #[cfg(test)]
    pub(crate) force_whole_recull: bool,
    /// Test hook (F-636, F-651): force the plain linear scans, the fire's
    /// instead of the block-skip scan and the settle's (`min()`) instead of
    /// the fold over the block earliests, so an oracle window reads no
    /// block earliest.
    #[cfg(test)]
    pub(crate) force_plain_scan: bool,
    /// Wall-time anchor, source, and mounted `WALL` readers (MT-7b). Kept at
    /// the tail of boxed `Wakes` so wake fields stay packed together and
    /// `size_of::<Phases>()` is unchanged.
    pub(crate) wall: Wall,
}

impl Wakes {
    /// An empty table for a window of `nodes` nodes, an entry reserved
    /// for each, as the per-node lists are: no `WAKES` mount within the
    /// window's nodes allocates (32 bytes a node plus 8 bytes per 64-entry
    /// block: 4 each for the slot and the count below, 8 each for the node,
    /// the wake and the live wake, and 8 per block for the block earliest;
    /// 128.5 KiB at the default 4,096).
    pub(crate) fn new(nodes: usize) -> Self {
        Self {
            scrolled: [NO_PORT; SCROLL_LOG],
            slot_of: Vec::with_capacity(nodes),
            below: Vec::with_capacity(nodes),
            nodes: Vec::with_capacity(nodes),
            at: Vec::with_capacity(nodes),
            live: Vec::with_capacity(nodes),
            block_earliest: Vec::with_capacity(nodes / 64),
            earliest: NONE,
            stale: false,
            pending: 0,
            seen_epoch: 0,
            viewport: Size::new(0.0, 0.0),
            tested_viewport: Size::new(0.0, 0.0),
            stats: WakeStats::default(),
            #[cfg(test)]
            blocks_scanned: 0,
            #[cfg(test)]
            resettle_blocks_scanned: 0,
            #[cfg(test)]
            force_whole_recull: false,
            #[cfg(test)]
            force_plain_scan: false,
            wall: Wall::new(),
        }
    }

    /// Record a mounted `WALL` reader (with a segment).
    pub(crate) fn add_wall(&mut self, node: NodeId) {
        self.wall.readers.push(node);
    }

    /// Remove an unmounted `WALL` reader, if present; returns whether any
    /// `WALL` readers remain. Drops the anchor once none remain (MT-D4 A1).
    pub(crate) fn remove_wall(&mut self, node: NodeId) -> bool {
        if let Some(pos) = self.wall.readers.iter().position(|&id| id == node) {
            self.wall.readers.swap_remove(pos);
            if self.wall.readers.is_empty() {
                self.wall.anchor = None;
            }
        }
        !self.wall.readers.is_empty()
    }

    /// Mounted `WALL` readers.
    #[must_use]
    pub(crate) fn wall_readers(&self) -> u32 {
        u32::try_from(self.wall.readers.len()).unwrap_or(u32::MAX)
    }

    /// The held wall anchor, or `None` when none is held (MT-D4 A1).
    #[must_use]
    pub(crate) const fn wall_anchor(&self) -> Option<WallAnchor> {
        self.wall.anchor
    }

    /// Install a new [`WallSource`], dropping any anchor taken from a prior
    /// source.
    pub(crate) fn set_wall_source(&mut self, source: Box<dyn WallSource>) {
        self.wall.source = Some(source);
        self.wall.anchor = None;
    }

    /// Read one fresh [`WallAnchor`] pair from the installed [`WallSource`].
    pub(crate) fn read_wall_pair(&mut self) -> Option<WallAnchor> {
        self.wall.source.as_mut().map(|source| source.pair())
    }

    /// Replace the held wall anchor, returning the previous one.
    pub(crate) const fn replace_wall_anchor(&mut self, anchor: WallAnchor) -> Option<WallAnchor> {
        self.wall.anchor.replace(anchor)
    }

    /// All currently mounted `WALL` readers.
    pub(crate) fn wall_reader_nodes(&self) -> &[NodeId] {
        &self.wall.readers
    }

    /// Whether the boundary owes a scan: a wake is due at this frame's
    /// sample, `sample`, or the earliest is owed.
    #[inline]
    pub(crate) const fn due(&self, sample: i64) -> bool {
        self.earliest <= sample || self.stale
    }

    /// The earliest pending wake in view, recomputed (a scan) when owed.
    pub(crate) fn earliest(&self) -> i64 {
        if self.stale {
            self.min()
        } else {
            self.earliest
        }
    }

    /// The viewport differs from the one every pending entry's view was
    /// last tested at (F-621).
    #[inline]
    pub(crate) fn view_stale(&self) -> bool {
        self.viewport != self.tested_viewport
    }

    /// One scan, branch-free: the earliest pending wake in view.
    pub(crate) fn min(&self) -> i64 {
        self.live.iter().fold(NONE, |min, &live| min.min(live))
    }

    /// Whether entry `index` has a wake and its node is out of view (the
    /// debug cross-check and tests read it).
    #[cfg(any(test, debug_assertions))]
    pub(crate) fn is_culled(&self, index: usize) -> bool {
        self.at[index] != NONE && self.live[index] == NONE
    }

    /// Debug builds: `index`'s live wake is its wake or [`NONE`], and
    /// `NONE` when it has none (F-621).
    #[inline]
    fn debug_assert_live(&self, index: usize) {
        let (at, live) = (self.at[index], self.live[index]);
        debug_assert!(
            live == at || live == NONE,
            "entry {index}'s live wake {live} is neither its wake {at} nor none"
        );
    }

    /// There is one earliest per whole block, and every non-stale one
    /// equals the minimum of its block's 64 live wakes (F-633). Panics
    /// otherwise, in any build: tests call it, a release test build
    /// included (F-651).
    #[cfg(any(test, debug_assertions))]
    pub(crate) fn assert_blocks(&self) {
        assert_eq!(
            self.block_earliest.len(),
            self.live.len() / 64,
            "block_earliest length differs from whole block count"
        );
        let (blocks, _) = self.live.as_chunks::<64>();
        for (block, (live, &earliest)) in blocks.iter().zip(&self.block_earliest).enumerate() {
            if earliest == BLOCK_STALE {
                continue;
            }
            let exact = live.iter().fold(NONE, |min, &x| min.min(x));
            assert_eq!(
                earliest, exact,
                "block {block}'s earliest {earliest} differs from its live min {exact}"
            );
        }
    }

    /// Debug builds: [`Self::assert_blocks`], at the frame's checks.
    #[cfg(debug_assertions)]
    #[inline]
    pub(crate) fn debug_assert_blocks(&self) {
        self.assert_blocks();
    }

    /// Lower `index`'s whole block's earliest to `live` when earlier (F-633).
    /// A stale block holds [`BLOCK_STALE`] (`i64::MIN`), below every wake, so
    /// it stays stale until scanned.
    #[inline]
    fn lower_block(&mut self, index: usize, live: i64) {
        if let Some(block) = self.block_earliest.get_mut(index >> 6)
            && live < *block
        {
            *block = live;
        }
    }

    /// Mark `index`'s whole block stale when `old_live` held its earliest
    /// (F-633).
    #[inline]
    fn stale_block(&mut self, index: usize, old_live: i64) {
        if let Some(block) = self.block_earliest.get_mut(index >> 6)
            && old_live == *block
        {
            *block = BLOCK_STALE;
        }
    }

    /// Update `index`'s whole block's earliest when its live wake changes
    /// from `old_live` (not [`NONE`]) to `live` (`live != old_live`, F-633).
    /// When `live == *block`, `old_live` cannot equal `*block`, so nothing
    /// changes.
    #[inline]
    fn update_block(&mut self, index: usize, old_live: i64, live: i64) {
        if let Some(block) = self.block_earliest.get_mut(index >> 6) {
            let min = *block;
            if live > min {
                if old_live == min {
                    *block = BLOCK_STALE;
                }
            } else if live < min {
                *block = live;
            }
        }
    }

    /// Recompute the earliest, when owed.
    #[inline]
    pub(crate) fn settle(&mut self) {
        if self.stale {
            self.resettle();
        }
    }

    /// The earliest from the block earliests: a stale block is scanned and
    /// its earliest healed, a whole block that is not stale folds in as it
    /// stands, the tail entry by entry. Between a mark and its Paint's
    /// store, a marked entry may sit below its block's earliest
    /// ([`Self::take_back`], [`Self::recull`]'s due mark), and then this
    /// leaves it out; the store puts it back (the frame's order: Props'
    /// take-back, this settle, the post-Props Paint's store; F-651).
    #[cold]
    #[inline(never)]
    fn resettle(&mut self) {
        debug_assert_eq!(self.block_earliest.len(), self.live.len() / 64);
        #[cfg(test)]
        if self.force_plain_scan {
            self.earliest = self.min();
            self.stale = false;
            self.stats.scans += 1;
            return;
        }
        let mut min = NONE;
        let whole = self.live.len() & !63;
        if whole != 0 {
            let (blocks, _) = self.live.as_chunks::<64>();
            for (live, earliest) in blocks.iter().zip(&mut self.block_earliest) {
                let mut block_min = *earliest;
                if block_min == BLOCK_STALE {
                    #[cfg(test)]
                    {
                        self.resettle_blocks_scanned += 1;
                    }
                    block_min = live.iter().fold(NONE, |m, &x| m.min(x));
                    *earliest = block_min;
                }
                min = min.min(block_min);
            }
        }
        for &live in &self.live[whole..] {
            min = min.min(live);
        }
        self.earliest = min;
        self.stale = false;
        self.stats.scans += 1;
    }

    /// `node`'s entry, or [`NO_SLOT`].
    #[inline]
    pub(crate) fn slot(&self, node: NodeId) -> u32 {
        self.slot_of
            .get(node.index() as usize)
            .copied()
            .unwrap_or(NO_SLOT)
    }

    /// A new entry for mounted `node`. Slots are `u32`s, as node indexes
    /// are: one per node, never full.
    pub(crate) fn add(&mut self, node: NodeId) {
        let slot = u32::try_from(self.nodes.len()).unwrap_or(NO_SLOT);
        if slot == NO_SLOT {
            debug_assert!(false, "a wake entry for every node index");
            return;
        }
        let index = node.index() as usize;
        if self.slot_of.len() <= index {
            self.slot_of.resize(index + 1, NO_SLOT);
        }
        debug_assert_eq!(self.slot_of[index], NO_SLOT, "{node:?} holds an entry");
        self.slot_of[index] = slot;
        self.nodes.push(node);
        self.at.push(NONE);
        self.live.push(NONE);
        if self.live.len().is_multiple_of(64) {
            let block = &self.live[self.live.len() - 64..];
            let min = block.iter().fold(NONE, |min, &live| min.min(live));
            self.block_earliest.push(min);
        }
        self.debug_assert_live(self.live.len() - 1);
    }

    /// The entries in `node`'s subtree, its own included (F-621).
    #[inline]
    pub(crate) fn below(&self, node: NodeId) -> u32 {
        self.below_at(node.index())
    }

    /// The entries in the subtree of the node at index `index`, its own
    /// included: 0 for [`NO_PORT`].
    #[inline]
    pub(crate) fn below_at(&self, index: u32) -> u32 {
        self.below.get(index as usize).copied().unwrap_or(0)
    }

    /// `node`'s Props changed its child offset, bumping the scroll epoch
    /// to `epoch` (F-630).
    #[inline]
    pub(crate) fn note_scroll(&mut self, node: NodeId, epoch: u64) {
        self.scrolled[(epoch % SCROLL_LOG as u64) as usize] = node.index();
    }

    /// The nodes, by index, whose child offset changed across epochs
    /// `(from, to]`: one per change, [`NO_PORT`] past them (F-630, F-631).
    /// `None` when more changes occurred than the log keeps.
    #[inline]
    pub(crate) fn scrolled_between(&self, from: u64, to: u64) -> Option<[u32; SCROLL_LOG]> {
        let count = to.wrapping_sub(from);
        if count > SCROLL_LOG as u64 {
            return None;
        }
        let mut ports = [NO_PORT; SCROLL_LOG];
        for (k, port) in ports.iter_mut().take(count as usize).enumerate() {
            *port = self.scrolled[(from.wrapping_add(1 + k as u64) % SCROLL_LOG as u64) as usize];
        }
        Some(ports)
    }

    /// The nodes, by index, whose child offset changed since the pending
    /// entries' views were last tested, the scroll epoch being `epoch`
    /// now: one per change, [`NO_PORT`] past them (F-630). `None` when
    /// they are more than the log keeps.
    #[inline]
    pub(crate) fn scrolled_since(&self, epoch: u64) -> Option<[u32; SCROLL_LOG]> {
        self.scrolled_between(self.seen_epoch, epoch)
    }

    /// Unmounted `node`'s slot holds no entry below: a node mounted there
    /// starts at 0.
    #[inline]
    pub(crate) fn forget_below(&mut self, node: NodeId) {
        if let Some(below) = self.below.get_mut(node.index() as usize) {
            *below = 0;
        }
    }

    /// `node`, an entry's node or one of its ancestors, holds `by` more
    /// entries below it (F-621; `by` is negative at an unmount).
    pub(crate) fn add_below(&mut self, node: NodeId, by: i64) {
        let index = node.index() as usize;
        if self.below.len() <= index {
            self.below.resize(index + 1, 0);
        }
        let below = &mut self.below[index];
        let next = i64::from(*below) + by;
        debug_assert!(next >= 0, "{node:?} holds fewer entries than it loses");
        *below = u32::try_from(next).unwrap_or(0);
    }

    /// Remove unmounted `node`'s entry, if it holds one: the last entry
    /// moves into its slot.
    pub(crate) fn remove(&mut self, node: NodeId) {
        let slot = self.slot(node);
        if slot == NO_SLOT {
            return;
        }
        self.slot_of[node.index() as usize] = NO_SLOT;
        let index = slot as usize;
        let at = self.at.swap_remove(index);
        let live = self.live.swap_remove(index);
        self.nodes.swap_remove(index);
        if self.live.len() & 63 == 63 {
            self.block_earliest.pop();
        }
        if let Some(&moved) = self.nodes.get(index) {
            self.slot_of[moved.index() as usize] = slot;
            self.debug_assert_live(index);
            let moved_live = self.live[index];
            if let Some(block) = self.block_earliest.get_mut(index >> 6) {
                if moved_live < *block {
                    *block = moved_live;
                } else if live != NONE && live == *block && moved_live > live {
                    *block = BLOCK_STALE;
                }
            }
        }
        if at != NONE {
            self.pending -= 1;
            if live != NONE && live == self.earliest {
                self.stale = true;
            }
        }
    }

    /// Store `slot`'s wake `ask` (its node's Paint returned it; [`NONE`]
    /// clears). Returns the change in pending entries' count: `1` (from
    /// none), `-1` (to none) or `0`. An entry that turned pending (`1`) is
    /// culled by its caller's view test, [`Self::cull_pending`]: the test
    /// is built only then, never on a restate or a move (F-620: the
    /// closure passed in before cost about 14 instructions a store on
    /// `core/paint_wake_128`).
    #[inline]
    pub(crate) fn store(&mut self, slot: u32, ask: i64) -> i8 {
        let index = slot as usize;
        let old = self.at[index];
        self.at[index] = ask;
        if old == ask {
            // A fired value restated sits below the earliest fire set (the
            // rest's): it is due again next frame. Its live wake is kept.
            let live = self.live[index];
            if live < self.earliest {
                self.earliest = live;
            }
            self.lower_block(index, live);
            self.debug_assert_live(index);
            return 0;
        }
        if old == NONE {
            // Not live until its view test sets it.
            self.pending += 1;
            self.debug_assert_live(index);
            return 1;
        }
        let old_live = self.live[index];
        if ask == NONE {
            self.pending -= 1;
            if old_live != NONE {
                self.live[index] = NONE;
                if old_live == self.earliest {
                    self.stale = true;
                }
                self.stale_block(index, old_live);
            }
            self.debug_assert_live(index);
            return -1;
        }
        if old_live != NONE {
            self.live[index] = ask;
            if ask > self.earliest {
                if old_live == self.earliest {
                    self.stale = true;
                }
            } else if ask < self.earliest {
                self.earliest = ask;
            }
            self.update_block(index, old_live, ask);
        }
        self.debug_assert_live(index);
        0
    }

    /// Cull `slot`'s entry, which [`Self::store`] just turned pending, by
    /// its node's view test, `in_view`; in view, its wake may be the
    /// earliest.
    #[inline]
    pub(crate) fn cull_pending(&mut self, slot: u32, in_view: bool) {
        let index = slot as usize;
        self.stats.climbs += 1;
        let live = if in_view { self.at[index] } else { NONE };
        self.live[index] = live;
        self.debug_assert_live(index);
        if live < self.earliest {
            self.earliest = live;
        }
        self.lower_block(index, live);
    }

    /// Mark the due entries at this frame's sample, `sample`, with `mark`,
    /// and set the earliest to that of the rest. The values stay: each
    /// marked Paint stores its next.
    ///
    /// One pass over `live` (F-621, F-633): in each whole block of 64 entries,
    /// if the block's earliest wake is past `sample` the block is skipped and
    /// its earliest folds straight into the rest; otherwise a branch-free scan
    /// gathers the due entries as the bits of a mask and folds the earliest
    /// wake after the sample ([`scan_block`], out of line), stores that as the
    /// block's new earliest, and marks each set bit's node. The last entries,
    /// fewer than 64, take a plain loop (a table of a few wakes pays no mask).
    /// Entry order throughout. An entry with no wake or culled holds [`NONE`],
    /// past every sample: a sample is capped below it
    /// ([`crate::time::PaintTime::ns`]).
    pub(crate) fn fire(&mut self, sample: i64, mut mark: impl FnMut(NodeId)) {
        debug_assert!(sample < NONE, "a sample at no-wake would fire them all");
        debug_assert_eq!(self.live.len(), self.nodes.len());
        debug_assert_eq!(self.block_earliest.len(), self.live.len() / 64);
        #[cfg(test)]
        if self.force_plain_scan {
            let mut rest = NONE;
            for (&live, &node) in self.live.iter().zip(&self.nodes) {
                if live <= sample {
                    mark(node);
                    self.stats.fired += 1;
                } else {
                    rest = rest.min(live);
                }
            }
            self.earliest = rest;
            self.stale = false;
            self.stats.scans += 1;
            return;
        }
        let mut rest = NONE;
        let whole = self.live.len() & !63;
        if whole != 0 {
            let (blocks, _) = self.live.as_chunks::<64>();
            let (node_blocks, _) = self.nodes.as_chunks::<64>();
            for ((live, nodes), earliest) in
                blocks.iter().zip(node_blocks).zip(&mut self.block_earliest)
            {
                let block_min = *earliest;
                if block_min > sample {
                    rest = rest.min(block_min);
                    continue;
                }
                #[cfg(test)]
                {
                    self.blocks_scanned += 1;
                }
                let (mut due, after) = scan_block(live, sample);
                *earliest = after;
                rest = rest.min(after);
                while due != 0 {
                    mark(nodes[(due.trailing_zeros() & 63) as usize]);
                    self.stats.fired += 1;
                    due &= due - 1;
                }
            }
        }
        for (&live, &node) in self.live[whole..].iter().zip(&self.nodes[whole..]) {
            if live <= sample {
                mark(node);
                self.stats.fired += 1;
            } else {
                rest = rest.min(live);
            }
        }
        self.earliest = rest;
        self.stale = false;
        self.stats.scans += 1;
    }

    /// Test every pending entry's view again (`visit(node, false)`: in
    /// view); with `due`, mark (`visit(node, true)`) each one that comes
    /// back into view with its wake due at this frame's sample, `sample`.
    /// Returns whether one was marked.
    pub(crate) fn recull(
        &mut self,
        epoch: u64,
        due: bool,
        sample: i64,
        mut visit: impl FnMut(NodeId, bool) -> bool,
    ) -> bool {
        self.seen_epoch = epoch;
        self.tested_viewport = self.viewport;
        let mut marked = false;
        let Self {
            nodes,
            at: ats,
            live: lives,
            block_earliest,
            earliest,
            stale,
            stats,
            ..
        } = self;
        for (index, ((&at, live), &node)) in ats.iter().zip(lives).zip(&*nodes).enumerate() {
            if at == NONE {
                continue;
            }
            stats.climbs += 1;
            let out = !visit(node, false);
            if out == (*live == NONE) {
                continue;
            }
            // `NONE` or the entry's wake: `live` keeps its invariant
            // ([`Self::debug_assert_live`]).
            *live = if out { NONE } else { at };
            if out {
                if at == *earliest {
                    *stale = true;
                }
                if let Some(block) = block_earliest.get_mut(index >> 6)
                    && at == *block
                {
                    *block = BLOCK_STALE;
                }
            } else if due && at <= sample {
                // Marked, not lowered, as `take_back` does: neither earliest
                // drops to `at`, and the marked Paint's store restates the
                // entry before the frame's last settle (F-651).
                visit(node, true);
                stats.fired += 1;
                marked = true;
            } else {
                if at < *earliest {
                    *earliest = at;
                }
                if let Some(block) = block_earliest.get_mut(index >> 6)
                    && at < *block
                {
                    *block = at;
                }
            }
        }
        marked
    }

    /// `node`'s entry, when it holds one with a wake pending (and is the
    /// node mounted at its index).
    #[inline]
    pub(crate) fn pending_slot(&self, node: NodeId) -> Option<u32> {
        let slot = self.slot(node);
        (slot != NO_SLOT && self.nodes[slot as usize] == node && self.at[slot as usize] != NONE)
            .then_some(slot)
    }

    /// Test pending `slot`'s view again, as [`Self::recull`] does each
    /// entry's at the boundary (no mark): `in_view` is its node's test.
    /// For the re-cull of what a layout moved or resized (F-621).
    pub(crate) fn retest(&mut self, slot: u32, in_view: bool) {
        let index = slot as usize;
        let at = self.at[index];
        debug_assert_ne!(at, NONE, "a retest of an entry with no wake");
        self.stats.climbs += 1;
        let out = !in_view;
        if out == (self.live[index] == NONE) {
            return;
        }
        self.live[index] = if out { NONE } else { at };
        self.debug_assert_live(index);
        if out {
            if at == self.earliest {
                self.stale = true;
            }
            self.stale_block(index, at);
        } else {
            if at < self.earliest {
                self.earliest = at;
            }
            self.lower_block(index, at);
        }
    }

    /// Test pending `slot`'s view again after a scroll (F-630), as
    /// [`Self::retest`] does, except that an entry back in view whose wake
    /// is due at the sample `due` (a sampled frame's) stays culled: it
    /// returns true, and its caller marks its Paint and takes it back
    /// ([`Self::take_back`]), as [`Self::recull`] marks such an entry.
    #[inline]
    pub(crate) fn retest_owing(&mut self, slot: u32, in_view: bool, due: Option<i64>) -> bool {
        let index = slot as usize;
        if in_view && self.live[index] == NONE && due.is_some_and(|sample| self.at[index] <= sample)
        {
            self.stats.climbs += 1;
            return true;
        }
        self.retest(slot, in_view);
        false
    }

    /// Take `slot`, back in view and due ([`Self::retest_owing`]), live
    /// again: its caller marks its Paint, which stores its next wake, so
    /// the earliest is left as [`Self::recull`] leaves it (F-630). Marked,
    /// not lowered: neither the earliest nor the block's earliest drops to
    /// the entry's wake, so until its Paint's store the entry may sit below
    /// its block's earliest, and a settle in between leaves it out
    /// ([`Self::resettle`]); the store puts it back (F-651).
    #[inline]
    pub(crate) fn take_back(&mut self, slot: u32) {
        let index = slot as usize;
        debug_assert_eq!(self.live[index], NONE, "a take back of a live entry");
        self.live[index] = self.at[index];
        self.stats.fired += 1;
        self.debug_assert_live(index);
    }

    /// The pending entries in view whose wake is due within `within`
    /// nanoseconds of the last sampled frame's sample, `sample` (a refresh
    /// period): the nodes that ask for every frame, one that asks a little
    /// after each sample included (its wake rounds up to the next present).
    pub(crate) fn due_nodes(&self, sample: i64, within: i64) -> Vec<NodeId> {
        #[cfg(debug_assertions)]
        {
            debug_assert_eq!(self.block_earliest.len(), self.live.len() / 64);
            for index in 0..self.live.len() {
                self.debug_assert_live(index);
            }
        }
        let by = sample.saturating_add(within);
        // `by` saturates to `NONE` itself: an entry not live stays out.
        (self.live.iter().zip(&self.nodes))
            .filter(|&(&live, _)| live != NONE && live <= by)
            .map(|(_, &node)| node)
            .collect()
    }
}

/// [`Wakes::fire`]'s scan of one block of 64 live wakes at `sample`,
/// branch-free: the due entries as the bits of a mask (bit `i`, entry
/// `i`), and the earliest wake after the sample, or [`NONE`]. `sample` is
/// below [`NONE`], which an entry with no wake or culled holds, so such
/// an entry is never due. Out of line, a leaf: inlined, its vector
/// registers and spill space were saved and restored by the boundary on
/// every frame with a wake pending, a table of one wake's included
/// (`core/paint_wake_frame`, F-621).
#[inline(never)]
fn scan_block(live: &[i64; 64], sample: i64) -> (u64, i64) {
    debug_assert!(sample < NONE, "a sample at no-wake would fire them all");
    let mut due = 0u64;
    let mut rest = NONE;
    for (bit, &live) in live.iter().enumerate() {
        due |= u64::from(live <= sample) << bit;
        rest = rest.min(if live > sample { live } else { NONE });
    }
    (due, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32) -> NodeId {
        NodeId::for_test(index)
    }

    /// Store `ask` at `slot` as `store_wake` does: an entry that turns
    /// pending is culled by its view test, `in_view`.
    fn put(wakes: &mut Wakes, slot: u32, ask: i64, in_view: bool) -> i8 {
        let turn = wakes.store(slot, ask);
        if turn > 0 {
            wakes.cull_pending(slot, in_view);
        }
        turn
    }

    /// A table with `count` entries, for nodes 1 to `count`.
    fn table(count: u32) -> Wakes {
        let mut wakes = Wakes::new(8);
        for k in 1..=count {
            wakes.add(node(k));
        }
        wakes
    }

    #[test]
    fn stores_keep_the_earliest_exact() {
        let mut wakes = table(2);
        let (a, b) = (wakes.slot(node(1)), wakes.slot(node(2)));
        assert_eq!(put(&mut wakes, a, 50, true), 1);
        assert_eq!(put(&mut wakes, b, 30, true), 1);
        assert_eq!((wakes.earliest(), wakes.pending), (30, 2));
        // The minimum raised: owed, then exact.
        assert_eq!(put(&mut wakes, b, 70, true), 0);
        assert!(wakes.stale);
        assert_eq!(wakes.earliest(), 50);
        wakes.settle();
        assert_eq!(wakes.earliest, 50);
        // Cleared, and the other culled at its turn to pending.
        assert_eq!(put(&mut wakes, a, NONE, true), -1);
        assert_eq!(put(&mut wakes, a, 10, false), 1);
        wakes.settle();
        assert_eq!((wakes.earliest, wakes.pending), (70, 2));
    }

    #[test]
    fn fire_marks_the_due_and_keeps_the_rest() {
        let mut wakes = table(3);
        for k in 0..3 {
            put(&mut wakes, k, i64::from(k) * 10, true);
        }
        assert!(wakes.due(10));
        let mut marked = Vec::new();
        wakes.fire(10, |node| marked.push(node));
        assert_eq!(marked, [node(1), node(2)]);
        assert_eq!(wakes.earliest, 20);
        assert_eq!(wakes.at, [0, 10, 20], "fire restates, never clears");
    }

    /// Every node of the window may hold an entry without a grow: the
    /// lists are reserved for the window's nodes, past 256 too.
    #[test]
    fn a_window_reserves_an_entry_for_each_node() {
        let mut wakes = Wakes::new(300);
        let caps = |w: &Wakes| {
            (
                w.nodes.capacity(),
                w.at.capacity(),
                w.live.capacity(),
                w.block_earliest.capacity(),
            )
        };
        let reserved = caps(&wakes);
        assert!(
            reserved.0 >= 300 && reserved.1 >= 300 && reserved.2 >= 300 && reserved.3 >= 300 / 64
        );
        for k in 1..=300 {
            wakes.add(node(k));
        }
        assert_eq!(caps(&wakes), reserved, "no list grew");
    }

    #[test]
    fn remove_moves_the_last_entry_in() {
        let mut wakes = table(2);
        let slot = wakes.slot(node(1));
        put(&mut wakes, slot, 5, true);
        wakes.remove(node(1));
        assert_eq!((wakes.slot(node(1)), wakes.slot(node(2))), (NO_SLOT, 0));
        assert_eq!((wakes.pending, wakes.earliest()), (0, NONE));
        // A node that holds no entry: nothing moves.
        wakes.remove(node(5));
        assert_eq!(wakes.nodes, [node(2)]);
    }

    /// F-621: a culled entry does not fire however due, and keeps its
    /// wake; back in view, it is live again and fires.
    #[test]
    fn a_culled_due_entry_does_not_fire() {
        let mut wakes = table(2);
        let (a, b) = (wakes.slot(node(1)), wakes.slot(node(2)));
        put(&mut wakes, a, 10, true);
        put(&mut wakes, b, 20, false);
        assert_eq!(wakes.live, [10, NONE]);
        let mut marked = Vec::new();
        wakes.fire(30, |node| marked.push(node));
        assert_eq!(marked, [node(1)], "the culled one waits");
        assert_eq!(wakes.at, [10, 20], "and keeps its wake");
        assert_eq!(wakes.store(b, 25), 0);
        assert_eq!(
            wakes.live,
            [10, NONE],
            "a new wake while culled stays culled"
        );
        wakes.retest(b, true);
        assert_eq!(wakes.live, [10, 25]);
        marked.clear();
        wakes.fire(30, |node| marked.push(node));
        assert_eq!(marked, [node(1), node(2)]);
    }

    /// F-621: a removal moves the last entry's live wake (here none:
    /// it is culled) into the freed slot with its wake.
    #[test]
    fn remove_keeps_the_live_wakes_aligned() {
        let mut wakes = table(3);
        put(&mut wakes, 0, 5, true);
        put(&mut wakes, 1, 15, true);
        put(&mut wakes, 2, 25, false);
        wakes.remove(node(1));
        assert_eq!(wakes.nodes, [node(3), node(2)]);
        assert_eq!(
            (&wakes.at[..], &wakes.live[..]),
            (&[25, 15][..], &[NONE, 15][..])
        );
        assert!(wakes.is_culled(0) && !wakes.is_culled(1));
        assert_eq!(wakes.earliest(), 15, "the removed one held it");
        let mut marked = Vec::new();
        wakes.fire(30, |node| marked.push(node));
        assert_eq!(marked, [node(2)]);
    }

    /// F-621: the fire scan's blocks of 64 and its short tail: due
    /// entries on both sides of each block's edges and in the tail fire in
    /// entry order, a culled due one does not, and the earliest of the
    /// rest is the minimum over every block (here in the first one).
    #[test]
    fn fire_marks_due_wakes_across_blocks_in_order() {
        const DUE: [u32; 6] = [0, 63, 64, 127, 128, 139];
        let mut wakes = Wakes::new(140);
        for k in 1..=140 {
            wakes.add(node(k));
        }
        for slot in 0..140u32 {
            let at = match slot {
                _ if DUE.contains(&slot) => 5,
                30 => 500,
                _ => 1_000 + i64::from(slot),
            };
            put(&mut wakes, slot, at, slot != 100);
        }
        put(&mut wakes, 100, NONE, true);
        put(&mut wakes, 100, 3, false);
        let mut marked = Vec::new();
        wakes.fire(5, |node| marked.push(node));
        assert_eq!(
            marked,
            DUE.map(|slot| node(slot + 1)),
            "in entry order, the culled one waits"
        );
        assert_eq!(wakes.earliest, 500, "the rest's, in the first block");
    }

    /// F-621: a table of whole blocks only (64 and 128 entries) has an
    /// empty tail: the blocks alone mark each due entry once, in entry
    /// order, a culled due one waits, and the earliest of the rest is the
    /// last block's.
    #[test]
    fn fire_over_whole_blocks_only_marks_each_due_once() {
        for count in [64u32, 128] {
            let due: Vec<u32> = [0, 63, 64, 127]
                .into_iter()
                .filter(|&slot| slot < count)
                .collect();
            let (culled, low) = (count - 24, count - 14);
            let mut wakes = Wakes::new(count as usize);
            for k in 1..=count {
                wakes.add(node(k));
            }
            for slot in 0..count {
                let at = match slot {
                    _ if due.contains(&slot) => 5,
                    _ if slot == low => 500,
                    _ => 1_000 + i64::from(slot),
                };
                put(&mut wakes, slot, at, slot != culled);
            }
            put(&mut wakes, culled, NONE, true);
            put(&mut wakes, culled, 3, false);
            let mut marked = Vec::new();
            wakes.fire(5, |node| marked.push(node));
            let expected: Vec<NodeId> = due.iter().map(|&slot| node(slot + 1)).collect();
            assert_eq!(marked, expected, "{count}: each once, in entry order");
            assert_eq!(wakes.stats.fired, due.len() as u64, "{count}");
            assert_eq!(
                wakes.earliest, 500,
                "{count}: the rest's, in the last block"
            );
        }
    }

    /// F-621: a fired wake its Paint restates is due again: the
    /// earliest the fire set (the rest's) drops back to it.
    #[test]
    fn a_restated_fired_wake_is_due_again() {
        let mut wakes = table(2);
        let (a, b) = (wakes.slot(node(1)), wakes.slot(node(2)));
        put(&mut wakes, a, 10, true);
        put(&mut wakes, b, 50, true);
        wakes.fire(10, |_| {});
        assert_eq!(wakes.earliest, 50, "the rest's");
        assert_eq!(wakes.store(a, 10), 0, "a restate");
        assert_eq!(wakes.earliest, 10);
        assert!(wakes.due(11));
    }

    /// F-630: the scroll log lists the nodes of the changes since the
    /// last test, one per change, up to two; more are `None`. A node that
    /// changed twice is listed at its last change.
    #[test]
    fn the_scroll_log_lists_the_last_two_changes() {
        let mut wakes = table(0);
        assert_eq!(wakes.scrolled_since(0), Some([NO_PORT; SCROLL_LOG]));
        wakes.note_scroll(node(3), 1);
        assert_eq!(wakes.scrolled_since(1), Some([3, NO_PORT]));
        wakes.note_scroll(node(5), 2);
        assert_eq!(wakes.scrolled_since(2), Some([3, 5]));
        wakes.note_scroll(node(7), 3);
        assert_eq!(wakes.scrolled_since(3), None, "three changes");
        wakes.seen_epoch = 1;
        assert_eq!(wakes.scrolled_since(3), Some([5, 7]));
        wakes.seen_epoch = 3;
        assert_eq!(wakes.scrolled_since(3), Some([NO_PORT; SCROLL_LOG]));
        // Node 9 changed twice (to 4 and 5), logged once, at 5: change
        // 4's slot keeps change 2's node, 5, an extra walk.
        wakes.note_scroll(node(9), 5);
        assert_eq!(wakes.scrolled_since(5), Some([5, 9]));
    }

    /// F-630: a retest after a scroll takes an entry back in view live,
    /// unless its wake is due at a sampled frame's sample: that one stays
    /// culled (owed) until its caller takes it back, which fires it.
    #[test]
    fn a_due_entry_back_in_view_is_owed_until_taken_back() {
        let mut wakes = table(3);
        put(&mut wakes, 0, 10, false);
        put(&mut wakes, 1, 50, false);
        put(&mut wakes, 2, 40, true);
        assert!(
            !wakes.retest_owing(0, false, Some(20)),
            "out, due: not owed"
        );
        assert_eq!(wakes.live[0], NONE, "out: culled");
        assert!(!wakes.retest_owing(0, true, None), "unsampled: back");
        assert_eq!((wakes.live[0], wakes.earliest), (10, 10));
        put(&mut wakes, 0, NONE, true);
        put(&mut wakes, 0, 10, false);
        wakes.settle();
        assert!(!wakes.retest_owing(1, true, Some(20)), "not due: back");
        assert_eq!((wakes.live[1], wakes.earliest), (50, 40));
        assert!(wakes.retest_owing(0, true, Some(20)), "due: owed");
        assert_eq!(wakes.live[0], NONE, "owed: still culled");
        assert!(!wakes.retest_owing(2, false, Some(20)), "out");
        assert!(wakes.stale, "the earliest left");
        let fired = wakes.stats.fired;
        wakes.take_back(0);
        assert_eq!((wakes.live[0], wakes.stats.fired), (10, fired + 1));
        assert_eq!(wakes.stats.climbs, 5 + 4, "five turns, four retests");
    }

    /// F-621: a sample capped just below no-wake fires every live wake
    /// and never an entry with none or culled; the due list's bound, which
    /// saturates to no-wake, leaves them out too.
    #[test]
    fn a_capped_sample_fires_only_live_wakes() {
        let mut wakes = table(3);
        let cap = NONE - 1;
        put(&mut wakes, 0, cap, true);
        put(&mut wakes, 1, 7, false);
        let mut marked = Vec::new();
        wakes.fire(cap, |node| marked.push(node));
        assert_eq!(marked, [node(1)]);
        assert_eq!(wakes.earliest, NONE);
        assert_eq!(wakes.due_nodes(cap, 1_000), [node(1)]);
    }

    /// F-633: whole blocks whose earliest wake is past the sample are skipped
    /// by `fire`, preserving exact firing order and keeping `earliest` exact
    /// from skipped blocks too.
    #[test]
    fn fire_skips_blocks_with_nothing_due_and_keeps_earliest() {
        let mut wakes = table(260);
        for slot in 0..260u32 {
            let (at, in_view) = match slot {
                12 => (500, true),
                70 => (10, true),
                150 => (300, true),
                192..256 => (5, false), // block 3: all culled -> NONE
                258 => (8, true),       // tail: due
                _ => (1_000 + i64::from(slot), true),
            };
            put(&mut wakes, slot, at, in_view);
        }
        wakes.assert_blocks();
        assert_eq!(wakes.block_earliest, [500, 10, 300, NONE]);
        let mut marked = Vec::new();
        wakes.fire(10, |node| marked.push(node));
        assert_eq!(marked, [node(71), node(259)], "exact entry order");
        assert_eq!(
            wakes.blocks_scanned, 1,
            "only block 1 scanned; blocks 0, 2, 3 skipped"
        );
        assert_eq!(
            wakes.earliest, 300,
            "the rest's earliest, from skipped block 2"
        );
        assert_eq!(wakes.block_earliest, [500, 1_064, 300, NONE]);
        // Simulate Paint restating the fired entries.
        assert_eq!(wakes.store(70, 10), 0);
        assert_eq!(wakes.store(258, 8), 0);
        wakes.assert_blocks();
        assert_eq!(wakes.block_earliest[1], 10);
        assert_eq!(wakes.earliest, 8);
    }

    /// F-633: raising, clearing, or culling a block's minimum marks only that
    /// block stale; the next `fire` scans and heals it, and later fires skip
    /// it again without keeping a stale lower bound in `earliest`.
    #[test]
    fn stale_block_is_healed_on_fire_and_skipped_after() {
        let mut wakes = table(128);
        for slot in 0..128u32 {
            let at = match slot {
                0 => 10,
                64 => 500,
                65 => 800,
                66 => 900,
                _ => 5_000,
            };
            put(&mut wakes, slot, at, true);
        }
        assert_eq!(wakes.block_earliest, [10, 500]);
        // Raise slot 64 (block 1's minimum, NOT global minimum 10):
        // self.stale stays false, block 1 becomes BLOCK_STALE.
        assert_eq!(wakes.store(64, 1_200), 0);
        assert!(!wakes.stale);
        assert_eq!(wakes.block_earliest[1], BLOCK_STALE);

        let mut marked = Vec::new();
        wakes.fire(10, |n| marked.push(n));
        assert_eq!(marked, [node(1)]);
        assert_eq!(wakes.blocks_scanned, 2, "block 0 due, block 1 healed");
        assert_eq!(wakes.block_earliest[1], 800);
        assert_eq!(wakes.earliest, 800, "exact, not stale 500");

        // Restate slot 0: next fire skips healed block 1.
        assert_eq!(wakes.store(0, 10), 0);
        wakes.assert_blocks();
        marked.clear();
        wakes.fire(10, |n| marked.push(n));
        assert_eq!(marked, [node(1)]);
        assert_eq!(wakes.blocks_scanned, 3, "block 1 skipped now");
        assert_eq!(wakes.earliest, 800);

        // Clear slot 65 (new block 1 minimum) -> stale, healed to 900.
        assert_eq!(wakes.store(0, 10), 0);
        assert_eq!(wakes.store(65, NONE), -1);
        assert_eq!(wakes.block_earliest[1], BLOCK_STALE);
        wakes.fire(10, |_| {});
        assert_eq!(wakes.blocks_scanned, 5, "block 0 + stale block 1");
        assert_eq!(wakes.block_earliest[1], 900);
        assert_eq!(wakes.earliest, 900);

        // Cull slot 66 via retest -> stale, healed to 1_200 (slot 64); uncull lowers it.
        assert_eq!(wakes.store(0, 10), 0);
        wakes.retest(66, false);
        assert_eq!(wakes.block_earliest[1], BLOCK_STALE);
        wakes.fire(10, |_| {});
        assert_eq!(wakes.block_earliest[1], 1_200);
        assert_eq!(wakes.earliest, 1_200);
        assert_eq!(wakes.store(0, 10), 0);
        wakes.retest(66, true);
        assert_eq!(wakes.block_earliest[1], 900);
        wakes.assert_blocks();
        wakes.fire(10, |_| {});
        assert_eq!(wakes.blocks_scanned, 8, "only block 0 scanned");
        assert_eq!(wakes.earliest, 900);

        // Whole recull: culling slot 66 marks block 1 stale; unculling lowers.
        assert_eq!(wakes.store(0, 10), 0);
        wakes.recull(1, false, 10, |n, _| n != node(67));
        assert_eq!(wakes.block_earliest[1], BLOCK_STALE);
        wakes.fire(10, |_| {});
        assert_eq!(wakes.block_earliest[1], 1_200);
        assert_eq!(wakes.store(0, 10), 0);
        wakes.recull(2, false, 10, |_, _| true);
        assert_eq!(wakes.block_earliest[1], 900);
        wakes.assert_blocks();
    }

    /// F-633: crossing the 64-entry boundary in `add` captures existing wakes
    /// into the new block's earliest, and shrinking back in `remove` drops it.
    #[test]
    fn add_and_remove_across_block_boundary_keep_blocks_aligned() {
        let mut wakes = table(63);
        put(&mut wakes, 10, 50, true);
        put(&mut wakes, 62, 20, true);
        assert!(wakes.block_earliest.is_empty());

        wakes.add(node(64));
        assert_eq!(wakes.block_earliest, [20]);
        wakes.assert_blocks();

        // Add a 65th node in the tail due at 5: firing at 5 skips block 0.
        wakes.add(node(65));
        put(&mut wakes, 64, 5, true);
        let mut marked = Vec::new();
        wakes.fire(5, |n| marked.push(n));
        assert_eq!(marked, [node(65)]);
        assert_eq!(wakes.blocks_scanned, 0, "block 0 skipped");
        assert_eq!(wakes.earliest, 20);
        assert_eq!(wakes.store(64, 5), 0);

        // Removing the tail node keeps block 0.
        wakes.remove(node(65));
        assert_eq!(wakes.block_earliest, [20]);
        wakes.assert_blocks();

        // Removing a node drops length 64 -> 63: block 0 is popped.
        wakes.remove(node(64));
        assert!(wakes.block_earliest.is_empty());
        wakes.assert_blocks();
    }

    /// F-633: `remove` swapping a tail entry into a whole block lowers that
    /// block's earliest when the moved wake is earlier, and invalidates it
    /// when the removed entry held the block's earliest.
    #[test]
    fn remove_updates_or_invalidates_target_block_earliest() {
        let mut wakes = table(130);
        for slot in 0..128u32 {
            put(&mut wakes, slot, 100 + i64::from(slot), true);
        }
        // Tail slots 128 and 129:
        put(&mut wakes, 128, 250, true);
        put(&mut wakes, 129, 15, true);
        assert_eq!(wakes.block_earliest, [100, 164]);

        // Case 1: removing slot 5 (live=105) swaps in slot 129 (live=15) -> lowers block 0 to 15.
        wakes.remove(node(6));
        assert_eq!(wakes.block_earliest[0], 15);
        wakes.assert_blocks();

        // Case 2: removing the node now at slot 5 (node 130, live=15, block 0's min)
        // swaps in slot 128 (live=250 > 15) -> marks block 0 stale, healed on settle/fire.
        wakes.remove(node(130));
        assert_eq!(wakes.block_earliest[0], BLOCK_STALE);
        wakes.settle();
        assert_eq!(wakes.block_earliest[0], 100);
        assert_eq!(wakes.earliest, 100);
        wakes.assert_blocks();

        // Case 3: removed slot has NONE (culled/empty), moved tail entry is earlier than block min.
        wakes.add(node(131));
        put(&mut wakes, 128, 12, true);
        assert_eq!(wakes.store(10, NONE), -1);
        wakes.remove(node(11));
        assert_eq!(wakes.block_earliest[0], 12);
        wakes.assert_blocks();
    }

    /// F-633: `resettle` scans only stale blocks and folds exact ones directly.
    #[test]
    fn resettle_scans_only_stale_blocks_and_heals_them() {
        let mut wakes = table(192);
        for slot in 0..192u32 {
            let at = match slot {
                10 => 100,
                70 => 50,
                71 => 150,
                140 => 200,
                _ => 5_000,
            };
            put(&mut wakes, slot, at, true);
        }
        assert_eq!(wakes.block_earliest, [100, 50, 200]);
        assert_eq!(wakes.store(70, NONE), -1);
        assert!(wakes.stale);
        assert_eq!(wakes.block_earliest, [100, BLOCK_STALE, 200]);

        wakes.settle();
        assert_eq!(
            wakes.resettle_blocks_scanned, 1,
            "only stale block 1 scanned"
        );
        assert_eq!(wakes.block_earliest, [100, 150, 200]);
        assert_eq!(wakes.earliest, 100);
        wakes.assert_blocks();
    }

    /// F-633: a fired wake restated with the same timestamp (`old == ask`)
    /// lowers its block's earliest back so the next fire does not skip it.
    #[test]
    fn restate_lowers_block_earliest_after_fire() {
        let mut wakes = table(128);
        put(&mut wakes, 0, 10, true);
        for slot in 1..128u32 {
            put(&mut wakes, slot, 500 + i64::from(slot), true);
        }
        let mut marked = Vec::new();
        wakes.fire(10, |n| marked.push(n));
        assert_eq!(marked, [node(1)]);
        assert_eq!(wakes.block_earliest[0], 501);
        // Restate identical value: `old == ask`.
        assert_eq!(wakes.store(0, 10), 0);
        assert_eq!(wakes.block_earliest[0], 10);
        wakes.assert_blocks();

        marked.clear();
        wakes.fire(10, |n| marked.push(n));
        assert_eq!(marked, [node(1)], "re-fired, not skipped");
        assert_eq!(wakes.blocks_scanned, 2, "block 1 skipped both times");
    }

    /// F-633: a wake at `i64::MIN` (which shares `BLOCK_STALE`'s bit pattern)
    /// is never skipped and settles to `i64::MIN`.
    #[test]
    fn block_earliest_handles_i64_min_wake() {
        let mut wakes = table(128);
        for slot in 0..128u32 {
            put(
                &mut wakes,
                slot,
                if slot == 64 { i64::MIN } else { 500 },
                true,
            );
        }
        let mut marked = Vec::new();
        wakes.fire(i64::MIN, |n| marked.push(n));
        assert_eq!(marked, [node(65)]);
        assert_eq!(wakes.blocks_scanned, 1, "block 0 skipped, block 1 scanned");
        assert_eq!(wakes.earliest, 500);
        assert_eq!(wakes.store(64, i64::MIN), 0);
        assert_eq!(wakes.earliest, i64::MIN);
        wakes.stale = true;
        wakes.settle();
        assert_eq!(wakes.earliest, i64::MIN);
        assert_eq!(wakes.block_earliest, [500, i64::MIN]);
    }

    /// SplitMix64 PRNG for deterministic differential tests (F-636).
    struct Rng(u64);

    impl Rng {
        const fn new(seed: u64) -> Self {
            Self(seed)
        }

        const fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn range(&mut self, upper: usize) -> usize {
            (self.next_u64() % upper as u64) as usize
        }

        fn wake_time(&mut self) -> i64 {
            match self.range(12) {
                0..=1 => NONE,
                2 => i64::MIN,
                3..=5 => (self.range(40) as i64) * 10,
                6..=8 => 1_000 + (self.range(50) as i64) * 100,
                _ => 100_000 + (self.range(20) as i64) * 1_000,
            }
        }
    }

    #[derive(Default)]
    struct RandomWakeTotals {
        blocks_possible: u64,
        blocks_scanned: u64,
        fires: u64,
        marked: u64,
        /// Times the table grew across 64, 128 and 192 entries (a block
        /// earliest pushed) and shrank back across them (one popped).
        grew_across: [u32; 3],
        shrank_across: [u32; 3],
        /// Take-backs in the frame's order: take back, settle, store
        /// (`Phases::wakes_after_props`, then the post-Props Paint).
        product_order: u32,
        /// Of those, the settles that recomputed the earliest and left the
        /// marked entry out (it sat below its block's earliest; F-651).
        marked_left_out: u32,
    }

    /// The block boundaries the random table test crosses.
    const BOUNDARIES: [usize; 3] = [64, 128, 192];
    /// The random table test's largest table: adds stop here.
    const MAX_ENTRIES: usize = 216;

    struct RandomWakeSim {
        seed: u64,
        rng: Rng,
        wakes: Wakes,
        /// Reference table mirroring `(node, at, in_view)` in exact slot order.
        model: Vec<(NodeId, i64, bool)>,
        next_id: u32,
    }

    impl RandomWakeSim {
        /// A table of `start` entries (`start / 64` whole blocks and a tail).
        fn new(seed: u64, start: usize) -> Self {
            let mut sim = Self {
                seed,
                rng: Rng::new(seed),
                wakes: Wakes::new(256),
                model: Vec::new(),
                next_id: 1,
            };
            sim.add_entries(start);
            sim
        }

        fn add_entries(&mut self, count: usize) {
            for _ in 0..count {
                let id = node(self.next_id);
                self.next_id += 1;
                self.wakes.add(id);
                let slot = self.model.len() as u32;
                let ask = self.rng.wake_time();
                let in_view = self.rng.range(4) != 0;
                if ask != NONE {
                    put(&mut self.wakes, slot, ask, in_view);
                }
                self.model.push((id, ask, in_view));
            }
        }

        fn step_recull(&mut self, step: usize) {
            let due = self.rng.range(2) == 0;
            let sample = (self.rng.range(60) as i64) * 100;
            let mut new_views = Vec::with_capacity(self.model.len());
            for &(_, _, old_view) in &self.model {
                let v = if self.rng.range(4) == 0 {
                    !old_view
                } else {
                    old_view
                };
                new_views.push(v);
            }
            let mut marked = Vec::new();
            self.wakes.recull(step as u64, due, sample, |n, mark| {
                let slot = self.model.iter().position(|e| e.0 == n).expect("in model");
                if mark {
                    marked.push(slot);
                    true
                } else {
                    new_views[slot]
                }
            });
            let mut expected_marked = Vec::new();
            for (i, entry) in self.model.iter_mut().enumerate() {
                if entry.1 == NONE {
                    continue;
                }
                let was_in = entry.2;
                let now_in = new_views[i];
                entry.2 = now_in;
                if !was_in && now_in && due && entry.1 <= sample {
                    expected_marked.push(i);
                }
            }
            assert_eq!(
                marked, expected_marked,
                "seed={:#x} step={step}: recull marked mismatch",
                self.seed
            );
            for slot in marked {
                let next_ask = self.rng.wake_time();
                let turn = self.wakes.store(slot as u32, next_ask);
                assert!(turn <= 0);
                self.model[slot].1 = next_ask;
            }
            self.wakes.settle();
        }

        fn step_fire(&mut self, step: usize, totals: &mut RandomWakeTotals) {
            let sample = match self.rng.range(4) {
                0 => (self.rng.range(5) as i64) * 10,
                1 => (self.rng.range(40) as i64) * 10,
                2 => 1_000 + (self.rng.range(30) as i64) * 100,
                _ => 50_000,
            };
            let before_blocks = self.wakes.blocks_scanned;
            let mut marked = Vec::new();
            self.wakes.fire(sample, |n| marked.push(n));
            totals.fires += 1;
            totals.blocks_possible += (self.model.len() / 64) as u64;
            totals.blocks_scanned += self.wakes.blocks_scanned - before_blocks;

            let mut expected_marked = Vec::new();
            let mut expected_rest = NONE;
            for &(id, at, in_view) in &self.model {
                let live = if at != NONE && in_view { at } else { NONE };
                if live <= sample {
                    expected_marked.push(id);
                } else {
                    expected_rest = expected_rest.min(live);
                }
            }
            assert_eq!(
                marked, expected_marked,
                "seed={:#x} step={step} sample={sample}: fire order/set mismatch",
                self.seed
            );
            assert_eq!(
                self.wakes.earliest, expected_rest,
                "seed={:#x} step={step} sample={sample}: post-fire rest mismatch",
                self.seed
            );
            totals.marked += marked.len() as u64;

            for id in marked {
                let slot = self.wakes.slot(id) as usize;
                let next_ask = if self.rng.range(3) == 0 {
                    self.model[slot].1 // restate
                } else {
                    self.rng.wake_time()
                };
                let turn = self.wakes.store(slot as u32, next_ask);
                assert!(turn <= 0);
                self.model[slot].1 = next_ask;
            }
            self.wakes.settle();
        }

        fn step_op(&mut self, step: usize, totals: &mut RandomWakeTotals) {
            match self.rng.range(10) {
                0 if self.model.len() < MAX_ENTRIES => {
                    let count = (1 + self.rng.range(8)).min(MAX_ENTRIES - self.model.len());
                    self.add_entries(count);
                }
                1 if !self.model.is_empty() => {
                    let count = (1 + self.rng.range(8)).min(self.model.len());
                    for _ in 0..count {
                        let idx = self.rng.range(self.model.len());
                        let (id, _, _) = self.model.swap_remove(idx);
                        self.wakes.remove(id);
                    }
                }
                2..=3 if !self.model.is_empty() => {
                    let idx = self.rng.range(self.model.len());
                    let old = self.model[idx].1;
                    let ask = if self.rng.range(4) == 0 {
                        old
                    } else {
                        self.rng.wake_time()
                    };
                    let in_view = self.rng.range(3) != 0;
                    let turn = self.wakes.store(idx as u32, ask);
                    if turn > 0 {
                        self.wakes.cull_pending(idx as u32, in_view);
                        self.model[idx].2 = in_view;
                    }
                    self.model[idx].1 = ask;
                }
                4 if !self.model.is_empty() => {
                    let idx = self.rng.range(self.model.len());
                    if self.model[idx].1 != NONE {
                        let in_view = self.rng.range(2) == 0;
                        self.wakes.retest(idx as u32, in_view);
                        self.model[idx].2 = in_view;
                    }
                }
                5 => self.step_recull(step),
                6 if !self.model.is_empty() => {
                    let idx = self.rng.range(self.model.len());
                    if self.model[idx].1 != NONE {
                        let in_view = self.rng.range(2) == 0;
                        let sample = (self.rng.range(60) as i64) * 100;
                        let owed = self.wakes.retest_owing(idx as u32, in_view, Some(sample));
                        let expected_owed =
                            !self.model[idx].2 && in_view && self.model[idx].1 <= sample;
                        assert_eq!(
                            owed, expected_owed,
                            "seed={:#x} step={step}: retest_owing mismatch",
                            self.seed
                        );
                        self.model[idx].2 = in_view;
                        if owed {
                            self.wakes.take_back(idx as u32);
                            let next_ask = self.rng.wake_time();
                            let turn = self.wakes.store(idx as u32, next_ask);
                            assert!(turn <= 0);
                            self.model[idx].1 = next_ask;
                        }
                        self.wakes.settle();
                    }
                }
                7 => self.step_take_back_in_frame_order(step, totals),
                _ => self.step_fire(step, totals),
            }
        }

        /// A scroll take-back in the frame's order (F-651): Props' re-cull
        /// takes a culled entry back owed, `Phases::wakes_after_props`
        /// settles, then the post-Props Paint stores its next wake. The
        /// other take-backs (`step_op`'s 6) store before they settle. A
        /// culled entry whose wake is below its block's earliest is picked
        /// when there is one: that settle leaves the marked entry out.
        fn step_take_back_in_frame_order(&mut self, step: usize, totals: &mut RandomWakeTotals) {
            let whole = self.model.len() & !63;
            let mut culled = Vec::new();
            let mut below = Vec::new();
            for (index, &(_, at, in_view)) in self.model.iter().enumerate() {
                if at == NONE || in_view {
                    continue;
                }
                culled.push(index);
                if index < whole {
                    let block = self.wakes.block_earliest[index >> 6];
                    if block != BLOCK_STALE && at < block {
                        below.push(index);
                    }
                }
            }
            let pool = if below.is_empty() { culled } else { below };
            if pool.is_empty() {
                return;
            }
            let idx = pool[self.rng.range(pool.len())];
            let at = self.model[idx].1;
            // A sample its wake is due at.
            let sample = at.max(0) + (self.rng.range(10) as i64) * 100;
            assert!(
                self.wakes.retest_owing(idx as u32, true, Some(sample)),
                "seed={:#x} step={step}: a culled due entry back in view is owed",
                self.seed
            );
            self.model[idx].2 = true;
            self.wakes.take_back(idx as u32);
            // The settle is owed half the time (a cull in the same frame
            // may have staled the earliest).
            if self.rng.range(2) == 0 {
                self.wakes.stale = true;
            }
            let scans = self.wakes.stats.scans;
            self.wakes.settle();
            totals.product_order += 1;
            if self.wakes.stats.scans > scans && self.wakes.earliest > at {
                totals.marked_left_out += 1;
            }
            let next_ask = if self.rng.range(3) == 0 {
                at // restate
            } else {
                self.rng.wake_time()
            };
            let turn = self.wakes.store(idx as u32, next_ask);
            assert!(turn <= 0);
            self.model[idx].1 = next_ask;
            self.wakes.settle();
        }

        fn check_invariants(&mut self, step: usize) {
            self.wakes.assert_blocks();
            let ref_pending = self.model.iter().filter(|e| e.1 != NONE).count() as u32;
            assert_eq!(
                self.wakes.pending, ref_pending,
                "seed={:#x} step={step}: pending mismatch",
                self.seed
            );
            let ref_earliest = self
                .model
                .iter()
                .map(|&(_, at, in_view)| if at != NONE && in_view { at } else { NONE })
                .fold(NONE, i64::min);
            assert_eq!(
                self.wakes.earliest(),
                ref_earliest,
                "seed={:#x} step={step}: earliest() mismatch",
                self.seed
            );
            if step.is_multiple_of(10) {
                self.wakes.settle();
                assert_eq!(
                    self.wakes.earliest, ref_earliest,
                    "seed={:#x} step={step}: settled earliest mismatch",
                    self.seed
                );
                let probe = (self.rng.range(40) as i64) * 50;
                let within = 1_000;
                let by = probe.saturating_add(within);
                let ref_due: Vec<NodeId> = self
                    .model
                    .iter()
                    .filter_map(|&(id, at, in_view)| {
                        let live = if at != NONE && in_view { at } else { NONE };
                        (live != NONE && live <= by).then_some(id)
                    })
                    .collect();
                assert_eq!(
                    self.wakes.due_nodes(probe, within),
                    ref_due,
                    "seed={:#x} step={step}: due_nodes mismatch",
                    self.seed
                );
            }
        }
    }

    /// F-636: seeded random differential test comparing `Wakes` (block-skip
    /// fire scan and block-accelerated resettle) against a brute-force linear
    /// reference across random adds, removes, stores, restates, retests,
    /// whole reculls, scroll take-backs (restated before a settle, or in the
    /// frame's order with a settle between) and fires spanning 0..=216
    /// entries (`MAX_ENTRIES`), half the seeds starting at 60 entries and
    /// two at 190, so each of 64, 128 and 192 is crossed both ways (F-651).
    #[test]
    fn block_skip_matches_plain_scan_on_random_operations() {
        const SEEDS: [(u64, usize); 8] = [
            (0x6330_0001, 140),
            (0x6330_0002, 60),
            (0x6330_0003, 190),
            (0x6330_0004, 60),
            (0x6330_0005, 140),
            (0x6330_0006, 60),
            (0x6330_0007, 190),
            (0x6330_0008, 60),
        ];
        let mut totals = RandomWakeTotals::default();

        for (seed, start) in SEEDS {
            let mut sim = RandomWakeSim::new(seed, start);
            let mut prev_len = sim.model.len();
            for step in 0..500usize {
                sim.step_op(step, &mut totals);
                let len = sim.model.len();
                assert!(
                    len <= MAX_ENTRIES,
                    "seed={seed:#x} step={step}: {len} entries"
                );
                for (at, &boundary) in BOUNDARIES.iter().enumerate() {
                    if prev_len < boundary && len >= boundary {
                        totals.grew_across[at] += 1;
                    } else if prev_len >= boundary && len < boundary {
                        totals.shrank_across[at] += 1;
                    }
                }
                prev_len = len;
                sim.check_invariants(step);
            }
        }

        // Positive controls: block-skip actually skipped blocks and boundaries were crossed.
        assert!(totals.fires > 200, "fires ran: {}", totals.fires);
        assert!(totals.marked > 200, "wakes fired: {}", totals.marked);
        assert!(
            totals.blocks_scanned < totals.blocks_possible,
            "block skip spared scans: scanned={} possible={}",
            totals.blocks_scanned,
            totals.blocks_possible
        );
        // Each boundary is crossed both ways: a block earliest is pushed
        // and popped at each (F-651).
        for (at, boundary) in BOUNDARIES.into_iter().enumerate() {
            assert!(
                totals.grew_across[at] > 0 && totals.shrank_across[at] > 0,
                "table crossed {boundary} entries: grew {} shrank {}",
                totals.grew_across[at],
                totals.shrank_across[at]
            );
        }
        // The frame's order ran, and its settle left a marked entry out.
        assert!(
            totals.product_order > 100,
            "take-backs in the frame's order: {}",
            totals.product_order
        );
        assert!(
            totals.marked_left_out > 5,
            "settles that left a marked entry out: {}",
            totals.marked_left_out
        );
    }
}
