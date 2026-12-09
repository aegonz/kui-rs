//! The read edges' storage: a span a removal empties goes back to its free
//! list, a release never allocates, and a state's ids get their columns at
//! its insert.

use std::collections::VecDeque;

use super::super::*;
use super::{Edges, Link, NONE, NodeTable, Span, Visits};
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
}

impl List {
    const SOURCES: u32 = 4_096;

    fn new(rows: usize) -> Self {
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
        for _ in 0..rows {
            let src = self.next;
            self.next += 1;
            assert!(src < Self::SOURCES, "the sources run out");
            let row = self.mount(self.root);
            let cell = self.mount(row);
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

    fn check(&self) {
        self.edges.check(&self.table).expect("the edges agree");
    }

    /// The arenas' and the columns' lengths: what a step would allocate
    /// to grow (the free lists live in the arenas and the heads).
    fn storage(&self) -> [usize; 5] {
        let e = &self.edges;
        [
            e.fwd.items.len(),
            e.rev.items.len(),
            e.heads.len(),
            e.head_of.len(),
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
        list.storage()[1],
        read[1],
        "three first reads in the room the memo gave back"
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

/// The check counts every span and head: one taken off its free list and
/// held by nothing (a leak), or on it twice (a double release), fails it.
#[test]
fn the_check_finds_a_span_or_a_head_leaked_or_freed_twice() {
    let left = || {
        let mut list = List::new(2);
        list.leave(1);
        list.check();
        list
    };
    let class = |list: &List| {
        list.edges
            .rev
            .free
            .iter()
            .position(|&first| first != NONE)
            .expect("a free reverse span")
    };
    let error = |list: &List| list.edges.check(&list.table).expect_err("caught");

    let mut leak = left();
    let c = class(&leak);
    assert_eq!(leak.edges.rev.take(c as u8).map(|_| ()), Some(()));
    assert!(error(&leak).starts_with("reverse:"), "a span leaked");

    let mut twice = left();
    let c = class(&twice);
    let start = twice.edges.rev.free[c];
    twice.edges.rev.items[start as usize].set_next(start);
    assert!(
        error(&twice).starts_with("reverse class"),
        "a span freed twice"
    );

    let mut head = left();
    let free = head.edges.free_head;
    head.edges.free_head = head.edges.heads[free as usize][0].start;
    assert!(error(&head).contains("heads in use"), "a head leaked");

    let mut head_twice = left();
    let free = head_twice.edges.free_head;
    head_twice.edges.heads[free as usize][0].start = free;
    assert!(
        error(&head_twice).contains("heads in use"),
        "a head freed twice"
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
