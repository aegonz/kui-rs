//! The read edges' storage: a span a removal empties goes back to its free
//! list, a release never allocates, and a state's ids get their columns at
//! its insert.

use std::collections::VecDeque;

use super::super::*;
use super::{Arena, Edges, Link, NONE, NodeTable, Span, Visits};
use crate::cells::Local;
use crate::handle::Handle;
use crate::node::{MountSpec, NodeId, NodeKind};
use crate::slots::At;

/// A list's rows in a table and its edges. Each row is a node and its
/// child, both reading the row's own source (Build and Paint), as a row
/// of a list of per-row app cells does. A row leaves as the tree unmounts
/// a subtree: the table first, then each gone node's edges.
struct List {
    table: NodeTable,
    edges: Edges,
    visits: Visits,
    root: NodeId,
    /// Each row's node and its child.
    rows: VecDeque<(NodeId, NodeId)>,
    next: u32,
    /// The one source every row reads, if the rows share one.
    shared: Option<u32>,
}

impl List {
    const SOURCES: u32 = 4_096;

    fn new(rows: usize) -> Self {
        Self::reading(rows, None)
    }

    /// A list whose rows all read `src`, as rows over one app value do.
    fn shared(rows: usize, src: u32) -> Self {
        Self::reading(rows, Some(src))
    }

    fn reading(rows: usize, shared: Option<u32>) -> Self {
        let mut table = NodeTable::new();
        let root = table
            .mount(None, At::End, MountSpec::new(NodeKind::new(1)))
            .expect("a root");
        let mut edges = Edges::new(64, 0);
        // As a state's insert does for its locals.
        edges.reserve(Self::SOURCES, 0);
        let mut list = Self {
            table,
            edges,
            visits: Visits::ZERO,
            root,
            rows: VecDeque::new(),
            next: 0,
            shared,
        };
        list.show(rows);
        list
    }

    fn mount(&mut self, parent: NodeId) -> NodeId {
        self.table
            .mount(Some(parent), At::End, MountSpec::new(NodeKind::new(1)))
            .expect("a node")
    }

    /// Show `rows` more rows, each reading a source never read.
    fn show(&mut self, rows: usize) {
        let shown = self.mount_rows(rows);
        self.read_rows(&shown);
    }

    /// Mount `rows` rows in the table, reading nothing yet, with the
    /// source each will read.
    fn mount_rows(&mut self, rows: usize) -> Vec<(NodeId, NodeId, u32)> {
        (0..rows)
            .map(|_| {
                let src = self.shared.unwrap_or(self.next);
                self.next += 1;
                assert!(src < Self::SOURCES, "the sources run out");
                let row = self.mount(self.root);
                (row, self.mount(row), src)
            })
            .collect()
    }

    /// The mounted rows' first reads, a row's Build then its child's
    /// Paint, and the rows join the list.
    fn read_rows(&mut self, shown: &[(NodeId, NodeId, u32)]) {
        for &(row, cell, src) in shown {
            for (node, lane) in [(row, BUILD), (cell, PAINT)] {
                self.edges
                    .commit(&self.table, node, lane, 0, &[src], &mut self.visits);
            }
            self.rows.push_back((row, cell));
        }
    }

    /// The oldest `rows` rows leave.
    fn leave(&mut self, rows: usize) {
        let mut gone = Vec::new();
        for _ in 0..rows {
            let (row, _) = self.rows.pop_front().expect("a row to leave");
            gone.clear();
            self.table
                .unmount(row, |node| gone.push(node.id))
                .expect("a mounted row");
            for &node in &gone {
                self.edges.unmount(&self.table, node, &mut self.visits);
            }
        }
    }

    /// The oldest `rows` rows leave and as many new ones show.
    fn step(&mut self, rows: usize) {
        self.leave(rows);
        self.show(rows);
        self.check();
    }

    /// A step in a reconcile's order: the new rows mount first, then the
    /// unnamed ones unmount (`Kids::end`), then the new rows' lanes run
    /// and read. The table holds both sets for a while, so `head_of`
    /// gets longer, within its room.
    fn reconciled_step(&mut self, rows: usize) {
        let shown = self.mount_rows(rows);
        self.leave(rows);
        self.read_rows(&shown);
        self.check();
    }

