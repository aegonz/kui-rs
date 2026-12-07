//! Draw-order labels: one `u64` per node that rises along the whole
//! table's tree order (the roots in order, each subtree in pre-order).
//!
//! A segment's draw-order key is its node's label, and the topmost-hit
//! tie-break compares two labels: "A draws before B" is one compare, with
//! no walk to a common ancestor.
//!
//! **When labels are given.** A mount leaves its node unlabelled, and a
//! move clears the labels of the moved subtree, so an unlabelled node's
//! whole subtree is unlabelled. [`NodeTable::label_pending`] then labels
//! them in one batch. Each run of unlabelled nodes between two labelled
//! ones (in tree order) is spread evenly over the gap between their labels,
//! or [`END_STEP`] apart past the last label. Build mounts a tree level by
//! level, so a label given at each mount would split one gap again at each
//! level, and a few levels would use it up. A batch costs O(the new nodes)
//! whatever order they were mounted in.
//!
//! **When a gap is too small** for its run, a window of labels around it is
//! respread, as in Bender, Cole, Demaine, Farach-Colton and Zito, "Two
//! simplified algorithms for maintaining order in a list" (ESA 2002):
//! - take the smallest aligned range of 2^i labels around the gap whose
//!   nodes, the new ones included, number at most 2^i / 1.5^i;
//! - spread them evenly over it.
//!
//! That is O(log n) relabels per labelled node, amortized. A window of 2^63
//! labels takes 2^63 / 1.5^63, about 6.7 * 10^7 nodes, more than the
//! table's [`NodeTable::MAX_NODES`], so a respread always finds a window.
//! [`OrderStats`] counts the labels given, the labelled nodes a respread
//! moved, and the largest window.
//!
//! **Respreads are routine, not rare.** Rows put again and again next to
//! one fixed neighbour (a virtual list scrolled up) divide that gap every
//! frame, so a list of 40 rows of 6 nodes respreads about one frame in
//! three, relabelling some 20 unmoved nodes a frame on average and up to
//! the whole list (measured in the tests). A respread never changes the
//! order of the nodes it relabels, among themselves or against any other
//! labelled node, so the callback marks those labels [`LabelChange::Kept`]:
//! a consumer can rewrite their keys without sorting again. Only
//! [`LabelChange::Placed`] labels (new and moved nodes) take a new place.

use super::{NodeId, NodeTable};
use crate::slots::NIL;

/// The label of a node that has none yet.
pub(super) const UNLABELLED: u64 = 0;

/// The gap left after each node labelled past the last label: a gap that
/// takes 32 single inserts at one point (each halves it), and room for
/// 2^32 such nodes in the label space.
pub const END_STEP: u64 = 1 << 32;

/// A window of 2^i labels overflows past 2^i / `DENSITY_BASE`^i nodes. 1.5
/// is about the largest base whose whole space, 2^64 / base^64, still takes
/// [`NodeTable::MAX_NODES`] (past about 1.54 it would not); on 100,000
/// inserts at one point it relabels 10.5 nodes per insert, against 25 at
/// 1.2 and 76 at 1.1.
const DENSITY_BASE: f64 = 1.5;

/// How a node's label changed ([`NodeTable::label_pending`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelChange {
    /// The node was mounted or moved: its place in draw order is new.
    Placed,
    /// A respread gave the node a new label, and it kept its place against
    /// every other labelled node: applying all of one call's `Kept` labels
    /// together leaves every order between existing labels as it was.
    Kept,
}

/// What the table's labelling has done since it was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OrderStats {
    /// Labels given: new nodes', moved nodes', and respread ones.
    pub labelled: u64,
    /// Labelled nodes given a new label by a respread.
    pub relabelled: u64,
    /// Respreads.
    pub respreads: u64,
    /// The most nodes one respread spread.
    pub largest_window: u32,
}

