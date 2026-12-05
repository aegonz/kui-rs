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
//! frame when its wake is due.
//!
//! Times are nanoseconds from the window's base instant
//! ([`crate::time::PaintTime`]), signed (a test clock may sample before
//! it); [`NONE`] is no wake. All on the window's UI thread: no lock and no
//! atomic.
//!
//! [`NodeFlags::WAKES`]: crate::node::NodeFlags::WAKES

use crate::layout::Size;
use crate::node::NodeId;

/// No wake.
pub(crate) const NONE: i64 = crate::time::NO_WAKE;

/// A node with no wake entry ([`Wakes::slot`]).
pub(crate) const NO_SLOT: u32 = u32::MAX;

/// The wake table's counts so far (tests and the timing tool read them).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeStats {
    /// Stores: Paints of a `WAKES` node.
    pub stores: u64,
    /// View tests (`node_in_view` climbs): one when a wake turns pending,
    /// one per pending entry when the view or a scroll moves.
    pub climbs: u64,
    /// Paints marked by due wakes.
    pub fired: u64,
    /// Scans of the table at a boundary (a wake was due, or the earliest
    /// was owed).
    pub scans: u64,
    /// Asks from a node mounted without `WAKES`, dropped (a debug build
    /// stops at the first).
    pub dropped: u64,
}

/// The window's wake entries and their earliest pending time (boxed in
/// `Tree`).
#[derive(Debug)]
pub(crate) struct Wakes {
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
    /// Each pending entry's node is out of view: its wake asks for no
    /// frame. False for an entry with no wake.
    pub(crate) culled: Vec<bool>,
    /// The earliest wake among pending entries in view, or [`NONE`];
    /// exact unless `stale`. After a fire, the earliest of those not due.
    pub(crate) earliest: i64,
    /// `earliest` is owed a recompute: an entry that held it was cleared,
    /// raised, culled or unmounted.
    pub(crate) stale: bool,
    /// Entries with a wake.
    pub(crate) pending: u32,
    /// The scroll epoch (`Tree::offset_epoch`) the cull bits were last
    /// tested at.
    pub(crate) seen_epoch: u64,
    /// The window's viewport, in points, for the view tests.
    pub(crate) viewport: Size,
    /// The viewport changed since the last whole re-cull: the next one
    /// tests every pending entry, not only those under what moved
    /// (F-621).
    pub(crate) view_stale: bool,
    pub(crate) stats: WakeStats,
}

