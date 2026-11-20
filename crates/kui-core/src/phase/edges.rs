//! A window's read edges: who read which source, in which lane.
//!
//! A source is a cell's `CellId` index or a local's id (see
//! [`super::StateCx::local`]). Each read is one forward entry
//! `Fwd { src, back }` in its reader's list for the lane, in read order,
//! and one reverse entry `Rev { node, lane, back }` in the source's list;
//! each `back` is the entry's index in the other list. Only an immediate
//! repeat collapses: a reader that reads A, B, A has three entries, each
//! with its own reverse entry (the design note's repeat flag is not
//! needed: no entry is ever shared).
//!
//! Both kinds live in one arena each, in spans of power-of-two capacity
//! with a free list per size, so a span that grows moves and rewrites
//! nothing: a `back` is relative to its span's start. A node's six forward
//! spans sit behind one index ([`Edges::head_of`]), made on its first read.
//!
//! **Commit.** A reader's call compares each read with its previous list
//! at a cursor ([`super::Rd`]); the commit keeps the matched prefix,
//! removes the rest through their back pointers, last first, and appends
//! the divergent tail: O(previous + tail), and nothing at all when the
//! read set is unchanged. Every removal checks that its back pointer is in
//! bounds and names this reader; a swap-remove fixes the moved entry's
//! back pointer only when its reader is mounted and its forward entry
//! names this source, and drops an entry whose reader is gone.
//!
//! **Walk.** A source's change walks its reverse list, skipping and
//! pruning entries whose reader is unmounted (the safety net), and
//! rewrites its summary: the lanes that read it, with an overlay node's
//! Paint and Props in bits of their own. A summary may hold a stale lane
//! until the next walk rewrites it; it never lacks one.
//!
//! A source id freed and given again keeps its reverse list: the old
//! readers re-run once on the new source's first change (a spurious run,
//! as a reused `CellId` gives).

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::node::{NodeFlags, NodeId, NodeTable};
use crate::visits::Visits;

/// The lanes with edges: Build to Semantics.
pub(crate) const LANES: usize = 6;
/// A summary's bit for an overlay node's Paint.
pub(crate) const OVERLAY_PAINT: u8 = 1 << 6;
/// A summary's bit for an overlay node's Props.
pub(crate) const OVERLAY_PROPS: u8 = 1 << 7;

const NONE: u32 = u32::MAX;
const NO_CLASS: u8 = u8::MAX;

/// A planted edge bug (`mutants`), for the incremental oracle's tests.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeMutant {
    /// A commit leaves out the reverse entry of its tail's last read: that
    /// source's change no longer reaches the reader.
    DropEdge,
    /// A swap-remove does not fix the moved entry's back pointer.
    StaleBack,
}

/// A read, in its reader's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Fwd {
    pub(crate) src: u32,
    back: u32,
}

/// A reader, in its source's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Rev {
    node: NodeId,
    lane: u8,
    back: u32,
}

/// A run of an arena: `len` entries of `1 << class` room from `start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Span {
    start: u32,
    len: u32,
    class: u8,
}

impl Span {
    const EMPTY: Self = Self {
        start: 0,
        len: 0,
        class: NO_CLASS,
    };

    const fn room(self) -> u32 {
        if self.class == NO_CLASS {
            0
        } else {
            1 << self.class
        }
    }
}

/// Spans of `T` in one vector, with a free list per size.
#[derive(Debug)]
struct Arena<T> {
    items: Vec<T>,
    free: Vec<Vec<u32>>,
}