impl NodeTable {
    /// Label every node mounted or moved since the last call, calling
    /// `on_label` for each node whose label is new or changed: the new and
    /// moved nodes ([`LabelChange::Placed`]), and the labelled nodes a
    /// respread gave a new label ([`LabelChange::Kept`]). Afterwards labels
    /// rise strictly along tree order, every root's subtree after the root
    /// before it.
    ///
    /// O(the nodes labelled), plus a respread when a gap is too small
    /// (module doc). Allocates nothing.
    pub fn label_pending(&mut self, mut on_label: impl FnMut(NodeId, u64, LabelChange)) {
        let mut next = 0;
        while let Some(&id) = self.pending.get(next) {
            next += 1;
            let Some(index) = self.index_of(id) else {
                continue;
            };
            if self.label[index as usize] == UNLABELLED {
                self.label_run(index, &mut on_label);
            }
        }
        self.pending.clear();
    }

    /// Whether a mount or a move waits for [`NodeTable::label_pending`].
    #[must_use]
    pub fn labels_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// What the table's labelling has done since it was made.
    #[must_use]
    pub const fn order_stats(&self) -> OrderStats {
        OrderStats {
            labelled: self.order_labelled,
            relabelled: self.order_relabelled,
            respreads: self.order_respreads,
            largest_window: self.order_largest_window,
        }
    }

    /// `id` was mounted or moved under `parent` (`NIL` for a root): list
    /// it if the parent has a label (otherwise the parent's run labels it).
    ///
    /// An unmount leaves its id in the list, so mounts and unmounts with no
    /// labelling between them would grow it without bound. A full list
    /// first drops every entry that is dead or labelled: no node is listed
    /// twice, so what is left is at most the live nodes.
    pub(super) fn wants_label(&mut self, id: NodeId, parent: u32) {
        if parent != NIL && self.label[parent as usize] == UNLABELLED {
            return;
        }
        if self.pending.len() == self.pending.capacity() {
            let (ids, label) = (&self.ids, &self.label);
            self.pending
                .retain(|&id| ids.contains(id) && label[id.index() as usize] == UNLABELLED);
        }
        self.pending.push(id);
    }

    /// Clear the labels of `root`'s subtree, which a move put elsewhere in
    /// tree order, and list it. O(the subtree).
    pub(super) fn unlabel(&mut self, id: NodeId, root: u32) {
        if self.label[root as usize] == UNLABELLED {
            // Unlabelled already: listed, or under an unlabelled parent.
            return;
        }
        let mut at = root;
        while at != NIL {
            self.label[at as usize] = UNLABELLED;
            at = self.next_in_subtree(at, root);
        }
        self.wants_label(id, self.parent[root as usize]);
    }

    /// Label the run of unlabelled nodes that holds `index`.
    fn label_run(&mut self, index: u32, on_label: &mut impl FnMut(NodeId, u64, LabelChange)) {
        let before = self.labelled_before(index);
        let first = if before == NIL {
            self.links.first(NIL)
        } else {
            self.next_in_order(before)
        };
        let mut count: u64 = 0;
        let mut after = first;
        while after != NIL && self.label[after as usize] == UNLABELLED {
            count += 1;
            after = self.next_in_order(after);
        }
        let low = if before == NIL {
            0
        } else {
            self.label[before as usize]
        };
        let step = if after == NIL {
            END_STEP.min((u64::MAX - low) / count)
        } else {
            (self.label[after as usize] - low) / (count + 1)
        };
        if step == 0 {
            self.respread(before, first, count, after, on_label);
            return;
        }
        let mut at = first;
        let mut label = low;
        for _ in 0..count {
            label += step;
            self.give(at, label, LabelChange::Placed, on_label);
            at = self.next_in_order(at);
        }
    }

    /// Respread the smallest window around the run of `count` unlabelled
    /// nodes from `first` (between labelled `before` and `after`, either
    /// `NIL` at an end) that is not overflowing (module doc).
    fn respread(
        &mut self,
        before: u32,
        first: u32,
        count: u64,
        after: u32,
        on_label: &mut impl FnMut(NodeId, u64, LabelChange),
    ) {
        let low = if before == NIL {
            0
        } else {
            u128::from(self.label[before as usize])
        };
        // The window's nodes run from `start` to just before `end`; the
        // next nodes outside it are `back` and `end`.
        let (mut start, mut back, mut end) = (first, before, after);
        let mut nodes = count;
        for bits in 1..=64_u32 {
            let size = 1_u128 << bits;
            let window_low = low & !(size - 1);
            let window_high = window_low + size;
            while back != NIL {
                let label = self.label[back as usize];
                if label != UNLABELLED && u128::from(label) < window_low {
                    break;
                }
                start = back;
                nodes += 1;
                back = self.prev_in_order(back);
            }
            while end != NIL {
                let label = self.label[end as usize];
                if label != UNLABELLED && u128::from(label) >= window_high {
                    break;
                }
                nodes += 1;
                end = self.next_in_order(end);
            }
            // Unreached while the table holds at most MAX_NODES (a 2^63
            // window takes them all); the whole space takes any count.
            let fits = bits == 64 || (nodes as f64) * DENSITY_BASE.powi(bits as i32) <= size as f64;
            if fits {
                self.spread(start, nodes, window_low, size, on_label);
                return;
            }
        }
    }