impl Wakes {
    /// An empty table for a window of `nodes` nodes, an entry reserved
    /// for each, as the per-node lists are: no `WAKES` mount within the
    /// window's nodes allocates (25 bytes a node: 4 each for the slot and
    /// the count below, 8 each for the node and the wake, 1 for the cull
    /// bit; 100 KiB at the default 4,096).
    pub(crate) fn new(nodes: usize) -> Self {
        Self {
            slot_of: Vec::with_capacity(nodes),
            below: Vec::with_capacity(nodes),
            nodes: Vec::with_capacity(nodes),
            at: Vec::with_capacity(nodes),
            culled: Vec::with_capacity(nodes),
            earliest: NONE,
            stale: false,
            pending: 0,
            seen_epoch: 0,
            viewport: Size::new(0.0, 0.0),
            view_stale: false,
            stats: WakeStats::default(),
        }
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

    /// One scan: the earliest pending wake in view.
    pub(crate) fn min(&self) -> i64 {
        (self.at.iter().zip(&self.culled))
            .filter(|&(_, &culled)| !culled)
            .map(|(&at, _)| at)
            .min()
            .unwrap_or(NONE)
    }

    /// Recompute the earliest, when owed.
    #[inline]
    pub(crate) fn settle(&mut self) {
        if self.stale {
            self.resettle();
        }
    }

    #[cold]
    #[inline(never)]
    fn resettle(&mut self) {
        self.earliest = self.min();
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
        self.culled.push(false);
    }

    /// The entries in `node`'s subtree, its own included (F-621).
    #[inline]
    pub(crate) fn below(&self, node: NodeId) -> u32 {
        self.below.get(node.index() as usize).copied().unwrap_or(0)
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
        let culled = self.culled.swap_remove(index);
        self.nodes.swap_remove(index);
        if let Some(&moved) = self.nodes.get(index) {
            self.slot_of[moved.index() as usize] = slot;
        }
        if at != NONE {
            self.pending -= 1;
            if !culled && at == self.earliest {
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
            // rest's): it is due again next frame.
            if ask < self.earliest && !self.culled[index] {
                self.earliest = ask;
            }
            return 0;
        }
        if old == NONE {
            // Not culled while none: the view test sets it.
            self.pending += 1;
            return 1;
        }
        let old_culled = self.culled[index];
        let turn = if ask == NONE {
            self.pending -= 1;
            self.culled[index] = false;
            -1
        } else {
            0
        };
        if ask != NONE && !old_culled && ask < self.earliest {
            self.earliest = ask;
        } else if !old_culled && old == self.earliest {
            self.stale = true;
        }
        turn
    }

    /// Cull `slot`'s entry, which [`Self::store`] just turned pending, by
    /// its node's view test, `in_view`; in view, its wake may be the
    /// earliest.
    #[inline]
    pub(crate) fn cull_pending(&mut self, slot: u32, in_view: bool) {
        let index = slot as usize;
        self.stats.climbs += 1;
        self.culled[index] = !in_view;
        let ask = self.at[index];
        if in_view && ask < self.earliest {
            self.earliest = ask;
        }
    }

    /// Mark the due entries at this frame's sample, `sample`, with `mark`,
    /// and set the earliest to that of the rest. The values stay: each
    /// marked Paint stores its next.
    pub(crate) fn fire(&mut self, sample: i64, mut mark: impl FnMut(NodeId)) {
        let mut rest = NONE;
        for ((&at, &culled), &node) in self.at.iter().zip(&self.culled).zip(&self.nodes) {
            if at == NONE || culled {
                continue;
            }
            if at <= sample {
                mark(node);
                self.stats.fired += 1;
            } else {
                rest = rest.min(at);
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
        self.view_stale = false;
        let mut marked = false;
        for ((&at, culled), &node) in self.at.iter().zip(&mut self.culled).zip(&self.nodes) {
            if at == NONE {
                continue;
            }
            self.stats.climbs += 1;
            let out = !visit(node, false);
            if out == *culled {
                continue;
            }
            *culled = out;
            if out {
                if at == self.earliest {
                    self.stale = true;
                }
            } else if due && at <= sample {
                visit(node, true);
                self.stats.fired += 1;
                marked = true;
            } else if at < self.earliest {
                self.earliest = at;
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
        if out == self.culled[index] {
            return;
        }
        self.culled[index] = out;
        if out {
            if at == self.earliest {
                self.stale = true;
            }
        } else if at < self.earliest {
            self.earliest = at;
        }
    }

    /// The pending entries in view whose wake is due within `within`
    /// nanoseconds of the last sampled frame's sample, `sample` (a refresh
    /// period): the nodes that ask for every frame, one that asks a little
    /// after each sample included (its wake rounds up to the next present).
    pub(crate) fn due_nodes(&self, sample: i64, within: i64) -> Vec<NodeId> {
        let by = sample.saturating_add(within);
        (self.at.iter().zip(&self.culled).zip(&self.nodes))
            .filter(|&((&at, &culled), _)| at != NONE && !culled && at <= by)
            .map(|(_, &node)| node)
            .collect()
    }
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
        let caps = |w: &Wakes| (w.nodes.capacity(), w.at.capacity(), w.culled.capacity());
        let reserved = caps(&wakes);
        assert!(reserved.0 >= 300 && reserved.1 >= 300 && reserved.2 >= 300);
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
}