    /// Every row re-reads in place (a row kept with unequal props, its
    /// lanes re-run): its Build, then its child's Paint, each a source
    /// never read, as a frame's Build pass runs before its Paint pass.
    fn rebind(&mut self) {
        let srcs: Vec<u32> = (0..self.rows.len())
            .map(|_| {
                let src = self.next;
                self.next += 1;
                assert!(src < Self::SOURCES, "the sources run out");
                src
            })
            .collect();
        let rows: Vec<(NodeId, NodeId)> = self.rows.iter().copied().collect();
        for (&(row, _), &src) in rows.iter().zip(&srcs) {
            self.edges
                .commit(&self.table, row, BUILD, 0, &[src], &mut self.visits);
        }
        for (&(_, cell), &src) in rows.iter().zip(&srcs) {
            self.edges
                .commit(&self.table, cell, PAINT, 0, &[src], &mut self.visits);
        }
        self.check();
    }

    fn check(&self) {
        self.edges.check(&self.table).expect("the edges agree");
    }

    /// The arenas' and the columns' lengths, and `head_of`'s room: what
    /// a step would allocate to grow (the free lists live in the arenas
    /// and the heads). `head_of` is indexed by node, so it gets longer
    /// while a reconcile holds old and new rows at once; it allocates
    /// only past its room.
    fn storage(&self) -> [usize; 5] {
        let e = &self.edges;
        [
            e.fwd.items.len(),
            e.rev.items.len(),
            e.heads.len(),
            e.head_of.capacity(),
            e.revs.len(),
        ]
    }
}

#[test]
fn a_list_showing_new_sources_grows_no_edge_storage_once_warm() {
    let mut list = List::new(16);
    for _ in 0..4 {
        list.step(4);
    }
    let warm = list.storage();
    for _ in 0..48 {
        list.step(4);
    }
    assert_eq!(
        list.storage(),
        warm,
        "48 steps of 4 new rows, 192 sources first read, after a warm-up"
    );
    // A jump: every row leaves and 16 new ones show, larger than any step
    // the warm-up made.
    list.step(16);
    assert_eq!(list.storage(), warm, "the first jump past the steps' size");
    let gone = list.next - 17;
    assert_eq!(
        list.edges.revs[gone as usize],
        Span::EMPTY,
        "a source whose readers left holds no span"
    );

    // The control: rows shown with none leaving need room the list does
    // not have, and the count sees it.
    list.show(4);
    let grown = list.storage();
    assert!(
        grown[0] > warm[0] && grown[1] > warm[1] && grown[2] > warm[2],
        "4 more rows grow both arenas and the heads: {warm:?} -> {grown:?}"
    );
}

/// The same list stepped and jumped in a reconcile's order (mount, then
/// unmount, then read) grows nothing once warm either: the unmounts give
/// the spans back before the new rows' lanes read.
#[test]
fn a_list_stepped_in_reconcile_order_grows_no_edge_storage_once_warm() {
    // 12 rows: a jump holds 48 row nodes and the root, within the 64
    // nodes `head_of` has room for.
    let mut list = List::new(12);
    for _ in 0..4 {
        list.reconciled_step(3);
    }
    let warm = list.storage();
    for _ in 0..48 {
        list.reconciled_step(3);
    }
    assert_eq!(list.storage(), warm, "48 reconciled steps of 3 new rows");
    list.reconciled_step(12);
    assert_eq!(list.storage(), warm, "a reconciled jump of the whole list");
    assert!(
        list.edges.head_of.len() > 25,
        "the jump held old and new rows' nodes at once: {}",
        list.edges.head_of.len()
    );
}

/// A list whose rows all read one source, stepped and jumped, plain and
/// in a reconcile's order, grows nothing once warm: the source's span
/// shrinks and grows within its room on a step, and a jump, whose leaving
/// rows empty it, gives it back before the new rows take it again
/// (K-edges' owed shared-source jump).
#[test]
fn a_list_reading_one_source_steps_and_jumps_in_its_room() {
    const SRC: u32 = 7;
    let mut list = List::shared(16, SRC);
    for _ in 0..4 {
        list.step(4);
    }
    list.step(16);
    list.reconciled_step(16);
    let warm = list.storage();
    for _ in 0..48 {
        list.step(4);
    }
    assert_eq!(list.storage(), warm, "48 steps of 4 rows over one source");
    for jump in 0..4 {
        list.step(16);
        assert_eq!(list.storage(), warm, "jump {jump}");
        list.reconciled_step(16);
        assert_eq!(list.storage(), warm, "reconciled jump {jump}");
    }
    assert_eq!(
        list.edges.revs[SRC as usize].len, 32,
        "each row and its child read the source"
    );
    assert_ne!(list.edges.summary(SRC), 0);
}

