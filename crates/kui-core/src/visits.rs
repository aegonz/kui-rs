//! Visit counts: how much work a frame did, as plain integers (the
//! headless harness's visit floor).
//!
//! A window keeps one [`Visits`] beside its node table, on its UI thread.
//! The phases count each node they visit under the lane they visit it
//! for, each memo they run and each ingest call they make; the headless
//! harness reads the counts between frames and holds a bound per tick.
//! A count is one integer add: no atomic, no allocation, always on.
//!
//! Beside them, outside [`Visits::total`]: the read edges written or
//! removed (`edge_writes`, 0 on a frame whose readers read what they read
//! before), the reverse entries walked by propagation (`edges_walked`),
//! layout's per-child costs: the commits and dry queries a child's entry
//! answered (`layout_hits`), the children placed (`placements`), the dry
//! runs (`dry_runs`) and the writes they dropped (`dry_writes`), and the
//! layout rounds past the first (`rounds`) and frames that reached the cap
//! (`round_caps`); input's: the inputs dispatched (`dispatches`), the hit
//! tests run (`hit_tests`), the nodes and index boxes they tested
//! (`hit_nodes`) and the leaves the hit indexes' upkeep and moves wrote
//! (`index_leaves`); a keyed reconcile's: the props it compared
//! (`compares`) and the rebinds it found equal and skipped (`skips`); and
//! the check-dirty lanes whose memos stayed equal, popped and skipped
//! (`check_skips`).
//!
//! With the `counters` feature (and in kui-core's own tests), also the
//! layout that did not fit the box it was given (`overflows`, and the last
//! one, `Overflow`). Off, the count and its checks do not exist.

#![forbid(unsafe_code)]

use crate::node::LaneBits;

/// Lanes counted: one per bit of [`LaneBits`].
pub const LANES: usize = 8;

/// A window's visit counts since it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Visits {
    lanes: [u64; LANES],
    memo_runs: u64,
    ingests: u64,
    edge_writes: u64,
    edges_walked: u64,
    layout_hits: u64,
    placements: u64,
    dispatches: u64,
    hit_tests: u64,
    hit_nodes: u64,
    index_leaves: u64,
    compares: u64,
    skips: u64,
    dry_runs: u64,
    dry_writes: u64,
    rounds: u64,
    round_caps: u64,
    check_skips: u64,
    overridden_boxes: u64,
    #[cfg(any(test, feature = "counters"))]
    overflows: u64,
}

/// Where an overflow was counted ([`Visits::overflows`]).
#[cfg(any(test, feature = "counters"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverflowSite {
    /// A Place put a child with area outside its own box, in whole device
    /// pixels: an inflexible flex child past the row's end, an aligned
    /// child larger than its box. A node that scrolls its children
    /// ([`crate::phase::PlaceCx::scrolls`]) is not checked.
    Place,
    /// A commit run's Measure shaped text wider than the whole device
    /// pixels it was bound to, or taller than the node's finite maximum
    /// height: a [`Visible`](kui_text::TextOverflow::Visible) line in a
    /// narrow box, a word too long to break, a paragraph taller than its
    /// box. A node squeezed to no pixels on either side is not checked.
    Text,
}

/// The last overflow a window counted ([`crate::phase::Phases::last_overflow`]).
#[cfg(any(test, feature = "counters"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Overflow {
    /// For [`OverflowSite::Place`] the parent whose Place put a child out;
    /// for [`OverflowSite::Text`] the node that measured the text.
    pub node: crate::node::NodeId,
    /// Where it was counted.
    pub site: OverflowSite,
}

impl Visits {
    /// No visit.
    pub const ZERO: Self = Self {
        lanes: [0; LANES],
        memo_runs: 0,
        ingests: 0,
        edge_writes: 0,
        edges_walked: 0,
        layout_hits: 0,
        placements: 0,
        dispatches: 0,
        hit_tests: 0,
        hit_nodes: 0,
        index_leaves: 0,
        compares: 0,
        skips: 0,
        dry_runs: 0,
        dry_writes: 0,
        rounds: 0,
        round_caps: 0,
        check_skips: 0,
        overridden_boxes: 0,
        #[cfg(any(test, feature = "counters"))]
        overflows: 0,
    };

    /// One node visited for lane `lane`: bit `lane` of [`LaneBits`]. A
    /// lane past [`LANES`] is a bug a debug build stops at; a release build
    /// counts it modulo [`LANES`], with no branch.
    #[inline]
    pub const fn node(&mut self, lane: u8) {
        debug_assert!((lane as usize) < LANES, "a lane past the lane bits");
        self.lanes[lane as usize % LANES] += 1;
    }

