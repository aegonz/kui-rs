//! The hit index: per-parent bounding trees over a parent's children, so a
//! hit test costs O(depth × log s) where layout follows sibling order, and
//! stays exact everywhere.
//!
//! **The structure.** A parent with more than [`HitIndex::above`] children
//! indexes them. The index is an implicit binary tree over the children in
//! sibling order, in the parent's coordinates. Its leaves sit at
//! `cap..cap + s`, where `cap` is a power of two and the padding is empty.
//! Each inner box is the union of the two below it. Beside the tree are
//! the leaves' ids and a column from each node to its leaf, both written at
//! build time and by a move's shift. A parent drops its index below [`HitIndex::below`] children,
//! so a parent at the edge does not build one every frame. The index costs
//! 40 bytes a leaf of its capacity (the next power of two), so 40 to 80 a
//! child, plus 16 a leaf of its capacity in upkeep's refit list (two refits
//! of 8 bytes), and once any index exists the node column costs about 20
//! bytes a node of the window: about 9 MB at 100k children. A dropped index
//! keeps its buffers on a free list for the next parent that indexes, so
//! a window holds its largest indexes' memory for its life.
//!
//! **A query** (`dispatch`'s scan, at an indexed level) goes depth first,
//! later half first, pruned by the unions. It tests each leaf it reaches
//! with the scan's own rect test, so it yields the children under the point
//! from last to first, as the scan does. Each leaf's box is padded by a few
//! ulps of its own coordinates, and the unions are tested with a margin of
//! a few ulps of the point's and the level's (`SLACK`), so their
//! arithmetic, which differs from the scan's, never prunes a hit.
//!
//! **Restructures.** A mount, an unmount and a move the index cannot
//! follow (below) all reach `Tree::mark_parent`, in every phase and in a
//! handler. It queues the
//! parent once, if the parent is indexed or has more than `above` children.
//! Until its rebuild, an indexed parent answers by the scan. The exception
//! is a parent changed only by appends (the tail rule): the children after
//! its last leaf are scanned first, then the index answers for the rest,
//! which is exact. A leaf whose id is no longer mounted is skipped.
//!
//! **A move** of an indexed parent's child is followed in place instead,
//! in O(d + log s) for a move of d places (F-187): the leaves between its old and
//! new places shift by one, each with its box, their columns follow, and
//! the unions over them are refilled. The boxes are those of the last
//! layout, as the scan's rects are, so the index stays exact; the frame's
//! layout then refits the leaves it moved. The index must be current or
//! appended to, the moved child a leaf, and its new previous sibling a leaf
//! or none, so a move into the appended children restructures. So does a
//! move that would take the leaves shifted between two upkeeps (a frame's
//! Build and the handlers since the last) past a quarter of the leaves, or
//! past 16 (`SHIFT_FLOOR`), so those shifts cost at most a quarter of the
//! rebuild a later move may still need, or 16 leaves. The keyed reconcile,
//! for one, moves a child down by moving it behind the unnamed ones and
//! back: two long moves, so most of a list's moves down still rebuild.
//!
//! **Upkeep** (`Phases::keep_hits`) runs once a frame. It runs after the
//! frame's present, since the hover re-test runs it first. Otherwise it
//! runs at the head of the next dispatch, hit test or frame, before the
//! frame's lists clear.
//! - Each node the frame moved or resized refits its leaf, and then the
//!   unions above it, in O(log s). The leaf must still be that node's and
//!   its parent must not be restructured. An index with many moved leaves
//!   gets one O(s) pass instead.
//! - Each queued parent then builds, rebuilds, extends or drops its index.
//!   Appends that fit the capacity extend it, in O(log s) each.
//! - The leaves written are counted ([`crate::visits::Visits::index_leaves`]).
//!
//! A frame with no index and nothing queued skips upkeep.
//!
//! **Cost.** Nothing here allocates once each index and list has held as
//! many entries as it holds now. The exceptions are a new index and one
//! that outgrows its capacity. The refit list is reserved by the upkeep
//! that builds an index, for two refits a leaf of every index's capacity,
//! so the first upkeep that refits them all (in an app, the hover re-test
//! after a window's first resize) does not grow it, and an append that
//! fits its index grows nothing (F-742). Free placement out of sibling
//! order costs O(s) at its level, and is still exact.