/// A source whose last reader leaves gives its span back and clears its
/// summary there and then, with no walk: a change to it wakes no lane
/// (K-edges' F5). A source that keeps a reader keeps its lanes.
#[test]
fn a_source_whose_readers_left_has_no_summary() {
    let mut list = List::new(2);
    assert_ne!(
        list.edges.summary(0),
        0,
        "row 0 and its child read source 0"
    );
    list.leave(1);
    list.check();
    assert_eq!(list.edges.revs[0], Span::EMPTY);
    assert_eq!(list.edges.summary(0), 0, "no reader, no lane");
    assert_ne!(list.edges.summary(1), 0, "row 1 still reads source 1");
}

/// The push-down's work list has room for each memo slot from the
/// state's insert ([`Edges::reserve`]), and holds memos only: a first read
/// of a memo over a hundred plain sources pushes its lane down to each
/// of them and grows no list, and a memo over a memo pushes through it.
#[test]
fn a_memos_first_reader_pushes_down_in_the_lists_room() {
    let mut list = List::new(0);
    list.edges.reserve(List::SOURCES, 4);
    let room = list.edges.push.capacity();
    assert!(room >= 4, "room for the memos: {room}");
    let (outer, inner) = (Handle::for_test(0), Handle::for_test(1));
    let plain: Vec<u32> = (200..300).collect();
    assert!(
        list.edges
            .commit_memo(&list.table, inner, 101, &plain, &mut list.visits)
    );
    assert!(
        list.edges
            .commit_memo(&list.table, outer, 100, &[101, 300], &mut list.visits)
    );
    let node = list.mount(list.root);
    list.edges
        .commit(&list.table, node, PAINT, 0, &[100], &mut list.visits);
    list.check();
    let lane = list.edges.summary(100);
    assert_ne!(lane, 0);
    for src in [101, 300].into_iter().chain(plain) {
        assert_eq!(list.edges.summary(src), lane, "source {src}");
    }
    assert_eq!(
        list.edges.push.capacity(),
        room,
        "a hundred and one inputs pushed down in the list's room"
    );
}

/// Rows kept and re-read in place (a list keyed by position that
/// re-sorts): the first rebind of all rows grows the reverse arena once,
/// since every Build pass push comes before the Paint pass gives the old
/// spans back; a second rebind takes those spans and grows nothing.
#[test]
fn a_second_rebind_of_every_row_grows_nothing() {
    let mut list = List::new(16);
    for _ in 0..4 {
        list.step(4);
    }
    let warm = list.storage();
    list.rebind();
    let rebound = list.storage();
    assert!(
        rebound[1] > warm[1],
        "the first rebind holds old and new spans at once: {warm:?} -> {rebound:?}"
    );
    list.rebind();
    assert_eq!(list.storage(), rebound, "the second rebind");
    list.rebind();
    assert_eq!(list.storage(), rebound, "and a third");
}

#[test]
fn a_removed_memos_sources_give_their_spans_back() {
    let mut list = List::new(0);
    let key = Handle::for_test(0);
    assert!(
        list.edges
            .commit_memo(&list.table, key, 100, &[1, 2, 3], &mut list.visits)
    );
    let read = list.storage();
    list.edges.remove_memo(&list.table, key, &mut list.visits);
    for src in 1..=3 {
        assert_eq!(list.edges.revs[src], Span::EMPTY, "source {src}'s span");
    }
    // A node reading three sources never read takes the room back.
    let node = list.mount(list.root);
    list.edges
        .commit(&list.table, node, PAINT, 0, &[10, 11, 12], &mut list.visits);
    list.check();
    assert_eq!(
        list.storage()[..2],
        read[..2],
        "three first reads in the room the memo gave back, forward and reverse"
    );
}

#[test]
fn a_walk_that_prunes_a_gone_reader_gives_its_span_back() {
    let mut list = List::new(2);
    let warm = list.storage();
    let (row, cell) = list.rows[0];
    // The table has dropped the row; its edges are not unmounted yet.
    list.table.unmount(row, |_| {}).expect("a mounted row");
    let mut hits = 0;
    list.edges
        .walk(&mut list.table, 0, 1, &mut list.visits, |_, _| hits += 1);
    assert_eq!(hits, 0, "no reader is there");
    assert_eq!(list.edges.revs[0], Span::EMPTY, "the walk pruned both");
    for node in [row, cell] {
        list.edges.unmount(&list.table, node, &mut list.visits);
    }
    list.rows.pop_front();
    list.show(1);
    list.check();
    assert_eq!(
        list.storage(),
        warm,
        "the new row's first read takes the room"
    );
}