    /// One node visited for each lane set in `lanes`.
    #[inline]
    pub const fn nodes(&mut self, lanes: LaneBits) {
        let mut bits = lanes.bits();
        while bits != 0 {
            self.lanes[bits.trailing_zeros() as usize] += 1;
            bits &= bits - 1;
        }
    }

    /// One memo run.
    #[inline]
    pub const fn memo_run(&mut self) {
        self.memo_runs += 1;
    }

    /// `runs` memo runs.
    #[inline]
    pub(crate) const fn memo_runs_add(&mut self, runs: u64) {
        self.memo_runs += runs;
    }

    /// One ingest call.
    #[inline]
    pub const fn ingest(&mut self) {
        self.ingests += 1;
    }

    /// One read edge written or removed.
    #[inline]
    pub const fn edge_write(&mut self) {
        self.edge_writes += 1;
    }

    /// One reverse entry walked by propagation.
    #[inline]
    pub const fn edge_walked(&mut self) {
        self.edges_walked += 1;
    }

    /// One dry run (a measure in dry mode).
    #[inline]
    pub const fn dry_run(&mut self) {
        self.dry_runs += 1;
    }

    /// One queued write a dry run dropped.
    #[inline]
    pub const fn dry_write(&mut self) {
        self.dry_writes += 1;
    }

    /// One layout round past a frame's first (F-132).
    #[inline]
    pub const fn round(&mut self) {
        self.rounds += 1;
    }

    /// One frame whose rounds reached the cap with work left: a Build
    /// listed, or an ask for one refused in the last round because it was
    /// the last.
    #[inline]
    pub const fn round_cap(&mut self) {
        self.round_caps += 1;
    }

    /// Dry runs (not in [`Self::total`]).
    #[must_use]
    pub const fn dry_runs(&self) -> u64 {
        self.dry_runs
    }

    /// Writes dry runs dropped (not in [`Self::total`]).
    #[must_use]
    pub const fn dry_writes(&self) -> u64 {
        self.dry_writes
    }

    /// Layout rounds past each frame's first (not in [`Self::total`]).
    #[must_use]
    pub const fn rounds(&self) -> u64 {
        self.rounds
    }

    /// Frames whose layout rounds reached the cap with work left for the
    /// next frame: a Build listed, or a Measure's ask for its Build refused
    /// in the last round because it was the last, of a node that had not
    /// built twice (not in [`Self::total`]).
    #[must_use]
    pub const fn round_caps(&self) -> u64 {
        self.round_caps
    }

    /// One commit or dry query a child's entry answered (no run).
    #[inline]
    pub const fn layout_hit(&mut self) {
        self.layout_hits += 1;
    }

    /// One child placed.
    #[inline]
    pub const fn placement(&mut self) {
        self.placements += 1;
    }

    /// `count` overflows.
    #[cfg(any(test, feature = "counters"))]
    pub(crate) const fn overflow(&mut self, count: u64) {
        self.overflows += count;
    }

    /// One input dispatched. Counted in every build and never reset: the
    /// app undo hub tells one input's edits from the next's by it.
    #[inline]
    pub const fn dispatch(&mut self) {
        self.dispatches += 1;
    }

    /// One hit test.
    #[inline]
    pub const fn hit_test(&mut self) {
        self.hit_tests += 1;
    }

    /// One node, or one hit index box, a hit test tested.
    #[inline]
    pub const fn hit_node(&mut self) {
        self.hit_nodes += 1;
    }

    /// One leaf a hit index's build, extension or shift wrote.
    #[inline]
    pub const fn index_leaf(&mut self) {
        self.index_leaves += 1;
    }

    /// One child's props compared by a reconcile.
    #[inline]
    pub const fn compare(&mut self) {
        self.compares += 1;
    }

    /// One rebind found equal: nothing at the child or below it runs.
    #[inline]
    pub const fn skip(&mut self) {
        self.skips += 1;
    }

    /// One check-dirty lane popped whose memos stayed equal: it does not
    /// run.
    #[inline]
    pub const fn check_skip(&mut self) {
        self.check_skips += 1;
    }

    /// Check-dirty lanes popped and skipped (not in [`Self::total`]).
    #[must_use]
    pub const fn check_skips(&self) -> u64 {
        self.check_skips
    }

    /// Props a reconcile compared (not in [`Self::total`]).
    #[must_use]
    pub const fn compares(&self) -> u64 {
        self.compares
    }

