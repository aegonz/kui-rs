//! Child slots: the ordered children of a node.
//!
//! Each node's children are a doubly linked list threaded through the node
//! table: every node keeps its first and last child, its previous and next
//! sibling, and its child count. Inserting a child anywhere, removing one
//! and moving one among its siblings each rewrite a fixed handful of links,
//! so none of them costs more with 100,000 siblings than with 10. The roots
//! (nodes mounted with no parent) form one more such list.
//!
//! A position is given by a sibling, not by an index: "before this child"
//! or "after that one", or the start or the end. A keyed reconcile places
//! each child after the one before it, so it never needs an index, and an
//! index would cost a walk of the siblings ahead of it.
//!
//! [`ChildSlots`] reads one node's children; [`Preorder`] walks a subtree
//! in tree order with no stack, so neither allocates.

#![forbid(unsafe_code)]

use std::fmt;
use std::iter::FusedIterator;

use crate::node::{NodeId, NodeTable};

/// Where a child goes among its siblings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum At {
    /// First.
    Start,
    /// Last.
    End,
    /// Just before this sibling.
    Before(NodeId),
    /// Just after this sibling.
    After(NodeId),
}

/// No node: the end of a list, or the parent of a root.
pub(crate) const NIL: u32 = u32::MAX;

/// [`At`] with its sibling resolved to an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pos {
    Start,
    End,
    Before(u32),
    After(u32),
}

/// One node's links: its own children (`first`, `last`, `len`) and its
/// place among its siblings (`prev`, `next`).
#[derive(Debug, Clone, Copy)]
struct Link {
    first: u32,
    last: u32,
    prev: u32,
    next: u32,
    len: u32,
}

const UNLINKED: Link = Link {
    first: NIL,
    last: NIL,
    prev: NIL,
    next: NIL,
    len: 0,
};

/// A list's ends and length: the roots' list.
#[derive(Debug, Clone, Copy)]
struct Head {
    first: u32,
    last: u32,
    len: u32,
}

/// Every node's links, by node index, and the roots' list. Parent `NIL`
/// names the roots' list.
#[derive(Debug, Clone)]
pub(crate) struct Links {
    nodes: Vec<Link>,
    roots: Head,
}

impl Links {
    pub(crate) const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            roots: Head {
                first: NIL,
                last: NIL,
                len: 0,
            },
        }
    }

    pub(crate) fn with_capacity(nodes: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(nodes),
            ..Self::new()
        }
    }

    /// Give node `index` no children and no siblings: a new slot is pushed,
    /// a reused one is cleared of its last occupant's links.
    pub(crate) fn reset(&mut self, index: u32) {
        let i = index as usize;
        if i == self.nodes.len() {
            self.nodes.push(UNLINKED);
        } else {
            self.nodes[i] = UNLINKED;
        }
    }

    pub(crate) fn first(&self, parent: u32) -> u32 {
        if parent == NIL {
            self.roots.first
        } else {
            self.nodes[parent as usize].first
        }
    }

    pub(crate) fn last(&self, parent: u32) -> u32 {
        if parent == NIL {
            self.roots.last
        } else {
            self.nodes[parent as usize].last
        }
    }

    pub(crate) fn len(&self, parent: u32) -> u32 {
        if parent == NIL {
            self.roots.len
        } else {
            self.nodes[parent as usize].len
        }
    }

    pub(crate) fn next(&self, child: u32) -> u32 {
        self.nodes[child as usize].next
    }

    pub(crate) fn prev(&self, child: u32) -> u32 {
        self.nodes[child as usize].prev
    }

    fn set_first(&mut self, parent: u32, child: u32) {
        if parent == NIL {
            self.roots.first = child;
        } else {
            self.nodes[parent as usize].first = child;
        }
    }

    fn set_last(&mut self, parent: u32, child: u32) {
        if parent == NIL {
            self.roots.last = child;
        } else {
            self.nodes[parent as usize].last = child;
        }
    }

    fn add_len(&mut self, parent: u32, up: bool) {
        let len = if parent == NIL {
            &mut self.roots.len
        } else {
            &mut self.nodes[parent as usize].len
        };
        if up {
            *len += 1;
        } else {
            *len -= 1;
        }
    }

    /// Put `child`, which is in no list, into `parent`'s list at `pos`. A
    /// sibling in `pos` must be in that list.
    pub(crate) fn link(&mut self, parent: u32, child: u32, pos: Pos) {
        let (prev, next) = match pos {
            Pos::Start => (NIL, self.first(parent)),
            Pos::End => (self.last(parent), NIL),
            Pos::Before(sibling) => (self.prev(sibling), sibling),
            Pos::After(sibling) => (sibling, self.next(sibling)),
        };
        let link = &mut self.nodes[child as usize];
        link.prev = prev;
        link.next = next;
        if prev == NIL {
            self.set_first(parent, child);
        } else {
            self.nodes[prev as usize].next = child;
        }
        if next == NIL {
            self.set_last(parent, child);
        } else {
            self.nodes[next as usize].prev = child;
        }
        self.add_len(parent, true);
    }

    /// Take `child` out of `parent`'s list. Its own children stay its own.
    pub(crate) fn unlink(&mut self, parent: u32, child: u32) {
        let Link { prev, next, .. } = self.nodes[child as usize];
        if prev == NIL {
            self.set_first(parent, next);
        } else {
            self.nodes[prev as usize].next = next;
        }
        if next == NIL {
            self.set_last(parent, prev);
        } else {
            self.nodes[next as usize].prev = prev;
        }
        let link = &mut self.nodes[child as usize];
        link.prev = NIL;
        link.next = NIL;
        self.add_len(parent, false);
    }

    /// The first node of `index`'s subtree in post-order: follow first
    /// children down to a leaf.
    pub(crate) fn first_leaf(&self, mut index: u32) -> u32 {
        loop {
            let first = self.nodes[index as usize].first;
            if first == NIL {
                return index;
            }
            index = first;
        }
    }
}