use super::Phases;
use super::dispatch::inside;
use crate::input::Point;
use crate::node::{NodeId, NodeRef, NodeTable};
use crate::visits::Visits;

/// When a parent indexes its children for hit tests ([`super::Config`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HitIndex {
    /// A parent with more children than this builds an index.
    pub above: usize,
    /// An indexed parent with fewer children than this drops its index.
    /// At most `above + 1`, or a new index would drop at its next upkeep.
    pub below: usize,
}

impl HitIndex {
    /// Build above 32 children, drop below 16.
    pub const DEFAULT: Self = Self {
        above: 32,
        below: 16,
    };

    /// No index: every level is scanned.
    pub const OFF: Self = Self {
        above: usize::MAX,
        below: usize::MAX,
    };
}

impl Default for HitIndex {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A planted hit-index bug, for the oracle's and the floors' tests.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitMutant {
    /// Upkeep refits no moved or resized leaf.
    NoRefit,
    /// A restructured parent keeps its old index, as though rebuilt.
    NoRebuild,
    /// A query takes the earlier half first.
    Reversed,
    /// A refit writes the column's leaf without checking that it is the
    /// node's.
    StaleLeaf,
    /// A restructured parent's index answers, with no tail scan.
    RestructuredAnswers,
    /// A move shifts no leaf, though the index is kept as current.
    NoShift,
    /// A move shifts the leaves but not their slots, so the frame's
    /// refits skip them and their boxes go stale.
    ShiftKeepsSlots,
}

/// How a parent's children changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    /// A child mounted last.
    Append,
    /// Any other mount, an unmount, or an order-changing move.
    Other,
}

/// An index against its parent's children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// The leaves are the children.
    Fresh,
    /// The leaves are the children, and more were appended after them.
    Appended,
    /// Restructured otherwise, or free.
    Stale,
}

/// No index or leaf.
const NONE: u32 = u32::MAX;
/// A box nothing is inside, which grows no union.
const EMPTY: [f32; 4] = [
    f32::INFINITY,
    f32::INFINITY,
    f32::NEG_INFINITY,
    f32::NEG_INFINITY,
];
/// The boxes' padding, per unit of the coordinates' size: 2^-20, at least
/// 8 ulps of an f32 there. The scan rounds `base + x`, then `+ width`; the
/// query rounds `at - origin`, and a leaf's box `x + width`. Each rounding
/// is at most half an ulp of its terms, so a box padded by its own `|x|`
/// and `width` (`leaf_box`) and tested with a margin of `|at|`, `|origin|`
/// and 1 (`open`) covers them many times over.
const SLACK: f32 = 1.0 / 1_048_576.0;
/// An index that upkeep has already refilled in this pass.
const DONE: u32 = u32::MAX;
/// Boxes the query's stack holds before it allocates.
pub(super) const STACK: usize = 256;
/// The leaves a parent's moves may always shift between two upkeeps,
/// however few its leaves: a small parent's rebuild is as cheap.
const SHIFT_FLOOR: usize = 16;

/// A child's box, from its rect, padded by [`SLACK`] of its own size:
/// empty when it has no area. The leaf still decides by the scan's test.
fn leaf_box([x, y, width, height]: [f32; 4]) -> [f32; 4] {
    if width > 0.0 && height > 0.0 {
        let pad_x = (x.abs() + width) * SLACK;
        let pad_y = (y.abs() + height) * SLACK;
        [x - pad_x, y - pad_y, x + width + pad_x, y + height + pad_y]
    } else {
        EMPTY
    }
}