    /// Equal rebinds a reconcile skipped (not in [`Self::total`]).
    #[must_use]
    pub const fn skips(&self) -> u64 {
        self.skips
    }

    /// Inputs dispatched (not in [`Self::total`]).
    #[must_use]
    pub const fn dispatches(&self) -> u64 {
        self.dispatches
    }

    /// Hit tests run (not in [`Self::total`]).
    #[must_use]
    pub const fn hit_tests(&self) -> u64 {
        self.hit_tests
    }

    /// Nodes and index boxes the hit tests tested (not in
    /// [`Self::total`]).
    #[must_use]
    pub const fn hit_nodes(&self) -> u64 {
        self.hit_nodes
    }

    /// Leaves the hit indexes' builds, extensions and shifts wrote (not in
    /// [`Self::total`]).
    #[must_use]
    pub const fn index_leaves(&self) -> u64 {
        self.index_leaves
    }

    /// Commits and dry queries answered by an entry (not in
    /// [`Self::total`]).
    #[must_use]
    pub const fn layout_hits(&self) -> u64 {
        self.layout_hits
    }

    /// Children placed (not in [`Self::total`]).
    #[must_use]
    pub const fn placements(&self) -> u64 {
        self.placements
    }

    /// Layout that did not fit the box it was given (not in
    /// [`Self::total`]): each child a Place put outside its parent's box,
    /// and each commit run's text larger than its bound ([`OverflowSite`]).
    /// Clipping does not excuse one: a child a clip cuts still did not fit.
    ///
    /// It counts events: a Place runs when its node's layout changed, so a
    /// test reads the count over the frames that laid the content out
    /// ([`Self::since`]), and [`crate::phase::Phases::last_overflow`] names
    /// the last node. A count of 0 proves that no placed child left its
    /// parent and no committed text exceeded its node's bound, and nothing
    /// more. It does not see:
    /// - text an ellipsis cut to fit, which fits by design;
    /// - a leaf that clamps its own size below what it needs (a control
    ///   squeezed below its insets and text, a surface below its minimum),
    ///   or text cut by a control's inner box on the vertical axis;
    /// - ink past a node's box (shadows, rims, focus rings) or a row's
    ///   move, which are Paint's and the rows';
    /// - a parent whose Place did not run in the frames read.
    ///
    /// And one overflow can count more than once: a text measure a later
    /// layout round commits again counts again, and so does a child a Place
    /// puts twice. Text with no room counts even when it is empty: an empty
    /// label still has a line's height, so a box shorter than that counts.
    ///
    /// Only with the `counters` feature (and in kui-core's own tests).
    #[cfg(any(test, feature = "counters"))]
    #[must_use]
    pub const fn overflows(&self) -> u64 {
        self.overflows
    }

    /// One commit run where tight parent constraints completely overrode a
    /// node's `BoxProps` size hint (debug builds only; 0 in release).
    #[cfg(debug_assertions)]
    #[inline]
    pub(crate) const fn overridden_box(&mut self) {
        self.overridden_boxes += 1;
    }

    /// Size hints completely overridden by tight parent constraints in debug
    /// builds (not in [`Self::total`]; 0 in release builds).
    #[must_use]
    pub const fn overridden_boxes(&self) -> u64 {
        self.overridden_boxes
    }

    /// Read edges written or removed (not in [`Self::total`]).
    #[must_use]
    pub const fn edge_writes(&self) -> u64 {
        self.edge_writes
    }

    /// Reverse entries walked (not in [`Self::total`]).
    #[must_use]
    pub const fn edges_walked(&self) -> u64 {
        self.edges_walked
    }

    /// Nodes visited for lane `lane` (modulo [`LANES`]).
    #[must_use]
    pub const fn lane(&self, lane: u8) -> u64 {
        self.lanes[lane as usize % LANES]
    }

    /// Nodes visited, every lane together.
    #[must_use]
    pub fn nodes_visited(&self) -> u64 {
        self.lanes.iter().sum()
    }

    /// Memo runs.
    #[must_use]
    pub const fn memo_runs(&self) -> u64 {
        self.memo_runs
    }

    /// Ingest calls.
    #[must_use]
    pub const fn ingests(&self) -> u64 {
        self.ingests
    }