/// One node's children, in order (or the roots, from
/// [`NodeTable::roots`]).
///
/// A view of the table: it is `Copy`, and every read is O(1) except the
/// walk itself.
#[derive(Clone, Copy)]
pub struct ChildSlots<'a> {
    table: &'a NodeTable,
    parent: u32,
}

impl<'a> ChildSlots<'a> {
    pub(crate) const fn new(table: &'a NodeTable, parent: u32) -> Self {
        Self { table, parent }
    }

    /// How many children.
    #[must_use]
    pub fn len(self) -> usize {
        self.table.links.len(self.parent) as usize
    }

    /// Whether there is no child.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.table.links.len(self.parent) == 0
    }

    /// The first child.
    #[must_use]
    pub fn first(self) -> Option<NodeId> {
        self.table.id_of_linked(self.table.links.first(self.parent))
    }

    /// The last child.
    #[must_use]
    pub fn last(self) -> Option<NodeId> {
        self.table.id_of_linked(self.table.links.last(self.parent))
    }

    /// The children, first to last (reversible).
    #[must_use]
    pub fn iter(self) -> Siblings<'a> {
        Siblings {
            table: self.table,
            front: self.table.links.first(self.parent),
            back: self.table.links.last(self.parent),
            remaining: self.table.links.len(self.parent),
        }
    }
}

impl<'a> IntoIterator for ChildSlots<'a> {
    type Item = NodeId;
    type IntoIter = Siblings<'a>;

    fn into_iter(self) -> Siblings<'a> {
        self.iter()
    }
}

impl fmt::Debug for ChildSlots<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The iterator over one node's children ([`ChildSlots::iter`]).
#[derive(Clone)]
pub struct Siblings<'a> {
    table: &'a NodeTable,
    front: u32,
    back: u32,
    remaining: u32,
}

impl Iterator for Siblings<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        if self.remaining == 0 {
            return None;
        }
        let index = self.front;
        self.remaining -= 1;
        self.front = self.table.links.next(index);
        self.table.id_of_linked(index)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining as usize, Some(self.remaining as usize))
    }
}

impl DoubleEndedIterator for Siblings<'_> {
    fn next_back(&mut self) -> Option<NodeId> {
        if self.remaining == 0 {
            return None;
        }
        let index = self.back;
        self.remaining -= 1;
        self.back = self.table.links.prev(index);
        self.table.id_of_linked(index)
    }
}

impl ExactSizeIterator for Siblings<'_> {}

impl FusedIterator for Siblings<'_> {}

impl fmt::Debug for Siblings<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

