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
//! A span goes back to its free list when it moves to a larger class,
//! when its reader unmounts or its memo is removed (the forward ones),
//! and when a removal empties it or its source is freed (a reverse one).
//! A span is taken from and given back to its own size class only: no
//! class splits, merges or lends to another. So a list that shows new
//! rows, each reading a source no reader read before, takes the room the
//! rows that left gave back in the same class: once each class holds room
//! for its most spans live at once, a step or a jump grows neither arena.
//! Rows of another shape (a row that reads three per-row sources where the
//! warm rows read five) find few spans in their class and grow its arena
//! until that class's peak, so a zero-allocation check warms on every row
//! shape the list shows. The free lists are linked through the free spans
//! themselves (a free span's first entry holds the next one's start), and
//! the free heads through their first lane, so giving a span or a head
//! back, or taking a free one, never allocates: an arena takes room only
//! where it grows, and the heads only where a head is made.
//! A frame that mounts allocates anyway, and at its end each arena gets
//! room past its length for a fresh span of every class up to the largest
//! it holds, and the heads room for every node ([`Edges::fit`], F-746): a
//! later frame whose reads change (a crossing that moves the readers of a
//! source to a source none read before, whose span grows through its
//! classes while the old one is still held) takes that room and allocates
//! nothing, unless it needs more spans than that at once.
//! The per-source columns are sized for a state's ids when the state is
//! inserted ([`Edges::reserve`]), in a lease or a node's init, and for the cells' ids from
//! the start, so a frame's first read of a source grows no column; so is
//! the push-down's work list, for its memos.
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
//! until the next walk rewrites it; it never lacks one. A source whose
//! last reader leaves has none: its span goes back and its summary is
//! cleared at once, so a change to it wakes no lane.
//!
//! **Freed sources.** A removed state's locals' and memos' ids are freed
//! with their edges ([`Edges::free_source`], F-370): the reverse list goes,
//! each live reader's forward list closes up over the entry it names, and
//! the summary is cleared, so an id given again starts with no reader and
//! no stale lane. A reader still mounted keeps its other reads, and runs
//! no more on the old source's account; a memo reader's inputs lose the
//! removed memos too (`Memos::drop_dead_inputs`). A list closed up may
//! hold an immediate repeat (A, B, A loses B), harmless until the reader's
//! next commit, which logs the repeat once. A `CellId` is freed by its
//! last handle's drop, on any thread, so its reverse list stays: its old
//! readers re-run once on the new cell's first change (a spurious run).
//!
//! **Memos** (see `memo`) are a reader kind: a memo's reads are one
//! forward span of its own, and their reverse entries carry the lane
//! [`MEMO`] and the memo's handle in the node's place, so they are pruned
//! by the memo slot's liveness, not the node table's. A per-source column
//! names a source's memo span. A memo reader's summary bit is the memo's
//! own summary, its readers' lanes: when a memo's summary gains a bit (a
//! reader in a new lane commits), the bit is pushed down its forward list,
//! through chains (`push_down`), so a source's summary never lacks a lane
//! a memo above it is read in.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::memo::MemoKey;
use crate::node::{NodeFlags, NodeId, NodeTable};
use crate::visits::Visits;

/// The lanes with edges: Build to Semantics.
pub(crate) const LANES: usize = 6;
/// A summary's bit for an overlay node's Paint.
pub(crate) const OVERLAY_PAINT: u8 = 1 << 6;
/// A summary's bit for an overlay node's Props.
pub(crate) const OVERLAY_PROPS: u8 = 1 << 7;
/// The lane of a memo reader's reverse entry.
pub(crate) const MEMO: u8 = 6;

const NONE: u32 = u32::MAX;
const NO_CLASS: u8 = u8::MAX;

/// A planted edge bug (`mutants`), for the incremental oracle's tests.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeMutant {
    /// A commit leaves out the reverse entry of its tail's last read: that
    /// source's change no longer reaches the reader.
    DropEdge,
    /// `DropEdge` in the Paint lane alone: a Paint reader misses a change
    /// while layout stays right.
    DropPaintEdge,
    /// A swap-remove does not fix the moved entry's back pointer.
    StaleBack,
}

/// A read, in its reader's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Fwd {
    pub(crate) src: u32,
    back: u32,
}