impl<T: Copy> Arena<T> {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            free: Vec::new(),
        }
    }

    fn slice(&self, span: Span) -> &[T] {
        &self.items[span.start as usize..(span.start + span.len) as usize]
    }

    fn at(&mut self, span: Span, at: u32) -> &mut T {
        &mut self.items[(span.start + at) as usize]
    }

    /// Append `item`, moving the span to a larger one when it is full;
    /// returns its index in the span.
    fn push(&mut self, span: &mut Span, item: T) -> u32 {
        if span.len == span.room() {
            let class = if span.class == NO_CLASS {
                1
            } else {
                span.class + 1
            };
            let start = match self.free.get_mut(class as usize).and_then(Vec::pop) {
                Some(start) => start,
                None => {
                    let start = u32::try_from(self.items.len()).expect("fewer than 2^32 edges");
                    self.items
                        .resize(self.items.len() + (1_usize << class), item);
                    start
                }
            };
            let old = span.start as usize;
            self.items
                .copy_within(old..old + span.len as usize, start as usize);
            let len = span.len;
            self.release(span);
            *span = Span { start, len, class };
        }
        let at = span.len;
        *self.at(*span, at) = item;
        span.len += 1;
        at
    }

    /// Remove the entry at `at` by moving the last one into it; returns the
    /// moved entry.
    fn swap_remove(&mut self, span: &mut Span, at: u32) -> Option<T> {
        span.len -= 1;
        (at != span.len).then(|| {
            let moved = *self.at(*span, span.len);
            *self.at(*span, at) = moved;
            moved
        })
    }

    fn release(&mut self, span: &mut Span) {
        if span.class != NO_CLASS {
            let class = span.class as usize;
            if self.free.len() <= class {
                self.free.resize_with(class + 1, Vec::new);
            }
            self.free[class].push(span.start);
        }
        *span = Span::EMPTY;
    }
}

/// A window's read edges. See the module doc.
#[derive(Debug)]
pub(crate) struct Edges {
    fwd: Arena<Fwd>,
    rev: Arena<Rev>,
    /// Each reader's forward spans, by lane.
    heads: Vec<[Span; LANES]>,
    /// A node index's head, or `NONE`.
    head_of: Vec<u32>,
    free_heads: Vec<u32>,
    /// Each source's reverse span.
    revs: Vec<Span>,
    /// Each source's lanes, as of its last walk or later.
    summary: Vec<u8>,
    /// Each source's last walk, by propagation number: a source marked
    /// many times in one propagation walks once.
    walked: Vec<u32>,
    #[cfg(feature = "mutants")]
    mutant: Option<EdgeMutant>,
}

/// `lane`'s summary bit for a reader with `flags`.
fn summary_bit(table: &NodeTable, node: NodeId, lane: u8) -> u8 {
    let overlay = table
        .node(node)
        .is_some_and(|node| node.flags().contains(NodeFlags::OVERLAY));
    match (overlay, lane) {
        (true, super::PAINT) => OVERLAY_PAINT,
        (true, super::PROPS) => OVERLAY_PROPS,
        _ => 1 << lane,
    }
}

impl Edges {
    /// Forget every source's last walk (the propagation number wrapped).
    pub(crate) fn reset_walks(&mut self) {
        self.walked.fill(0);
    }