#[test]
fn a_reader_whose_reads_alternate_grows_nothing() {
    let mut list = List::new(0);
    let node = list.mount(list.root);
    let mut warm = None;
    for frame in 0..100_u32 {
        let src = 20 + frame % 2;
        list.edges
            .commit(&list.table, node, PAINT, 0, &[src], &mut list.visits);
        list.check();
        if frame == 1 {
            warm = Some(list.storage());
        }
    }
    assert_eq!(Some(list.storage()), warm, "98 commits after the first two");
    let unread = 21 - list.edges.fwd(node, PAINT)[0].src % 2;
    assert_eq!(list.edges.revs[unread as usize], Span::EMPTY);
}

/// A reader of one source twice (A, B, A), whose second A's entry another
/// reader's removal moved ahead of its first. At its unmount the second
/// A's removal takes the first A's entry, its reader gone, too, and gives
/// A's span back; the first A's removal then meets the empty span.
#[test]
fn a_reader_of_one_source_twice_gives_its_span_back_once() {
    let mut list = List::new(0);
    let (a, b) = (30, 31);
    let other = list.mount(list.root);
    let node = list.mount(list.root);
    list.edges
        .commit(&list.table, other, PAINT, 0, &[a], &mut list.visits);
    list.edges
        .commit(&list.table, node, PAINT, 0, &[a, b, a], &mut list.visits);
    for gone in [other, node] {
        list.table.unmount(gone, |_| {}).expect("a mounted node");
        list.edges.unmount(&list.table, gone, &mut list.visits);
        list.check();
    }
    for src in [a, b] {
        assert_eq!(list.edges.revs[src as usize], Span::EMPTY, "source {src}");
    }
}

/// The room on an arena's free lists, walked as the check walks them.
fn free_room<T: Link>(arena: &Arena<T>) -> usize {
    let mut room = 0;
    for (class, &first) in arena.free.iter().enumerate() {
        let mut at = first;
        while at != NONE {
            room += 1 << class;
            at = arena.items[at as usize].next();
        }
    }
    room
}

/// The first class with a free span on an arena's lists.
fn free_class<T: Link>(arena: &Arena<T>) -> usize {
    arena
        .free
        .iter()
        .position(|&first| first != NONE)
        .expect("a free span")
}

/// A list of two rows, one gone: free spans and free heads to plant on.
fn left() -> List {
    let mut list = List::new(2);
    list.leave(1);
    list.check();
    list
}

/// The check's error, which a plant must cause.
fn error(list: &List) -> String {
    list.edges.check(&list.table).expect_err("caught")
}

/// The check counts every span: one taken off its free list and held by
/// nothing (a leak, in either arena), on it twice (a double release), or
/// past the arena, fails it, each with its own message.
#[test]
fn the_check_finds_a_span_leaked_freed_twice_or_past_the_arena() {
    let mut leak = left();
    let (entries, free) = (leak.edges.rev.items.len(), free_room(&leak.edges.rev));
    let c = free_class(&leak.edges.rev);
    assert_eq!(leak.edges.rev.take(c as u8).map(|_| ()), Some(()));
    assert_eq!(
        error(&leak),
        format!(
            "reverse: {} entries held and {} free of {entries}",
            entries - free,
            free - (1 << c)
        ),
        "a reverse span leaked"
    );

    let mut leak = left();
    let (entries, free) = (leak.edges.fwd.items.len(), free_room(&leak.edges.fwd));
    let c = free_class(&leak.edges.fwd);
    assert_eq!(leak.edges.fwd.take(c as u8).map(|_| ()), Some(()));
    assert_eq!(
        error(&leak),
        format!(
            "forward: {} entries held and {} free of {entries}",
            entries - free,
            free - (1 << c)
        ),
        "a forward span leaked"
    );

    let mut twice = left();
    let (entries, free) = (twice.edges.rev.items.len(), free_room(&twice.edges.rev));
    let c = free_class(&twice.edges.rev);
    let start = twice.edges.rev.free[c];
    twice.edges.rev.items[start as usize].set_next(start);
    let message = error(&twice);
    assert!(
        message.starts_with(&format!(
            "reverse class {c}: {} entries held and over ",
            entries - free
        )) && message.ends_with(&format!(" free of {entries}")),
        "a span freed twice: {message}"
    );

    let mut past = left();
    let entries = past.edges.rev.items.len();
    let c = free_class(&past.edges.rev);
    let beyond = entries as u32 + 7;
    past.edges.rev.free[c] = beyond;
    assert_eq!(
        error(&past),
        format!("reverse class {c}: a free span at {beyond} past {entries}"),
        "a free span past the arena"
    );
}