/// A reader, in its source's list: a node's lane, or (lane [`MEMO`]) a
/// memo, whose handle `node` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Rev {
    node: NodeId,
    lane: u8,
    back: u32,
}

/// A source's reader, as a walk reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reader {
    /// A node, in a lane.
    Node(NodeId, u8),
    /// A memo.
    Memo(MemoKey),
}

impl Rev {
    fn reader(self) -> Reader {
        if self.lane == MEMO {
            Reader::Memo(self.node.cast())
        } else {
            Reader::Node(self.node, self.lane)
        }
    }
}

/// A memo's own edges: its slot's occupant, its source id, and its reads.
#[derive(Debug, Clone, Copy)]
struct MemoSpan {
    key: Option<MemoKey>,
    src: u32,
    fwd: Span,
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

/// An arena entry that can hold a free span's link: a free span's entries
/// are read by nothing, so its first entry's `back` holds the start of the
/// next free span of its class.
trait Link: Copy {
    fn next(self) -> u32;
    fn set_next(&mut self, next: u32);
}

impl Link for Fwd {
    fn next(self) -> u32 {
        self.back
    }

    fn set_next(&mut self, next: u32) {
        self.back = next;
    }
}

impl Link for Rev {
    fn next(self) -> u32 {
        self.back
    }

    fn set_next(&mut self, next: u32) {
        self.back = next;
    }
}

/// How many span classes an arena has: a class's room is `1 << class`
/// entries of a `u32`-indexed arena.
const CLASSES: usize = 32;

/// Spans of `T` in one vector, with a free list per size linked through
/// the free spans themselves ([`Link`]): giving a span back or taking one
/// never allocates.
#[derive(Debug)]
struct Arena<T> {
    items: Vec<T>,
    /// Each class's first free span's start, or `NONE`.
    free: [u32; CLASSES],
    /// The largest class a span was made of.
    top: u8,
}

impl<T: Link> Arena<T> {
    const fn new() -> Self {
        Self {
            items: Vec::new(),
            free: [NONE; CLASSES],
            top: 0,
        }
    }

    /// Room past the arena's length for a fresh span of each class up to
    /// its largest, if it holds any: `(2 << top) - 2` entries, as a span's
    /// first class is 1 ([`Self::push`]). What a source's span growing
    /// through its classes, beside a held span of the top class, can take
    /// before either is given back.
    fn fit(&mut self) {
        if !self.items.is_empty() {
            self.items.reserve((2 << self.top) - 2);
        }
    }

    /// A free span of `class`, off its list.
    fn take(&mut self, class: u8) -> Option<u32> {
        let first = &mut self.free[class as usize];
        (*first != NONE).then(|| {
            let start = *first;
            *first = self.items[start as usize].next();
            start
        })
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
            let start = match self.take(class) {
                Some(start) => start,
                None => self.grow(class, item),
            };
            // The entries move before the old span is released: the release
            // writes its first entry (the free list's link).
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

    /// A new span of `class`, at the arena's end: the one place the arena
    /// takes room from the allocator.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, class: u8, item: T) -> u32 {
        self.top = self.top.max(class);
        let start = u32::try_from(self.items.len()).expect("fewer than 2^32 edges");
        self.items
            .resize(self.items.len() + (1_usize << class), item);
        start
    }

    /// Give `span` back to its class's free list (its first entry links
    /// the list's old first) and leave it empty.
    fn release(&mut self, span: &mut Span) {
        if span.class != NO_CLASS {
            let first = &mut self.free[span.class as usize];
            debug_assert_ne!(*first, span.start, "a span released twice");
            self.items[span.start as usize].set_next(*first);
            *first = span.start;
        }
        *span = Span::EMPTY;
    }

