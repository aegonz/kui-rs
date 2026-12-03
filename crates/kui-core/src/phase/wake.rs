//! Paint wakes: a node that declared [`NodeFlags::WAKES`] asks, from its
//! Paint, to paint again in the first frame that samples at or after an
//! instant ([`super::PaintCx::repaint_at`]).
//!
//! One wake per node: each Paint restates it (the earliest ask of the
//! node's latest Paint; a Paint that asks nothing clears it). A mounted
//! `WAKES` node holds an entry, reserved at mount; `slot_of` (a `Tree`
//! field, per node index) finds it in one load. At the Place→Paint
//! boundary of a sampled frame, when the earliest pending wake is due, one
//! scan marks every due entry's Paint ([`Wakes::fire`]); the values stay
//! (restate, not clear) and each marked Paint stores its next one. An
//! entry whose node is out of view is culled (its wake asks for no frame)
//! while it is pending; a node scrolled back paints in that frame when its
//! wake is due.
//!
//! Times are nanoseconds from the window's base instant, signed (a test
//! clock may sample before it); [`NONE`] is no wake. All on the window's
//! UI thread: no lock and no atomic.
//!
//! [`NodeFlags::WAKES`]: crate::node::NodeFlags::WAKES

use std::time::{Duration, Instant};

use crate::layout::Size;
use crate::node::NodeId;

/// No wake.
pub(crate) const NONE: i64 = i64::MAX;

/// A node index with no wake entry (`Tree::slot_of`).
pub(crate) const NO_SLOT: u16 = u16::MAX;

/// What Paint reads of the frame's time: the window's base instant and
/// the frame's sample in nanoseconds from it (0, the base, in a frame
/// with no sample time).
#[derive(Debug, Clone, Copy)]
pub(crate) struct PaintTime {
    pub(crate) base: Instant,
    pub(crate) sample_ns: i64,
}

impl PaintTime {
    /// `at` in nanoseconds from the base, signed, short of [`NONE`].
    pub(crate) fn ns(&self, at: Instant) -> i64 {
        match at.checked_duration_since(self.base) {
            Some(after) => i64::try_from(after.as_nanos()).map_or(NONE - 1, |ns| ns.min(NONE - 1)),
            None => {
                i64::try_from(self.base.duration_since(at).as_nanos()).map_or(i64::MIN, |ns| -ns)
            }
        }
    }

    /// The instant `ns` nanoseconds from the base.
    pub(crate) fn at(&self, ns: i64) -> Instant {
        if ns >= 0 {
            self.base + Duration::from_nanos(ns.unsigned_abs())
        } else {
            self.base
                .checked_sub(Duration::from_nanos(ns.unsigned_abs()))
                .unwrap_or(self.base)
        }
    }
}

/// The wake table's counts so far (tests and the timing tool read them).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeStats {
    /// Stores: Paints of a `WAKES` node, and asks of any node.
    pub stores: u64,
    /// Steps taken to find a store's entry: one per store.
    pub lookup_steps: u64,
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

/// The window's wake entries, their earliest pending time and the frame's
/// time (boxed in `Tree`; `slot_of` sits in `Tree` itself).
#[derive(Debug)]
pub(crate) struct Wakes {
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
    /// The frame's time, as Paint reads it.
    pub(crate) time: PaintTime,
    /// The last sampled frame's sample: what a wake due by the next frame
    /// is due at.
    pub(crate) last_sample_ns: i64,
    /// The window's viewport, in points, for the view tests.
    pub(crate) viewport: Size,
    pub(crate) stats: WakeStats,
}

impl Wakes {
    pub(crate) fn new(base: Instant) -> Self {
        Self {
            nodes: Vec::new(),
            at: Vec::new(),
            culled: Vec::new(),
            earliest: NONE,
            stale: false,
            pending: 0,
            seen_epoch: 0,
            time: PaintTime { base, sample_ns: 0 },
            last_sample_ns: 0,
            viewport: Size::new(0.0, 0.0),
            stats: WakeStats::default(),
        }
    }