fn union(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// One parent's index.
#[derive(Debug)]
struct Index {
    parent: NodeId,
    /// The leaves' capacity: a power of two.
    cap: usize,
    /// The leaves' ids, in sibling order.
    ids: Vec<NodeId>,
    /// `2 × cap` boxes: the root at 1, the leaves from `cap`.
    boxes: Vec<[f32; 4]>,
    state: State,
    /// Leaves refitted in this upkeep ([`DONE`]: refilled whole).
    refits: u32,
    /// Leaves shifted by moves since upkeep `shift_kept`.
    shifted: usize,
    shift_kept: u32,
}

impl Index {
    /// Every inner box, from its two below.
    fn fill(&mut self) {
        for b in (1..self.cap).rev() {
            self.boxes[b] = union(self.boxes[2 * b], self.boxes[2 * b + 1]);
        }
    }

    /// The inner boxes above box `b`.
    fn climb(&mut self, mut b: usize) {
        b /= 2;
        while b >= 1 {
            self.boxes[b] = union(self.boxes[2 * b], self.boxes[2 * b + 1]);
            b /= 2;
        }
    }

    /// The inner boxes above leaves `first..=last`, level by level: about
    /// `last - first` unions plus two a level.
    fn refill(&mut self, first: usize, last: usize) {
        let (mut low, mut high) = ((self.cap + first) / 2, (self.cap + last) / 2);
        while low >= 1 {
            for b in low..=high {
                self.boxes[b] = union(self.boxes[2 * b], self.boxes[2 * b + 1]);
            }
            (low, high) = (low / 2, high / 2);
        }
    }
}

/// A node's columns.
#[derive(Debug, Clone, Copy)]
struct Slot {
    /// The index and leaf this node's slot was given at a build or a
    /// shift: stale once the slot holds another node, or the leaf another
    /// child.
    index: u32,
    leaf: u32,
    /// The index this node owns as a parent.
    own: u32,
    /// The node it was queued for, while it waits in the queue.
    queued: Option<NodeId>,
}

impl Slot {
    const NONE: Self = Self {
        index: NONE,
        leaf: NONE,
        own: NONE,
        queued: None,
    };
}

/// Where an indexed or scanned level stands in its children.
#[derive(Debug, Clone, Copy)]
pub(super) enum Cursor {
    /// The children from this one back to the first, by the scan.
    Scan(Option<NodeId>),
    /// The appended children from `next` back to `stop` (the last leaf,
    /// not tested), then the index.
    Tail {
        next: Option<NodeId>,
        stop: NodeId,
        index: u32,
    },
    /// The index: its boxes on the shared stack from `mark`.
    Index {
        index: u32,
        mark: usize,
        margin: Point,
    },
}

/// A window's hit indexes, their columns and their queue.
#[derive(Debug)]
pub(crate) struct Hits {
    config: HitIndex,
    indexes: Vec<Index>,
    free: Vec<u32>,
    /// Indexes in use. (`u32`, as `capacity`: the two fit where one
    /// `usize` did, so `Hits` keeps its size.)
    live: u32,
    /// The leaves' capacity of the indexes in use: what `refitted` has
    /// room for, twice over (F-742).
    capacity: u32,
    /// By node slot.
    slots: Vec<Slot>,
    /// Parents restructured since the last upkeep.
    queue: Vec<NodeId>,
    /// This upkeep's refitted leaves: at most two a leaf (a leaf moved
    /// and resized), and reserved for two a leaf of every index's
    /// capacity when an upkeep builds one, so the first upkeep that refits
    /// them all does not grow it (F-742).
    refitted: Vec<(u32, u32)>,
    /// The frame the last upkeep kept.
    kept: u32,
    #[cfg(feature = "mutants")]
    mutant: Option<HitMutant>,
}

impl Hits {
    pub(super) const fn new(config: HitIndex) -> Self {
        debug_assert!(
            config.below <= config.above.saturating_add(1),
            "a hit index's `below` is above its `above` + 1"
        );
        Self {
            config,
            indexes: Vec::new(),
            free: Vec::new(),
            live: 0,
            capacity: 0,
            slots: Vec::new(),
            queue: Vec::new(),
            refitted: Vec::new(),
            kept: 0,
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    #[cfg(feature = "mutants")]
    fn planted(&self, mutant: HitMutant) -> bool {
        self.mutant == Some(mutant)
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted(&self, _mutant: Planted) -> bool {
        false
    }

    /// The frame numbers wrapped: no stamp may name a frame to come.
    pub(super) fn wrapped(&mut self) {
        self.kept = 0;
        for index in &mut self.indexes {
            (index.shift_kept, index.shifted) = (0, 0);
        }
    }

    /// The index `node` owns, if any.
    fn own(&self, node: NodeId) -> Option<u32> {
        let own = self.slots.get(node.index() as usize)?.own;
        (own != NONE && self.indexes[own as usize].parent == node).then_some(own)
    }

    fn slot_mut(&mut self, node: NodeId) -> &mut Slot {
        let at = node.index() as usize;
        if self.slots.len() <= at {
            self.slots.resize(at + 1, Slot::NONE);
        }
        &mut self.slots[at]
    }

    /// `parent`, now with `children` children, changed by `change`: queue
    /// it once, if it is indexed or past `above` children.
    pub(super) fn restructure(&mut self, parent: NodeId, children: usize, change: Change) {
        let own = self.own(parent);
        if own.is_none() && children <= self.config.above {
            return;
        }
        if let Some(own) = own {
            let index = &mut self.indexes[own as usize];
            index.state = match (index.state, change) {
                (State::Fresh | State::Appended, Change::Append) => State::Appended,
                _ => State::Stale,
            };
        }
        let slot = self.slot_mut(parent);
        if slot.queued != Some(parent) {
            slot.queued = Some(parent);
            if self.queue.len() == self.queue.capacity() {
                self.make_room();
            }
            self.queue.push(parent);
        }
    }

    /// The queue is full: drop the parents unmounted since they were
    /// queued, and grow it only when more than half of it is still queued,
    /// so its length follows the parents queued, not the mounts and
    /// unmounts between two frames (F-185). It keeps its order.
    #[cold]
    #[inline(never)]
    fn make_room(&mut self) {
        let slots = &self.slots;
        self.queue
            .retain(|&parent| slots[parent.index() as usize].queued == Some(parent));
        let capacity = self.queue.capacity();
        if self.queue.len() > capacity / 2 {
            self.queue.reserve(capacity);
        }
    }

    /// `node` moved among `parent`'s children: shift its leaf to its new
    /// place, when the index can follow the move (see the module doc).
    /// `false` when it cannot, and the move restructures the parent.
    pub(super) fn shift(
        &mut self,
        parent: NodeId,
        node: NodeId,
        table: &NodeTable,
        visits: &mut Visits,
    ) -> bool {
        let Some(own) = self.own(parent) else {
            return false;
        };
        let no_shift = self.planted(Planted::NoShift);
        let keep_slots = self.planted(Planted::ShiftKeepsSlots);
        let (kept, slots) = (self.kept, &mut self.slots);
        let index = &mut self.indexes[own as usize];
        if index.state == State::Stale {
            return false;
        }
        let leaf_of = |id: NodeId| {
            let slot = slots.get(id.index() as usize)?;
            let leaf = slot.leaf as usize;
            (slot.index == own && index.ids.get(leaf) == Some(&id)).then_some(leaf)
        };
        let Some(from) = leaf_of(node) else {
            return false;
        };
        let to = match table.node(node).and_then(NodeRef::prev_sibling) {
            None => 0,
            Some(prev) => match leaf_of(prev) {
                // The leaves after the old place come one nearer.
                Some(leaf) if leaf > from => leaf,
                Some(leaf) => leaf + 1,
                None => return false,
            },
        };
        let (first, last) = (from.min(to), from.max(to));
        if index.shift_kept != kept {
            (index.shift_kept, index.shifted) = (kept, 0);
        }
        let span = last - first + 1;
        if index.shifted + span > (index.ids.len() / 4).max(SHIFT_FLOOR) {
            return false;
        }
        index.shifted += span;
        if no_shift {
            return true;
        }
        let boxes = index.cap + first..=index.cap + last;
        if from < to {
            index.ids[first..=last].rotate_left(1);
            index.boxes[boxes].rotate_left(1);
        } else {
            index.ids[first..=last].rotate_right(1);
            index.boxes[boxes].rotate_right(1);
        }
        for leaf in first..=last {
            if !keep_slots {
                slots[index.ids[leaf].index() as usize].leaf = leaf as u32;
            }
            visits.index_leaf();
        }
        index.refill(first, last);
        true
    }

    /// `node` unmounted: its index, if any, is freed, and its place in the
    /// queue, if any, is stale.
    pub(super) fn gone(&mut self, node: NodeId) {
        if let Some(own) = self.own(node) {
            self.drop_index(node, own);
        }
        if let Some(slot) = self.slots.get_mut(node.index() as usize)
            && slot.queued == Some(node)
        {
            slot.queued = None;
        }
    }

    /// The cursor for `node`'s children, `last` the last of them, at
    /// `origin` in the window, for a hit at `at`.
    pub(super) fn cursor(
        &self,
        node: NodeId,
        last: Option<NodeId>,
        origin: Point,
        at: Point,
        stack: &mut Vec<u32>,
    ) -> Cursor {
        let Some(own) = self.own(node) else {
            return Cursor::Scan(last);
        };
        let index = &self.indexes[own as usize];
        let state = if self.planted(Planted::RestructuredAnswers) {
            State::Fresh
        } else {
            index.state
        };
        match state {
            State::Fresh => open(own, origin, at, stack),
            State::Appended => Cursor::Tail {
                next: last,
                stop: *index.ids.last().expect("an index has a leaf"),
                index: own,
            },
            State::Stale => Cursor::Scan(last),
        }
    }

    /// The next child under `at` at a level whose origin is `origin`, by
    /// its `cursor`, and that child's origin; `None` once every child is
    /// passed.
    #[expect(clippy::too_many_arguments, reason = "the scan's borrowed parts")]
    pub(super) fn next_hit(
        &self,
        cursor: &mut Cursor,
        origin: Point,
        at: Point,
        table: &NodeTable,
        rects: &[[f32; 4]],
        visits: &mut Visits,
        stack: &mut Vec<u32>,
    ) -> Option<(NodeId, Point)> {
        let before = |child: NodeId| {
            table
                .node(child)
                .expect("a child is mounted")
                .prev_sibling()
        };
        loop {
            match *cursor {
                Cursor::Scan(next) => {
                    let child = next?;
                    *cursor = Cursor::Scan(before(child));
                    if let Some(found) = inside(rects, visits, child, origin, at) {
                        return Some((child, found));
                    }
                }
                Cursor::Tail { next, stop, index } => match next {
                    Some(child) if child != stop => {
                        *cursor = Cursor::Tail {
                            next: before(child),
                            stop,
                            index,
                        };
                        if let Some(found) = inside(rects, visits, child, origin, at) {
                            return Some((child, found));
                        }
                    }
                    _ => *cursor = open(index, origin, at, stack),
                },
                Cursor::Index {
                    index,
                    mark,
                    margin,
                } => {
                    let index = &self.indexes[index as usize];
                    return self
                        .descend(index, mark, margin, origin, at, table, rects, visits, stack);
                }
            }
        }
    }

    /// The index's next leaf under `at`, from the boxes on `stack` above
    /// `mark`.
    #[expect(clippy::too_many_arguments, reason = "the scan's borrowed parts")]
    fn descend(
        &self,
        index: &Index,
        mark: usize,
        margin: Point,
        origin: Point,
        at: Point,
        table: &NodeTable,
        rects: &[[f32; 4]],
        visits: &mut Visits,
        stack: &mut Vec<u32>,
    ) -> Option<(NodeId, Point)> {
        let local = Point::new(at.x - origin.x, at.y - origin.y);
        let reversed = self.planted(Planted::Reversed);
        while stack.len() > mark {
            let b = stack.pop().expect("a box above the mark") as usize;
            if b >= index.cap {
                // A leaf: the scan's own test, on the child's rect.
                let Some(&child) = index.ids.get(b - index.cap) else {
                    continue;
                };
                if !table.contains(child) {
                    continue;
                }
                if let Some(found) = inside(rects, visits, child, origin, at) {
                    return Some((child, found));
                }
                continue;
            }
            visits.hit_node();
            let [left, top, right, bottom] = index.boxes[b];
            if local.x >= left - margin.x
                && local.x < right + margin.x
                && local.y >= top - margin.y
                && local.y < bottom + margin.y
            {
                // The later half is popped first.
                let (first, second) = if reversed {
                    (2 * b + 1, 2 * b)
                } else {
                    (2 * b, 2 * b + 1)
                };
                stack.push(first as u32);
                stack.push(second as u32);
            }
        }
        None
    }

    /// Keep the indexes against frame `number`, once: refit what it moved
    /// and resized, then rebuild what was restructured.
    pub(super) fn keep(
        &mut self,
        number: u32,
        table: &NodeTable,
        rects: &[[f32; 4]],
        moved: &[NodeId],
        resized: &[NodeId],
        visits: &mut Visits,
    ) {
        if self.kept == number {
            return;
        }
        self.kept = number;
        if self.live > 0 && !self.planted(Planted::NoRefit) {
            for &node in moved.iter().chain(resized) {
                self.refit(node, rects);
            }
            self.settle();
        }
        if !self.queue.is_empty() {
            self.rebuild_queued(table, rects, visits);
        }
    }

    /// `node`'s leaf takes its rect, when the column's leaf is still its
    /// and its index is not restructured; the unions wait for `settle`.
    fn refit(&mut self, node: NodeId, rects: &[[f32; 4]]) {
        let Some(&slot) = self.slots.get(node.index() as usize) else {
            return;
        };
        let any_leaf = self.planted(Planted::StaleLeaf);
        let (at, leaf) = (slot.index as usize, slot.leaf as usize);
        let Some(index) = self.indexes.get_mut(at) else {
            return;
        };
        if index.state == State::Stale
            || leaf >= index.ids.len()
            || (index.ids[leaf] != node && !any_leaf)
        {
            return;
        }
        index.boxes[index.cap + leaf] = leaf_box(rects[node.index() as usize]);
        index.refits = index.refits.saturating_add(1);
        self.refitted.push((slot.index, slot.leaf));
    }

    /// The unions above the refitted leaves: a climb from each, or one
    /// refill of an index that more than a sixteenth of its leaves moved.
    fn settle(&mut self) {
        let Self {
            indexes, refitted, ..
        } = self;
        for &(at, leaf) in refitted.iter() {
            let index = &mut indexes[at as usize];
            if index.refits == DONE {
                continue;
            }
            if index.refits as usize > index.cap / 16 {
                index.fill();
                index.refits = DONE;
            } else {
                index.climb(index.cap + leaf as usize);
            }
        }
        for &(at, _) in refitted.iter() {
            indexes[at as usize].refits = 0;
        }
        refitted.clear();
    }

    fn rebuild_queued(&mut self, table: &NodeTable, rects: &[[f32; 4]], visits: &mut Visits) {
        let mut queue = std::mem::take(&mut self.queue);
        for &parent in &queue {
            let slot = &mut self.slots[parent.index() as usize];
            if slot.queued == Some(parent) {
                slot.queued = None;
            }
            if let Some(children) = table.children(parent) {
                self.rebuild(parent, children.len(), table, rects, visits);
            }
        }
        queue.clear();
        self.queue = queue;
        // Room for every leaf of every index's capacity to refit twice: a
        // no-op unless this upkeep built or regrew an index, which
        // allocates anyway.
        self.refitted.reserve(2 * self.capacity as usize);
    }

    /// `parent`, with `count` children: build, rebuild, extend or drop its
    /// index.
    fn rebuild(
        &mut self,
        parent: NodeId,
        count: usize,
        table: &NodeTable,
        rects: &[[f32; 4]],
        visits: &mut Visits,
    ) {
        match self.own(parent) {
            Some(own) if count < self.config.below.max(1) => self.drop_index(parent, own),
            Some(own) => {
                let index = &self.indexes[own as usize];
                let extends = index.state == State::Appended && count <= index.cap;
                if self.planted(Planted::NoRebuild) {
                    self.indexes[own as usize].state = State::Fresh;
                } else if extends {
                    self.extend(own, table, rects, visits);
                } else {
                    self.build(own, table, rects, visits);
                }
            }
            None if count > self.config.above => {
                let own = self.alloc(parent);
                self.build(own, table, rects, visits);
            }
            None => {}
        }
    }

    /// Index `own`'s leaves from its parent's children, in order.
    fn build(&mut self, own: u32, table: &NodeTable, rects: &[[f32; 4]], visits: &mut Visits) {
        let Self {
            indexes,
            slots,
            capacity,
            ..
        } = self;
        let index = &mut indexes[own as usize];
        let children = table
            .children(index.parent)
            .expect("a queued parent is mounted");
        let cap = children.len().next_power_of_two().max(2);
        *capacity = *capacity - index.cap as u32 + cap as u32;
        index.cap = cap;
        index.ids.clear();
        index.shifted = 0;
        index.ids.reserve(index.cap);
        index.boxes.clear();
        index.boxes.resize(2 * index.cap, EMPTY);
        if slots.len() < table.slots() as usize {
            slots.resize(table.slots() as usize, Slot::NONE);
        }
        for (leaf, child) in children.iter().enumerate() {
            index.ids.push(child);
            index.boxes[index.cap + leaf] = leaf_box(rects[child.index() as usize]);
            let slot = &mut slots[child.index() as usize];
            slot.index = own;
            slot.leaf = leaf as u32;
            visits.index_leaf();
        }
        index.fill();
        index.state = State::Fresh;
    }

    /// Index `own`'s leaves extended by the children appended after its
    /// last, which fit its capacity.
    fn extend(&mut self, own: u32, table: &NodeTable, rects: &[[f32; 4]], visits: &mut Visits) {
        let Self { indexes, slots, .. } = self;
        let index = &mut indexes[own as usize];
        if slots.len() < table.slots() as usize {
            slots.resize(table.slots() as usize, Slot::NONE);
        }
        let last = *index.ids.last().expect("an index has a leaf");
        let mut next = table.node(last).and_then(NodeRef::next_sibling);
        while let Some(child) = next {
            let leaf = index.ids.len();
            index.ids.push(child);
            let b = index.cap + leaf;
            index.boxes[b] = leaf_box(rects[child.index() as usize]);
            index.climb(b);
            let slot = &mut slots[child.index() as usize];
            slot.index = own;
            slot.leaf = leaf as u32;
            visits.index_leaf();
            next = table.node(child).and_then(NodeRef::next_sibling);
        }
        index.state = State::Fresh;
    }

    /// An index for `parent`, from the free list or new.
    fn alloc(&mut self, parent: NodeId) -> u32 {
        let own = if let Some(own) = self.free.pop() {
            self.indexes[own as usize].parent = parent;
            own
        } else {
            self.indexes.push(Index {
                parent,
                cap: 0,
                ids: Vec::new(),
                boxes: Vec::new(),
                state: State::Stale,
                refits: 0,
                shifted: 0,
                shift_kept: 0,
            });
            u32::try_from(self.indexes.len() - 1).expect("fewer than 2^32 indexes")
        };
        self.slot_mut(parent).own = own;
        self.live += 1;
        own
    }

    /// Free `parent`'s index `own`. Its leaves' columns go stale: a refit
    /// finds no leaf there.
    fn drop_index(&mut self, parent: NodeId, own: u32) {
        self.slot_mut(parent).own = NONE;
        let index = &mut self.indexes[own as usize];
        // A free index counts no capacity until its next build sets it.
        self.capacity -= index.cap as u32;
        index.cap = 0;
        index.ids.clear();
        index.state = State::Stale;
        self.free.push(own);
        self.live -= 1;
    }
}

/// An index's cursor from its root box, for a hit at `at` on a level at
/// `origin`.
fn open(index: u32, origin: Point, at: Point, stack: &mut Vec<u32>) -> Cursor {
    let mark = stack.len();
    stack.push(1);
    let margin = Point::new(
        (at.x.abs() + origin.x.abs() + 1.0) * SLACK,
        (at.y.abs() + origin.y.abs() + 1.0) * SLACK,
    );
    Cursor::Index {
        index,
        mark,
        margin,
    }
}

#[cfg(feature = "mutants")]
use HitMutant as Planted;

/// The mutants' names, which compile to nothing without the feature.
#[cfg(not(feature = "mutants"))]
#[derive(Debug, Clone, Copy)]
enum Planted {
    NoRefit,
    NoRebuild,
    Reversed,
    StaleLeaf,
    RestructuredAnswers,
    NoShift,
    ShiftKeepsSlots,
}

impl Phases {
    /// Keep the hit indexes against the last frame, once (see the module
    /// doc).
    pub(super) fn keep_hits(&mut self) {
        let Self {
            tree,
            layout,
            visits,
            number,
            ..
        } = self;
        let super::Tree {
            table, rects, hits, ..
        } = tree;
        hits.keep(
            *number,
            table,
            rects,
            &layout.moved,
            &layout.resized,
            visits,
        );
    }

    /// The parents with a hit index now.
    pub const fn hit_indexes(&self) -> usize {
        self.tree.hits.live as usize
    }

    /// The indexes made so far, live or on the free list.
    #[cfg(test)]
    pub(super) const fn hit_index_slots(&self) -> usize {
        self.tree.hits.indexes.len()
    }

    /// The refit list's length and capacity (F-742's growth test).
    #[cfg(test)]
    pub(super) const fn refit_room(&self) -> (usize, usize) {
        let refitted = &self.tree.hits.refitted;
        (refitted.len(), refitted.capacity())
    }

    /// Plant `mutant` on the hit indexes (the oracle's and the floors'
    /// tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_hits(&mut self, mutant: HitMutant) {
        self.tree.hits.mutant = Some(mutant);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{MountSpec, NodeKind};
    use crate::slots::At;

    /// A full queue drops the parents unmounted since they were queued,
    /// though their slots now hold nodes no one queued, and keeps the
    /// rest in order (F-185).
    #[test]
    fn a_full_queue_drops_the_parents_unmounted_since() {
        let mut table = NodeTable::with_capacity(64, 0);
        let spec = MountSpec::new(NodeKind::new(1));
        let root = table.mount(None, At::End, spec).unwrap();
        let mut hits = Hits::new(HitIndex::default());
        let mut live = Vec::new();
        for k in 0..40 {
            let parent = table.mount(Some(root), At::End, spec).unwrap();
            hits.restructure(parent, 40, Change::Other);
            if k % 2 == 0 {
                table.unmount(parent, |_| {}).unwrap();
                hits.gone(parent);
                // A node no one queues takes the slot.
                table.mount(Some(root), At::End, spec).unwrap();
            } else {
                live.push(parent);
            }
        }
        let len = hits.queue.len();
        assert!((live.len()..40).contains(&len), "{len} queued");
        let kept: Vec<_> = hits
            .queue
            .iter()
            .copied()
            .filter(|&parent| table.contains(parent))
            .collect();
        assert_eq!(kept, live);
    }
}