    /// Every count together: node visits, memo runs and ingest calls.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.nodes_visited() + self.memo_runs + self.ingests
    }

    /// The counts made between `before` and `self`.
    #[must_use]
    pub fn since(self, before: Self) -> Self {
        Self {
            lanes: std::array::from_fn(|k| self.lanes[k] - before.lanes[k]),
            memo_runs: self.memo_runs - before.memo_runs,
            ingests: self.ingests - before.ingests,
            edge_writes: self.edge_writes - before.edge_writes,
            edges_walked: self.edges_walked - before.edges_walked,
            layout_hits: self.layout_hits - before.layout_hits,
            placements: self.placements - before.placements,
            dispatches: self.dispatches - before.dispatches,
            hit_tests: self.hit_tests - before.hit_tests,
            hit_nodes: self.hit_nodes - before.hit_nodes,
            index_leaves: self.index_leaves - before.index_leaves,
            compares: self.compares - before.compares,
            skips: self.skips - before.skips,
            dry_runs: self.dry_runs - before.dry_runs,
            dry_writes: self.dry_writes - before.dry_writes,
            rounds: self.rounds - before.rounds,
            round_caps: self.round_caps - before.round_caps,
            check_skips: self.check_skips - before.check_skips,
            overridden_boxes: self.overridden_boxes - before.overridden_boxes,
            #[cfg(any(test, feature = "counters"))]
            overflows: self.overflows - before.overflows,
        }
    }

    /// `self` and `other` together.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            lanes: std::array::from_fn(|k| self.lanes[k] + other.lanes[k]),
            memo_runs: self.memo_runs + other.memo_runs,
            ingests: self.ingests + other.ingests,
            edge_writes: self.edge_writes + other.edge_writes,
            edges_walked: self.edges_walked + other.edges_walked,
            layout_hits: self.layout_hits + other.layout_hits,
            placements: self.placements + other.placements,
            dispatches: self.dispatches + other.dispatches,
            hit_tests: self.hit_tests + other.hit_tests,
            hit_nodes: self.hit_nodes + other.hit_nodes,
            index_leaves: self.index_leaves + other.index_leaves,
            compares: self.compares + other.compares,
            skips: self.skips + other.skips,
            dry_runs: self.dry_runs + other.dry_runs,
            dry_writes: self.dry_writes + other.dry_writes,
            rounds: self.rounds + other.rounds,
            round_caps: self.round_caps + other.round_caps,
            check_skips: self.check_skips + other.check_skips,
            overridden_boxes: self.overridden_boxes + other.overridden_boxes,
            #[cfg(any(test, feature = "counters"))]
            overflows: self.overflows + other.overflows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_count_lands_in_its_own_integer() {
        let mut visits = Visits::ZERO;
        visits.node(0);
        visits.node(7);
        visits.node(7);
        visits.nodes(LaneBits::from_bits(0b1000_0001));
        visits.memo_run();
        visits.ingest();
        visits.ingest();
        assert_eq!((visits.lane(0), visits.lane(7), visits.lane(3)), (2, 3, 0));
        assert_eq!(visits.nodes_visited(), 5);
        assert_eq!((visits.memo_runs(), visits.ingests()), (1, 2));
        visits.edge_write();
        visits.edge_walked();
        assert_eq!((visits.edge_writes(), visits.edges_walked()), (1, 1));
        visits.layout_hit();
        visits.placement();
        visits.placement();
        assert_eq!((visits.layout_hits(), visits.placements()), (1, 2));
        visits.dispatch();
        visits.hit_test();
        visits.hit_node();
        visits.hit_node();
        visits.index_leaf();
        assert_eq!(
            (
                visits.dispatches(),
                visits.hit_tests(),
                visits.hit_nodes(),
                visits.index_leaves()
            ),
            (1, 1, 2, 1)
        );
        visits.compare();
        visits.compare();
        visits.skip();
        assert_eq!((visits.compares(), visits.skips()), (2, 1));
        visits.dry_run();
        visits.dry_write();
        visits.dry_write();
        visits.round();
        visits.round_cap();
        assert_eq!(
            (
                visits.dry_runs(),
                visits.dry_writes(),
                visits.rounds(),
                visits.round_caps()
            ),
            (1, 2, 1, 1)
        );
        visits.check_skip();
        assert_eq!(visits.check_skips(), 1);
        assert_eq!(
            visits.total(),
            8,
            "edges, layout's per-child costs, input's, a reconcile's and check skips are \
             counted apart"
        );
        let before = visits;
        visits.node(3);
        visits.compare();
        let step = visits.since(before);
        assert_eq!((step.lane(3), step.total(), step.compares()), (1, 1, 1));
        assert_eq!(before.plus(step), visits);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "a lane past the lane bits")]
    fn a_lane_past_the_bits_stops_a_debug_build() {
        let mut visits = Visits::ZERO;
        visits.node(8);
    }
}