    /// Whether the boundary owes a scan: a wake is due at this frame's
    /// sample, or the earliest is owed.
    #[inline]
    pub(crate) const fn due(&self) -> bool {
        self.earliest <= self.time.sample_ns || self.stale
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

    /// A new entry for `node`: its slot, or none when the table is full (a
    /// debug build stops).
    pub(crate) fn add(&mut self, node: NodeId) -> u16 {
        let Ok(slot) = u16::try_from(self.nodes.len()) else {
            debug_assert!(false, "over {NO_SLOT} WAKES nodes in one window");
            return NO_SLOT;
        };
        if slot == NO_SLOT {
            debug_assert!(false, "over {NO_SLOT} WAKES nodes in one window");
            return NO_SLOT;
        }
        self.nodes.push(node);
        self.at.push(NONE);
        self.culled.push(false);
        slot
    }

    /// Remove `slot`'s entry (its node unmounted): the last entry moves
    /// into it, and its node is returned for `slot_of`. Returns whether the
    /// entry had a wake.
    pub(crate) fn remove(&mut self, slot: u16) -> (Option<NodeId>, bool) {
        let index = usize::from(slot);
        let at = self.at.swap_remove(index);
        let culled = self.culled.swap_remove(index);
        self.nodes.swap_remove(index);
        let pending = at != NONE;
        if pending {
            self.pending -= 1;
            if !culled && at == self.earliest {
                self.stale = true;
            }
        }
        (self.nodes.get(index).copied(), pending)
    }

    /// Store `slot`'s wake `ask` (its node's Paint returned it; [`NONE`]
    /// clears). `in_view` tests the node when the wake turns pending.
    /// Returns the change in pending entries' count: `1` (from none), `-1`
    /// (to none) or `0`.
    pub(crate) fn store(&mut self, slot: u16, ask: i64, in_view: impl FnOnce() -> bool) -> i8 {
        let index = usize::from(slot);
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
        let old_culled = self.culled[index];
        let turn = match (old == NONE, ask == NONE) {
            (true, _) => {
                self.pending += 1;
                self.stats.climbs += 1;
                self.culled[index] = !in_view();
                1
            }
            (false, true) => {
                self.pending -= 1;
                self.culled[index] = false;
                -1
            }
            (false, false) => 0,
        };
        let culled = self.culled[index];
        if ask != NONE && !culled && ask < self.earliest {
            self.earliest = ask;
        } else if old != NONE && !old_culled && old == self.earliest {
            self.stale = true;
        }
        turn
    }

    /// Mark the due entries at this frame's sample with `mark`, and set the
    /// earliest to that of the rest. The values stay: each marked Paint
    /// stores its next.
    pub(crate) fn fire(&mut self, mut mark: impl FnMut(NodeId)) {
        let sample = self.time.sample_ns;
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
    /// back into view with its wake due at this frame's sample. Returns
    /// whether one was marked.
    pub(crate) fn recull(
        &mut self,
        epoch: u64,
        due: bool,
        mut visit: impl FnMut(NodeId, bool) -> bool,
    ) -> bool {
        self.seen_epoch = epoch;
        let sample = self.time.sample_ns;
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

    /// The pending entries in view whose wake was due at the last sampled
    /// frame's sample: the nodes that ask for every frame.
    pub(crate) fn due_nodes(&self) -> Vec<NodeId> {
        let sample = self.last_sample_ns;
        (self.at.iter().zip(&self.culled).zip(&self.nodes))
            .filter(|&((&at, &culled), _)| at != NONE && !culled && at <= sample)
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

    #[test]
    fn stores_keep_the_earliest_exact() {
        let mut wakes = Wakes::new(Instant::now());
        let a = wakes.add(node(1));
        let b = wakes.add(node(2));
        assert_eq!(wakes.store(a, 50, || true), 1);
        assert_eq!(wakes.store(b, 30, || true), 1);
        assert_eq!((wakes.earliest(), wakes.pending), (30, 2));
        // The minimum raised: owed, then exact.
        assert_eq!(wakes.store(b, 70, || true), 0);
        assert!(wakes.stale);
        assert_eq!(wakes.earliest(), 50);
        wakes.settle();
        assert_eq!(wakes.earliest, 50);
        // Cleared, and the other culled at its turn to pending.
        assert_eq!(wakes.store(a, NONE, || true), -1);
        assert_eq!(wakes.store(a, 10, || false), 1);
        wakes.settle();
        assert_eq!((wakes.earliest, wakes.pending), (70, 2));
    }

    #[test]
    fn fire_marks_the_due_and_keeps_the_rest() {
        let mut wakes = Wakes::new(Instant::now());
        for k in 0..3 {
            let slot = wakes.add(node(k + 1));
            wakes.store(slot, i64::from(k) * 10, || true);
        }
        wakes.time.sample_ns = 10;
        assert!(wakes.due());
        let mut marked = Vec::new();
        wakes.fire(|node| marked.push(node));
        assert_eq!(marked, [node(1), node(2)]);
        assert_eq!(wakes.earliest, 20);
        assert_eq!(wakes.at, [0, 10, 20], "fire restates, never clears");
    }

    #[test]
    fn remove_moves_the_last_entry_in() {
        let mut wakes = Wakes::new(Instant::now());
        let a = wakes.add(node(1));
        let _ = wakes.add(node(2));
        wakes.store(a, 5, || true);
        assert_eq!(wakes.remove(a), (Some(node(2)), true));
        assert_eq!((wakes.pending, wakes.earliest()), (0, NONE));
    }

    #[test]
    fn time_is_signed_about_the_base() {
        let base = Instant::now() + Duration::from_secs(10);
        let time = PaintTime { base, sample_ns: 0 };
        let before = base - Duration::from_millis(3);
        assert_eq!(time.ns(before), -3_000_000);
        assert_eq!(time.at(-3_000_000), before);
        assert_eq!(time.ns(base + Duration::from_nanos(7)), 7);
    }
}