    /// Each entry is in one span, held or free, once: `held` is the held
    /// spans' room. A span dropped without its release, or released twice
    /// (a cycle in its list), fails it.
    fn check_room(&self, held: usize, arena: &str) -> Result<(), String> {
        let entries = self.items.len();
        let mut free = 0;
        for (class, &first) in self.free.iter().enumerate() {
            let mut at = first;
            while at != NONE {
                free += 1 << class;
                if held + free > entries {
                    return Err(format!(
                        "{arena} class {class}: {held} entries held and over {} free of {entries}",
                        free - (1 << class)
                    ));
                }
                at = match self.items.get(at as usize) {
                    Some(&item) => item.next(),
                    None => {
                        return Err(format!(
                            "{arena} class {class}: a free span at {at} past {entries}"
                        ));
                    }
                };
            }
        }
        if held + free != entries {
            return Err(format!(
                "{arena}: {held} entries held and {free} free of {entries}"
            ));
        }
        Ok(())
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
    /// The first free head, or `NONE`: a free head's lanes are empty and
    /// its first lane's `start` links the next one.
    free_head: u32,
    /// Each source's reverse span.
    revs: Vec<Span>,
    /// Each source's lanes, as of its last walk or later.
    summary: Vec<u8>,
    /// Each source's last walk, by propagation number: a source marked
    /// many times in one propagation walks once.
    walked: Vec<u32>,
    /// Each memo slot's edges, by slot index.
    memos: Vec<MemoSpan>,
    /// Each source's memo slot index, or `NONE`.
    memo_of: Vec<u32>,
    /// The push-down's work list: memos whose summaries gained bits, each
    /// listed once a push-down unless two paths bring it different bits.
    push: Vec<(u32, u8)>,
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
            free_head: NONE,
            revs: vec![Span::EMPTY; sources],
            summary: vec![0; sources],
            walked: vec![0; sources],
            memos: Vec::new(),
            memo_of: vec![NONE; sources],
            push: Vec::new(),
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    #[cfg(feature = "mutants")]
    pub(crate) const fn plant(&mut self, mutant: EdgeMutant) {
        self.mutant = Some(mutant);
    }

    /// `DropEdge` is planted, or `DropPaintEdge` and `lane` is Paint.
    #[cfg(feature = "mutants")]
    fn drops_edges(&self, lane: u8) -> bool {
        match self.mutant {
            Some(EdgeMutant::DropEdge) => true,
            Some(EdgeMutant::DropPaintEdge) => lane == super::PAINT,
            _ => false,
        }
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn drops_edges(&self, _lane: u8) -> bool {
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

    /// Memo `key`'s reads, in order.
    pub(crate) fn memo_fwd(&self, key: MemoKey) -> &[Fwd] {
        self.memo_span(key)
            .map_or(&[], |at| self.fwd.slice(self.memos[at].fwd))
    }

    /// Memo `key`'s span index, while `key` holds the slot.
    fn memo_span(&self, key: MemoKey) -> Option<usize> {
        let at = key.index() as usize;
        (self.memos.get(at)?.key == Some(key)).then_some(at)
    }

    /// A reverse entry's reader's forward span: a mounted node's lane, or
    /// a live memo's.
    fn span_of(&self, rev: Rev) -> Option<Span> {
        if rev.lane == MEMO {
            Some(self.memos[self.memo_span(rev.node.cast())?].fwd)
        } else {
            Some(self.heads[self.head(rev.node)?][rev.lane as usize])
        }
    }

    /// Whether `rev`'s reader is there: a mounted node, or a memo whose
    /// slot it still holds.
    fn live(&self, table: &NodeTable, rev: Rev) -> bool {
        if rev.lane == MEMO {
            self.memo_span(rev.node.cast()).is_some()
        } else {
            table.contains(rev.node)
        }
    }

    /// `rev`'s summary bit: a node's lane (an overlay node's Paint and
    /// Props in bits of their own), or a memo's own summary.
    fn reader_bit(&self, table: &NodeTable, rev: Rev) -> u8 {
        if rev.lane == MEMO {
            self.memo_span(rev.node.cast())
                .map_or(0, |at| self.summary(self.memos[at].src))
        } else {
            summary_bit(table, rev.node, rev.lane)
        }
    }

    /// Whether source `src` is a memo with edges.
    fn is_memo(&self, src: u32) -> bool {
        self.memo_of.get(src as usize).is_some_and(|&at| at != NONE)
    }

    /// Add `bit` to `src`'s summary; a memo's gain is pushed down its
    /// reads. Returns the summaries the push-down wrote.
    fn add_bit(&mut self, src: u32, bit: u8) -> u64 {
        let summary = &mut self.summary[src as usize];
        let gained = bit & !*summary;
        *summary |= gained;
        if gained != 0 && self.is_memo(src) {
            self.push_down(src, gained)
        } else {
            0
        }
    }

    /// Memo source `src` gained the summary bits `bits`: push them down
    /// its forward list, and through each memo there to its own, as far as
    /// they are new. Returns the summaries written.
    fn push_down(&mut self, src: u32, bits: u8) -> u64 {
        let mut written = 0;
        let mut stack = std::mem::take(&mut self.push);
        stack.push((src, bits));
        while let Some((src, bits)) = stack.pop() {
            let at = match self.memo_of.get(src as usize) {
                Some(&at) if at != NONE => at as usize,
                _ => continue,
            };
            let span = self.memos[at].fwd;
            for n in 0..span.len {
                let input = self.fwd.items[(span.start + n) as usize].src;
                let gained = bits & !self.summary[input as usize];
                if gained != 0 {
                    self.summary[input as usize] |= gained;
                    written += 1;
                    // Only a memo has reads to push down: a plain source
                    // ends here, so the list holds memos only.
                    if self.is_memo(input) {
                        stack.push((input, gained));
                    }
                }
            }
        }
        self.push = stack;
        written
    }

    /// The lanes reading `src`, as of its last walk or later.
    pub(crate) fn summary(&self, src: u32) -> u8 {
        self.summary.get(src as usize).copied().unwrap_or(0)
    }

    /// The forward entry at `at` of `rev`'s reader's span.
    fn fwd_entry(&mut self, rev: Rev, at: u32) -> Option<&mut Fwd> {
        let span = self.span_of(rev)?;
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
    /// pointer is fixed when its reader is there and names `src` there; an
    /// entry whose reader is gone is removed too. A span left empty goes
    /// back to its free list, for the next source's first reader, and the
    /// source's summary is cleared: no lane reads it. A memo's next reader
    /// then pushes its lane down the memo's inputs again (a read of each
    /// input's summary, which already holds it).
    fn take_rev(&mut self, table: &NodeTable, src: u32, at: u32) {
        let mut span = self.revs[src as usize];
        let mut moved = self.rev.swap_remove(&mut span, at);
        while let Some(entry) = moved {
            if !self.live(table, entry) {
                moved = (at < span.len)
                    .then(|| self.rev.swap_remove(&mut span, at))
                    .flatten();
                continue;
            }
            if self.keeps_stale_backs() {
                break;
            }
            if let Some(fwd) = self.fwd_entry(entry, entry.back)
                && fwd.src == src
            {
                fwd.back = at;
            }
            break;
        }
        if span.len == 0 {
            self.rev.release(&mut span);
            self.summary[src as usize] = 0;
        }
        self.revs[src as usize] = span;
    }

    /// A reader's new head, past the last.
    #[cold]
    #[inline(never)]
    fn new_head(&mut self) -> u32 {
        self.heads.push([Span::EMPTY; LANES]);
        (self.heads.len() - 1) as u32
    }

    /// How many sources have their columns.
    #[cfg(test)]
    pub(crate) const fn columns(&self) -> usize {
        self.revs.len()
    }

    /// Size the per-source columns for every source id below `sources`,
    /// and the memo spans and the push-down's work list for every memo
    /// slot below `memo_slots`: a state's insert calls it (in a lease, or in
    /// a node's init in a Build pass, before the node builds), so a
    /// frame that reads one of the state's ids first grows no column, and
    /// a frame whose reader first reads a memo with more memo inputs than
    /// any before grows no work list while the push-down lists each memo
    /// once (a memo reached on two paths with different lanes is listed
    /// for each).
    pub(crate) fn reserve(&mut self, sources: u32, memo_slots: u32) {
        if self.revs.len() < sources as usize {
            self.grow_sources(sources as usize);
        }
        if self.memos.len() < memo_slots as usize {
            self.grow_memos(memo_slots as usize);
        }
        super::reserve_to(&mut self.push, memo_slots as usize);
    }

    /// The end of a frame that mounted (F-746): room in each arena past its
    /// length for a fresh span of each class up to its largest
    /// ([`Arena::fit`]), and heads for `slots` nodes. A frame whose reads
    /// change moves a list to a span of its new class before its old
    /// readers give theirs back, so it may need new spans while the free
    /// lists hold none of that class; this room takes them. A reserve that
    /// grows an arena doubles it.
    pub(crate) fn fit(&mut self, slots: usize) {
        self.fwd.fit();
        self.rev.fit();
        super::reserve_to(&mut self.heads, slots);
        super::reserve_to(&mut self.head_of, slots);
    }

    /// How many sources the per-source columns hold (the locale facts'
    /// birth test: their ids are in them from the start).
    #[cfg(test)]
    pub(crate) fn source_room(&self) -> usize {
        self.revs.len()
    }

    /// Each arena's length and capacity, forward then reverse (F-746's
    /// growth test).
    #[cfg(test)]
    pub(crate) fn arena_room(&self) -> [(usize, usize); 2] {
        [
            (self.fwd.items.len(), self.fwd.items.capacity()),
            (self.rev.items.len(), self.rev.items.capacity()),
        ]
    }

    fn ensure_source(&mut self, src: u32) {
        let need = src as usize + 1;
        if self.revs.len() < need {
            self.grow_sources(need);
        }
    }

    /// Grow the per-source columns to `end` sources: a cell's id is in
    /// them from the start and a local's or a memo's from its state's
    /// insert ([`Self::reserve`]). A guard: no source the tree makes
    /// reaches it in a frame.
    #[cold]
    #[inline(never)]
    fn grow_sources(&mut self, end: usize) {
        self.revs.resize(end, Span::EMPTY);
        self.summary.resize(end, 0);
        self.walked.resize(end, 0);
        self.memo_of.resize(end, NONE);
    }

    /// Grow the memo spans to `end` slots ([`Self::reserve`]).
    #[cold]
    #[inline(never)]
    fn grow_memos(&mut self, end: usize) {
        self.memos.resize(
            end,
            MemoSpan {
                key: None,
                src: 0,
                fwd: Span::EMPTY,
            },
        );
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
                let head = match self.free_head {
                    NONE => self.new_head(),
                    head => {
                        let first = &mut self.heads[head as usize][0];
                        self.free_head = first.start;
                        *first = Span::EMPTY;
                        head
                    }
                };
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
            if n + 1 == tail.len() && self.drops_edges(lane) {
                self.revs[s].len -= 1;
                back = NONE;
            }
            self.fwd.push(&mut self.heads[head][l], Fwd { src, back });
            visits.edge_write();
            for _ in 0..self.add_bit(src, bit) {
                visits.edge_write();
            }
        }
    }

    /// Commit memo `key`'s (source `src`) reads: `reads`, in order, in
    /// place of its last list. An identical list writes nothing (and
    /// returns false); otherwise the common prefix stays, the rest of the
    /// old list goes and the rest of the new one is appended, each entry
    /// and each summary the push-down writes counted.
    pub(crate) fn commit_memo(
        &mut self,
        table: &NodeTable,
        key: MemoKey,
        src: u32,
        reads: &[u32],
        visits: &mut Visits,
    ) -> bool {
        let at = key.index() as usize;
        if self.memos.len() <= at {
            self.grow_memos(at + 1);
        }
        if self.memos[at].key != Some(key) {
            debug_assert!(self.memos[at].key.is_none(), "a freed memo keeps its edges");
            self.ensure_source(src);
            self.memos[at] = MemoSpan {
                key: Some(key),
                src,
                fwd: Span::EMPTY,
            };
            self.memo_of[src as usize] = at as u32;
        }
        let old = self.fwd.slice(self.memos[at].fwd);
        let keep = old
            .iter()
            .zip(reads)
            .take_while(|&(fwd, &read)| fwd.src == read)
            .count();
        if keep == old.len() && keep == reads.len() {
            return false;
        }
        let reader = key.cast();
        while self.memos[at].fwd.len > keep as u32 {
            let span = &mut self.memos[at].fwd;
            span.len -= 1;
            let fwd = *self.fwd.at(*span, span.len);
            self.remove_rev(table, fwd.src, fwd.back, reader, MEMO);
            visits.edge_write();
        }
        let bit = self.summary(src);
        for &read in &reads[keep..] {
            self.ensure_source(read);
            let back = self.memos[at].fwd.len;
            let rev = self.rev.push(
                &mut self.revs[read as usize],
                Rev {
                    node: reader,
                    lane: MEMO,
                    back,
                },
            );
            self.fwd.push(
                &mut self.memos[at].fwd,
                Fwd {
                    src: read,
                    back: rev,
                },
            );
            visits.edge_write();
            for _ in 0..self.add_bit(read, bit) {
                visits.edge_write();
            }
        }
        true
    }

    /// Memo `key`'s state was removed: remove its reverse entries through
    /// its forward ones, and free its span.
    pub(crate) fn remove_memo(&mut self, table: &NodeTable, key: MemoKey, visits: &mut Visits) {
        let Some(at) = self.memo_span(key) else {
            return;
        };
        let reader = key.cast();
        while self.memos[at].fwd.len > 0 {
            let span = &mut self.memos[at].fwd;
            span.len -= 1;
            let fwd = *self.fwd.at(*span, span.len);
            self.remove_rev(table, fwd.src, fwd.back, reader, MEMO);
            visits.edge_write();
        }
        self.fwd.release(&mut self.memos[at].fwd);
        let src = self.memos[at].src;
        self.memos[at].key = None;
        self.memo_of[src as usize] = NONE;
    }

    /// Source `src` was freed with its state (a local's or a memo's id,
    /// after the state's memos were removed): remove its reverse entries
    /// and the forward entries of the live readers they name, and clear
    /// its summary, so the id given again starts with no reader (F-370).
    /// Each live memo reader closed up is handed to `memo_reader`, whose
    /// inputs name memos. Counts each entry removed. It runs at a state's
    /// removal: in a lease, or for a node's owned states after a frame's
    /// layout passes, where no reader is alive.
    pub(crate) fn free_source(
        &mut self,
        table: &NodeTable,
        src: u32,
        visits: &mut Visits,
        mut memo_reader: impl FnMut(MemoKey),
    ) {
        let Some(&span) = self.revs.get(src as usize) else {
            return;
        };
        for at in 0..span.len {
            // Read afresh: closing a reader's list up rewrites the back
            // pointers of its later entries, which may be this list's.
            let rev = self.rev.slice(span)[at as usize];
            if self.live(table, rev) && self.remove_fwd(rev, src) && rev.lane == MEMO {
                memo_reader(rev.node.cast());
            }
            visits.edge_write();
        }
        // The loop rewrote items and back pointers, never a span.
        debug_assert_eq!(self.revs[src as usize], span, "a freed source's list moved");
        self.rev.release(&mut self.revs[src as usize]);
        self.summary[src as usize] = 0;
    }

    /// Remove the forward entry that reverse entry `rev` (of source `src`)
    /// names from its live reader's span, closing the gap: each later
    /// entry moves down one, and the reverse entry naming it follows.
    /// Returns whether it removed one: the entry at `rev.back` must be in
    /// bounds and read `src`. Each back pointer it rewrites must be in
    /// bounds and name this reader, lane and position.
    fn remove_fwd(&mut self, rev: Rev, src: u32) -> bool {
        let (owner, lane) = if rev.lane == MEMO {
            match self.memo_span(rev.node.cast()) {
                Some(at) => (at, None),
                None => return false,
            }
        } else {
            match self.head(rev.node) {
                Some(head) => (head, Some(rev.lane as usize)),
                None => return false,
            }
        };
        let span = match lane {
            None => self.memos[owner].fwd,
            Some(lane) => self.heads[owner][lane],
        };
        if rev.back >= span.len || self.fwd.slice(span)[rev.back as usize].src != src {
            return false;
        }
        for n in rev.back + 1..span.len {
            let moved = *self.fwd.at(span, n);
            *self.fwd.at(span, n - 1) = moved;
            let Some(&list) = self.revs.get(moved.src as usize) else {
                continue;
            };
            if moved.back < list.len {
                let back = self.rev.at(list, moved.back);
                if back.node == rev.node && back.lane == rev.lane && back.back == n {
                    back.back = n - 1;
                }
            }
        }
        let span = match lane {
            None => &mut self.memos[owner].fwd,
            Some(lane) => &mut self.heads[owner][lane],
        };
        span.len -= 1;
        true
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
        self.heads[head][0].start = self.free_head;
        self.free_head = head as u32;
    }

    /// `src` changed: report each reader there (a mounted node's lane, or
    /// a live memo) to `hit`, prune the entries of the others, and rewrite
    /// the summary. A source already walked in propagation `pass` is not
    /// walked again.
    pub(crate) fn walk(
        &mut self,
        table: &mut NodeTable,
        src: u32,
        pass: u32,
        visits: &mut Visits,
        mut hit: impl FnMut(&mut NodeTable, Reader),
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
            if !self.live(table, rev) {
                self.take_rev(table, src, at);
                continue;
            }
            summary |= self.reader_bit(table, rev);
            hit(table, rev.reader());
            at += 1;
        }
        self.summary[src as usize] = summary;
    }

    /// Report each reader of `src` there to `each`, and prune the others:
    /// a memo's upgrade walk (no stamp; the summary is kept unless the
    /// prune empties the span).
    pub(crate) fn readers(
        &mut self,
        table: &NodeTable,
        src: u32,
        visits: &mut Visits,
        mut each: impl FnMut(Reader),
    ) {
        let mut at = 0;
        while at < self.revs.get(src as usize).map_or(0, |span| span.len) {
            let rev = *self.rev.at(self.revs[src as usize], at);
            visits.edge_walked();
            if !self.live(table, rev) {
                self.take_rev(table, src, at);
                continue;
            }
            each(rev.reader());
            at += 1;
        }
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
        for (index, memo) in self.memos.iter().enumerate() {
            let Some(key) = memo.key else {
                if memo.fwd.len != 0 || memo.fwd.class != NO_CLASS {
                    return Err(format!("removed memo {index} holds a span {:?}", memo.fwd));
                }
                continue;
            };
            if self.memo_of.get(memo.src as usize) != Some(&(index as u32)) {
                return Err(format!("memo {key:?}'s source {} names another", memo.src));
            }
            for (at, fwd) in self.fwd.slice(memo.fwd).iter().enumerate() {
                let span = self
                    .revs
                    .get(fwd.src as usize)
                    .copied()
                    .unwrap_or(Span::EMPTY);
                let rev = (fwd.back < span.len).then(|| self.rev.slice(span)[fwd.back as usize]);
                let want = Rev {
                    node: key.cast(),
                    lane: MEMO,
                    back: at as u32,
                };
                if rev != Some(want) {
                    return Err(format!(
                        "memo {key:?} read {at} ({fwd:?}) points at {rev:?}"
                    ));
                }
            }
        }
        for (src, &span) in self.revs.iter().enumerate() {
            if span.len == 0 && span.class != NO_CLASS {
                return Err(format!("source {src} keeps room with no reader {span:?}"));
            }
            for (at, rev) in self.rev.slice(span).iter().enumerate() {
                if !self.live(table, *rev) {
                    return Err(format!("source {src} keeps a reader gone {rev:?}"));
                }
                let fwd = self
                    .span_of(*rev)
                    .and_then(|span| self.fwd.slice(span).get(rev.back as usize));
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
        // Every span is held or on its free list, once, and every head is
        // in use or free, once: a leak or a double release fails here. A
        // free head's spans are empty (`check_heads`), as a removed memo's
        // are (above).
        let room = |span: &Span| span.room() as usize;
        let fwd = self.heads.iter().flatten().map(room).sum::<usize>()
            + self.memos.iter().map(|memo| room(&memo.fwd)).sum::<usize>();
        let rev = self.revs.iter().map(room).sum();
        self.fwd.check_room(fwd, "forward")?;
        self.rev.check_room(rev, "reverse")?;
        self.check_heads()
    }

    /// Every head is in use or on the free list, once, and a free head
    /// holds no span: a head leaked or freed twice fails it.
    fn check_heads(&self) -> Result<(), String> {
        let used = self.head_of.iter().filter(|&&head| head != NONE).count();
        let mut free = 0;
        let mut at = self.free_head;
        while at != NONE {
            free += 1;
            if used + free > self.heads.len() {
                return Err(format!(
                    "{used} heads in use and over {} free of {}",
                    free - 1,
                    self.heads.len()
                ));
            }
            let lanes = self
                .heads
                .get(at as usize)
                .ok_or_else(|| format!("a free head at {at} past {}", self.heads.len()))?;
            if lanes
                .iter()
                .any(|span| span.len != 0 || span.class != NO_CLASS)
            {
                return Err(format!("free head {at} holds a span {lanes:?}"));
            }
            at = lanes[0].start;
        }
        if used + free != self.heads.len() {
            return Err(format!(
                "{used} heads in use and {free} free of {}",
                self.heads.len()
            ));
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
        for memo in &self.memos {
            if memo.key.is_some() {
                self.fwd.slice(memo.fwd).hash(&mut hasher);
            }
        }
        hasher.finish()
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