    pub(crate) fn new(nodes: usize, sources: usize) -> Self {
        Self {
            fwd: Arena::new(),
            rev: Arena::new(),
            heads: Vec::with_capacity(nodes),
            head_of: Vec::with_capacity(nodes),
            free_heads: Vec::new(),
            revs: vec![Span::EMPTY; sources],
            summary: vec![0; sources],
            walked: vec![0; sources],
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    #[cfg(feature = "mutants")]
    pub(crate) const fn plant(&mut self, mutant: EdgeMutant) {
        self.mutant = Some(mutant);
    }

    /// `DropEdge` is planted.
    #[cfg(feature = "mutants")]
    fn drops_edges(&self) -> bool {
        self.mutant == Some(EdgeMutant::DropEdge)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn drops_edges(&self) -> bool {
        false
    }

    /// `StaleBack` is planted.
    #[cfg(feature = "mutants")]
    fn keeps_stale_backs(&self) -> bool {
        self.mutant == Some(EdgeMutant::StaleBack)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn keeps_stale_backs(&self) -> bool {
        false
    }

    fn head(&self, node: NodeId) -> Option<usize> {
        let head = *self.head_of.get(node.index() as usize)?;
        (head != NONE).then_some(head as usize)
    }

    /// `node`'s reads in `lane`, in order.
    pub(crate) fn fwd(&self, node: NodeId, lane: u8) -> &[Fwd] {
        self.head(node)
            .map_or(&[], |head| self.fwd.slice(self.heads[head][lane as usize]))
    }

    /// `node`'s flags changed: add its summary bits, as the flags now give
    /// them, to each source it reads (the old bits stay until a walk).
    pub(crate) fn reflag(&mut self, table: &NodeTable, node: NodeId) {
        let Some(&head) = self.head_of.get(node.index() as usize) else {
            return;
        };
        if head == NONE {
            return;
        }
        for lane in 0..LANES {
            let bit = summary_bit(table, node, lane as u8);
            for fwd in self.fwd.slice(self.heads[head as usize][lane]) {
                self.summary[fwd.src as usize] |= bit;
            }
        }
    }

    /// The lanes reading `src`, as of its last walk or later.
    pub(crate) fn summary(&self, src: u32) -> u8 {
        self.summary.get(src as usize).copied().unwrap_or(0)
    }

    fn fwd_entry(&mut self, node: NodeId, lane: u8, at: u32) -> Option<&mut Fwd> {
        let span = self.heads[self.head(node)?][lane as usize];
        (at < span.len).then(|| self.fwd.at(span, at))
    }

    /// Remove the reverse entry at `at` of `src`'s list, if it names
    /// (`node`, `lane`).
    fn remove_rev(&mut self, table: &NodeTable, src: u32, at: u32, node: NodeId, lane: u8) {
        let Some(&span) = self.revs.get(src as usize) else {
            return;
        };
        if at >= span.len {
            return;
        }
        let rev = *self.rev.at(span, at);
        if rev.node == node && rev.lane == lane {
            self.take_rev(table, src, at);
        }
    }

    /// Swap-remove `src`'s reverse entry at `at`. The moved entry's back
    /// pointer is fixed when its reader is mounted and names `src` there;
    /// an entry whose reader is gone is removed too.
    fn take_rev(&mut self, table: &NodeTable, src: u32, at: u32) {
        let mut span = self.revs[src as usize];
        let mut moved = self.rev.swap_remove(&mut span, at);
        while let Some(entry) = moved {
            if !table.contains(entry.node) {
                moved = (at < span.len)
                    .then(|| self.rev.swap_remove(&mut span, at))
                    .flatten();
                continue;
            }
            if self.keeps_stale_backs() {
                break;
            }
            if let Some(fwd) = self.fwd_entry(entry.node, entry.lane, entry.back)
                && fwd.src == src
            {
                fwd.back = at;
            }
            break;
        }
        self.revs[src as usize] = span;
    }

    fn ensure_source(&mut self, src: u32) {
        let need = src as usize + 1;
        if self.revs.len() < need {
            self.revs.resize(need, Span::EMPTY);
            self.summary.resize(need, 0);
            self.walked.resize(need, 0);
        }
    }

    /// Commit `node`'s reads in `lane`: keep the first `keep`, then
    /// `tail`. Counts each entry written or removed.
    pub(crate) fn commit(
        &mut self,
        table: &NodeTable,
        node: NodeId,
        lane: u8,
        keep: u32,
        tail: &[u32],
        visits: &mut Visits,
    ) {
        let index = node.index() as usize;
        let head = match self.head(node) {
            Some(head) => head,
            None if tail.is_empty() => return,
            None => {
                let head = self.free_heads.pop().unwrap_or_else(|| {
                    self.heads.push([Span::EMPTY; LANES]);
                    (self.heads.len() - 1) as u32
                });
                if self.head_of.len() <= index {
                    self.head_of.resize(index + 1, NONE);
                }
                self.head_of[index] = head;
                head as usize
            }
        };
        let l = lane as usize;
        while self.heads[head][l].len > keep {
            let span = &mut self.heads[head][l];
            span.len -= 1;
            let fwd = *self.fwd.at(*span, span.len);
            self.remove_rev(table, fwd.src, fwd.back, node, lane);
            visits.edge_write();
        }
        let bit = summary_bit(table, node, lane);
        for (n, &src) in tail.iter().enumerate() {
            self.ensure_source(src);
            let s = src as usize;
            let at = self.heads[head][l].len;
            let mut back = self.rev.push(
                &mut self.revs[s],
                Rev {
                    node,
                    lane,
                    back: at,
                },
            );
            if n + 1 == tail.len() && self.drops_edges() {
                self.revs[s].len -= 1;
                back = NONE;
            }
            self.fwd.push(&mut self.heads[head][l], Fwd { src, back });
            self.summary[s] |= bit;
            visits.edge_write();
        }
    }

    /// `node` was unmounted: remove its reverse entries through its
    /// forward ones, and free its spans.
    pub(crate) fn unmount(&mut self, table: &NodeTable, node: NodeId, visits: &mut Visits) {
        let Some(head) = self.head(node) else {
            return;
        };
        for lane in 0..LANES {
            while self.heads[head][lane].len > 0 {
                let span = &mut self.heads[head][lane];
                span.len -= 1;
                let fwd = *self.fwd.at(*span, span.len);
                self.remove_rev(table, fwd.src, fwd.back, node, lane as u8);
                visits.edge_write();
            }
            self.fwd.release(&mut self.heads[head][lane]);
        }
        self.head_of[node.index() as usize] = NONE;
        self.free_heads.push(head as u32);
    }

    /// `src` changed: report each mounted reader's (node, lane) to `hit`,
    /// prune the entries of unmounted ones, and rewrite the summary. A
    /// source already walked in propagation `pass` is not walked again.
    pub(crate) fn walk(
        &mut self,
        table: &mut NodeTable,
        src: u32,
        pass: u32,
        visits: &mut Visits,
        mut hit: impl FnMut(&mut NodeTable, NodeId, u8),
    ) {
        let Some(walked) = self.walked.get_mut(src as usize) else {
            return;
        };
        if std::mem::replace(walked, pass) == pass {
            return;
        }
        let mut summary = 0;
        let mut at = 0;
        while at < self.revs[src as usize].len {
            let rev = *self.rev.at(self.revs[src as usize], at);
            visits.edge_walked();
            if !table.contains(rev.node) {
                self.take_rev(table, src, at);
                continue;
            }
            summary |= summary_bit(table, rev.node, rev.lane);
            hit(table, rev.node, rev.lane);
            at += 1;
        }
        self.summary[src as usize] = summary;
    }

    /// Both directions agree: every mounted reader's forward entry has the
    /// reverse entry its back pointer names, and every reverse entry names
    /// a mounted reader whose forward entry points back at it.
    pub(crate) fn check(&self, table: &NodeTable) -> Result<(), String> {
        for (index, &head) in self.head_of.iter().enumerate() {
            if head == NONE {
                continue;
            }
            let Some(node) = table.id_at(index as u32) else {
                return Err(format!("slot {index} has edges and no node"));
            };
            for lane in 0..LANES {
                for (at, fwd) in self
                    .fwd
                    .slice(self.heads[head as usize][lane])
                    .iter()
                    .enumerate()
                {
                    let span = self
                        .revs
                        .get(fwd.src as usize)
                        .copied()
                        .unwrap_or(Span::EMPTY);
                    let rev =
                        (fwd.back < span.len).then(|| self.rev.slice(span)[fwd.back as usize]);
                    let want = Rev {
                        node,
                        lane: lane as u8,
                        back: at as u32,
                    };
                    if rev != Some(want) {
                        return Err(format!(
                            "{node:?} lane {lane} read {at} ({fwd:?}) points at {rev:?}"
                        ));
                    }
                }
            }
        }
        for (src, &span) in self.revs.iter().enumerate() {
            for (at, rev) in self.rev.slice(span).iter().enumerate() {
                if !table.contains(rev.node) {
                    return Err(format!("source {src} keeps unmounted reader {rev:?}"));
                }
                let fwd = self.fwd(rev.node, rev.lane).get(rev.back as usize);
                if fwd
                    != Some(&Fwd {
                        src: src as u32,
                        back: at as u32,
                    })
                {
                    return Err(format!("source {src} reader {rev:?} points at {fwd:?}"));
                }
            }
        }
        Ok(())
    }

    /// A hash of every live entry: equal while no edge is written.
    pub(crate) fn fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for (index, &head) in self.head_of.iter().enumerate() {
            if head != NONE {
                index.hash(&mut hasher);
                for span in &self.heads[head as usize] {
                    self.fwd.slice(*span).hash(&mut hasher);
                }
            }
        }
        for &span in &self.revs {
            self.rev.slice(span).hash(&mut hasher);
        }
        hasher.finish()
    }
}