/// The check counts every head, and a free head or a removed memo holds
/// no room: a head leaked, freed twice or past the heads, or room held
/// where nothing reads, fails it, each with its own message.
#[test]
fn the_check_finds_a_head_leaked_freed_twice_or_room_held_unread() {
    let mut head = left();
    let (used, heads) = (2, head.edges.heads.len());
    let free = head.edges.free_head;
    head.edges.free_head = head.edges.heads[free as usize][0].start;
    assert_eq!(
        error(&head),
        format!(
            "{used} heads in use and {} free of {heads}",
            heads - used - 1
        ),
        "a head leaked"
    );

    let mut head_twice = left();
    let free = head_twice.edges.free_head;
    head_twice.edges.heads[free as usize][0].start = free;
    let message = error(&head_twice);
    assert!(
        message.starts_with(&format!("{used} heads in use and over ")),
        "a head freed twice: {message}"
    );

    let mut head_past = left();
    let heads = head_past.edges.heads.len();
    let beyond = heads as u32 + 3;
    head_past.edges.free_head = beyond;
    assert_eq!(
        error(&head_past),
        format!("a free head at {beyond} past {heads}"),
        "a free head past the heads"
    );

    // A free head holding a span taken off a free list: the room still
    // balances (the held sum counts every head's spans), so only the free
    // head's own check can see it.
    let mut holding = left();
    let c = free_class(&holding.edges.fwd);
    let start = holding.edges.fwd.take(c as u8).expect("a free span");
    let free = holding.edges.free_head;
    holding.edges.heads[free as usize][1] = Span {
        start,
        len: 0,
        class: c as u8,
    };
    assert_eq!(
        error(&holding),
        format!(
            "free head {free} holds a span {:?}",
            holding.edges.heads[free as usize]
        ),
        "a free head holding a span"
    );

    // A removed memo holding a span, its room balanced the same way.
    let mut memo = List::new(0);
    let key = Handle::for_test(0);
    assert!(
        memo.edges
            .commit_memo(&memo.table, key, 100, &[1, 2], &mut memo.visits)
    );
    memo.edges.remove_memo(&memo.table, key, &mut memo.visits);
    memo.check();
    let index = memo
        .edges
        .memos
        .iter()
        .position(|span| span.key.is_none())
        .expect("the removed memo's slot");
    let c = free_class(&memo.edges.fwd);
    let start = memo.edges.fwd.take(c as u8).expect("a free span");
    let kept = Span {
        start,
        len: 0,
        class: c as u8,
    };
    memo.edges.memos[index].fwd = kept;
    assert_eq!(
        error(&memo),
        format!("removed memo {index} holds a span {kept:?}"),
        "a removed memo holding a span"
    );
}

crate::state! {
    /// A row model's state: locals past the cells' ids and a memo.
    struct Rows {
        locals: Box<[Local<u64>]>,
        memo: Memo<u64>,
    }
}

fn first(rd: &Rd<'_, lane::Memo>, st: StateId<Rows>) -> u64 {
    *rd.local(&rd.state(st).locals[0])
}

fn rows(cx: &mut StateCx<'_, Rows>) -> Rows {
    Rows {
        locals: (0..300).map(|_| cx.local(0)).collect(),
        memo: cx.memo(first),
    }
}

#[test]
fn a_states_ids_get_their_columns_at_its_insert() {
    let config = Config {
        cells: 64,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    let columns = phases.edges.revs.len();
    let st = phases.lease().insert_state(rows);
    let end = phases.states.sources_end() as usize;
    assert!(end > columns + 300, "the state's ids run past the cells'");
    let sized = |phases: &Phases| {
        let e = &phases.edges;
        [
            e.revs.len(),
            e.summary.len(),
            e.walked.len(),
            e.memo_of.len(),
        ]
    };
    assert_eq!(
        sized(&phases),
        [end; 4],
        "every id the state took has its column before any frame"
    );
    assert_eq!(
        phases.edges.memos.len(),
        phases.memos.slots_end() as usize,
        "and its memo its span"
    );

    // A state that takes the removed one's ids finds their columns there.
    assert!(phases.lease().remove_state(st));
    let _st = phases.lease().insert_state(rows);
    assert_eq!(phases.states.sources_end() as usize, end, "the ids reused");
    assert_eq!(sized(&phases), [end; 4]);
    phases.check_edges().expect("the edges agree");
}