    /// Give the `nodes` nodes from `start`, in tree order, labels spread
    /// evenly over `[low, low + size)`.
    fn spread(
        &mut self,
        start: u32,
        nodes: u64,
        low: u128,
        size: u128,
        on_label: &mut impl FnMut(NodeId, u64, LabelChange),
    ) {
        let step = size / (u128::from(nodes) + 1);
        let mut at = start;
        let mut label = low;
        let mut moved = 0;
        for _ in 0..nodes {
            label += step;
            let old = self.label[at as usize];
            let new = u64::try_from(label).expect("a window ends at or below 2^64");
            if old != new {
                let change = if old == UNLABELLED {
                    LabelChange::Placed
                } else {
                    moved += 1;
                    LabelChange::Kept
                };
                self.give(at, new, change, on_label);
            }
            at = self.next_in_order(at);
        }
        self.order_relabelled += moved;
        self.order_respreads += 1;
        self.order_largest_window = self
            .order_largest_window
            .max(u32::try_from(nodes).unwrap_or(u32::MAX));
    }

    fn give(
        &mut self,
        index: u32,
        label: u64,
        change: LabelChange,
        on_label: &mut impl FnMut(NodeId, u64, LabelChange),
    ) {
        self.label[index as usize] = label;
        self.order_labelled += 1;
        let id = self
            .ids
            .live_at(index)
            .expect("a node in tree order is mounted");
        on_label(id, label, change);
    }

    /// The nearest labelled node before `index` in tree order, or `NIL`.
    /// An unlabelled node's subtree is unlabelled, so whole subtrees are
    /// skipped: O(depth plus the unlabelled siblings passed).
    fn labelled_before(&self, mut index: u32) -> u32 {
        loop {
            let prev = self.links.prev(index);
            if prev == NIL {
                let parent = self.parent[index as usize];
                if parent == NIL || self.label[parent as usize] != UNLABELLED {
                    return parent;
                }
                index = parent;
            } else if self.label[prev as usize] == UNLABELLED {
                index = prev;
            } else {
                return self.last_labelled_in(prev);
            }
        }
    }

    /// The last labelled node of labelled `index`'s subtree in tree order.
    fn last_labelled_in(&self, mut index: u32) -> u32 {
        loop {
            let mut child = self.links.last(index);
            while child != NIL && self.label[child as usize] == UNLABELLED {
                child = self.links.prev(child);
            }
            if child == NIL {
                return index;
            }
            index = child;
        }
    }

    /// The node after `index` in the whole table's tree order, or `NIL`.
    pub(super) fn next_in_order(&self, mut index: u32) -> u32 {
        let first = self.links.first(index);
        if first != NIL {
            return first;
        }
        loop {
            let next = self.links.next(index);
            if next != NIL {
                return next;
            }
            index = self.parent[index as usize];
            if index == NIL {
                return NIL;
            }
        }
    }

    /// The node before `index` in the whole table's tree order, or `NIL`.
    fn prev_in_order(&self, index: u32) -> u32 {
        let prev = self.links.prev(index);
        if prev == NIL {
            return self.parent[index as usize];
        }
        let mut at = prev;
        loop {
            let last = self.links.last(at);
            if last == NIL {
                return at;
            }
            at = last;
        }
    }

    /// The node after `index` in `root`'s subtree, in tree order, or `NIL`.
    fn next_in_subtree(&self, mut index: u32, root: u32) -> u32 {
        let first = self.links.first(index);
        if first != NIL {
            return first;
        }
        loop {
            if index == root {
                return NIL;
            }
            let next = self.links.next(index);
            if next != NIL {
                return next;
            }
            index = self.parent[index as usize];
        }
    }
}