/// A subtree in tree order, the root first ([`NodeTable::preorder`]).
///
/// It keeps no stack: from each node it steps to the first child, or else
/// to the next sibling of the nearest ancestor that has one, below the
/// root. [`Self::skip_children`] steps over the last node's subtree.
#[derive(Clone)]
pub struct Preorder<'a> {
    table: &'a NodeTable,
    root: u32,
    next: u32,
    /// The node `next` returned last.
    last: u32,
}

impl<'a> Preorder<'a> {
    pub(crate) const fn new(table: &'a NodeTable, root: u32) -> Self {
        Self {
            table,
            root,
            next: root,
            last: NIL,
        }
    }

    /// Go on past the subtree of the node `next` returned last, without
    /// visiting its descendants (nothing before the first `next`).
    pub fn skip_children(&mut self) {
        if self.last != NIL {
            self.next = self.past(self.last);
        }
    }

    /// The node after `index`'s subtree: the next sibling of `index` or of
    /// its nearest ancestor that has one, below the root.
    fn past(&self, mut index: u32) -> u32 {
        let links = &self.table.links;
        loop {
            if index == self.root {
                break NIL;
            }
            let next = links.next(index);
            if next != NIL {
                break next;
            }
            index = self.table.parent_index(index);
        }
    }
}

impl Iterator for Preorder<'_> {
    type Item = NodeId;

    // A hint: one step of a scan over every node (Tab's, F-619), which
    // the optimiser stopped inlining once the walk had one more caller.
    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        let current = self.next;
        if current == NIL {
            return None;
        }
        let first = self.table.links.first(current);
        self.next = if first == NIL {
            self.past(current)
        } else {
            first
        };
        self.last = current;
        self.table.id_of_linked(current)
    }
}

impl FusedIterator for Preorder<'_> {}

impl fmt::Debug for Preorder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model of one list: the children in order.
    fn check(links: &Links, parent: u32, model: &[u32]) {
        assert_eq!(links.len(parent) as usize, model.len());
        let mut forward = Vec::new();
        let mut index = links.first(parent);
        while index != NIL {
            forward.push(index);
            index = links.next(index);
        }
        assert_eq!(forward, model, "forward");
        let mut backward = Vec::new();
        let mut index = links.last(parent);
        while index != NIL {
            backward.push(index);
            index = links.prev(index);
        }
        backward.reverse();
        assert_eq!(backward, model, "backward");
    }

    #[test]
    fn links_follow_a_vector_model_through_random_edits() {
        // Node 0 is the parent; 1..=64 are children, in or out of its list.
        let mut links = Links::new();
        for index in 0..=64 {
            links.reset(index);
        }
        let mut model: Vec<u32> = Vec::new();
        let mut out: Vec<u32> = (1..=64).collect();
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for _ in 0..20_000 {
            match next(3) {
                0 if !out.is_empty() => {
                    let child = out.swap_remove(next(out.len()));
                    let (pos, at) = match (next(4), model.len()) {
                        (0, _) | (_, 0) => (Pos::Start, 0),
                        (1, len) => (Pos::End, len),
                        (2, len) => {
                            let k = next(len);
                            (Pos::Before(model[k]), k)
                        }
                        (_, len) => {
                            let k = next(len);
                            (Pos::After(model[k]), k + 1)
                        }
                    };
                    links.link(0, child, pos);
                    model.insert(at, child);
                }
                1 if !model.is_empty() => {
                    let child = model.remove(next(model.len()));
                    links.unlink(0, child);
                    out.push(child);
                }
                _ if model.len() > 1 => {
                    let child = model.remove(next(model.len()));
                    links.unlink(0, child);
                    let k = next(model.len());
                    links.link(0, child, Pos::After(model[k]));
                    model.insert(k + 1, child);
                }
                _ => {}
            }
            check(&links, 0, &model);
        }
    }

    #[test]
    fn the_roots_list_is_a_list_like_any_other() {
        let mut links = Links::new();
        for index in 0..3 {
            links.reset(index);
        }
        links.link(NIL, 0, Pos::End);
        links.link(NIL, 1, Pos::Start);
        links.link(NIL, 2, Pos::After(1));
        check(&links, NIL, &[1, 2, 0]);
        links.unlink(NIL, 2);
        check(&links, NIL, &[1, 0]);
    }
}
