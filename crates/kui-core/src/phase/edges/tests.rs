//! The read edges' storage: a span a removal empties goes back to its free
//! list, and a state's ids get their columns at its insert.

use std::collections::VecDeque;

use super::super::*;
use super::{Edges, NodeTable, Span, Visits};
use crate::cells::Local;
use crate::handle::Handle;
use crate::node::{MountSpec, NodeId, NodeKind};
use crate::slots::At;

/// A list's rows in a table and its edges, each row reading a source of
/// its own in Paint, as a list of per-row app cells does. A step shows
/// rows whose sources no reader read before and unmounts as many of the
/// oldest, the table first, as the tree does.
struct List {
    table: NodeTable,
    edges: Edges,
    visits: Visits,
    root: NodeId,
    rows: VecDeque<NodeId>,
    next: u32,
}

impl List {
    const SOURCES: usize = 4_096;

    fn new(rows: usize) -> Self {
        let mut table = NodeTable::new();
        let root = table
            .mount(None, At::End, MountSpec::new(NodeKind::new(1)))
            .expect("a root");
        let mut list = Self {
            table,
            edges: Edges::new(64, Self::SOURCES),
            visits: Visits::ZERO,
            root,
            rows: VecDeque::new(),
            next: 0,
        };
        list.show(rows);
        list
    }

    /// Show `rows` more rows, each reading a source never read.
    fn show(&mut self, rows: usize) {
        for _ in 0..rows {
            let row = self
                .table
                .mount(Some(self.root), At::End, MountSpec::new(NodeKind::new(1)))
                .expect("a row");
            let src = self.next;
            self.next += 1;
            assert!((src as usize) < Self::SOURCES, "the sources run out");
            self.edges
                .commit(&self.table, row, PAINT, 0, &[src], &mut self.visits);
            self.rows.push_back(row);
        }
    }

    /// The oldest `rows` rows leave the window and as many new ones show.
    fn step(&mut self, rows: usize) {
        for _ in 0..rows {
            let row = self.rows.pop_front().expect("a row to leave");
            self.table.unmount(row, |_| {}).expect("a mounted row");
            self.edges.unmount(&self.table, row, &mut self.visits);
        }
        self.show(rows);
        self.edges.check(&self.table).expect("the edges agree");
    }

    /// The arenas' and the columns' lengths.
    fn storage(&self) -> [usize; 4] {
        [
            self.edges.fwd.items.len(),
            self.edges.rev.items.len(),
            self.edges.heads.len(),
            self.edges.revs.len(),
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
    let gone = list.next - 17;
    assert_eq!(
        list.edges.revs[gone as usize],
        Span::EMPTY,
        "a source whose reader left holds no span"
    );

    // The control: rows shown with none leaving need room the list does
    // not have, and the count sees it.
    list.show(4);
    let grown = list.storage();
    assert!(
        grown[0] > warm[0] && grown[1] > warm[1],
        "4 more rows grow both arenas: {warm:?} -> {grown:?}"
    );
}

#[test]
fn a_removed_memos_sources_give_their_spans_back() {
    let mut list = List::new(0);
    let key = Handle::for_test(0);
    assert!(
        list.edges
            .commit_memo(&list.table, key, 100, &[1, 2, 3], &mut list.visits,)
    );
    let read = list.storage();
    list.edges.remove_memo(&list.table, key, &mut list.visits);
    for src in 1..=3 {
        assert_eq!(list.edges.revs[src], Span::EMPTY, "source {src}'s span");
    }
    // A row reading three sources never read takes the room back.
    list.next = 10;
    list.show(1);
    list.edges.commit(
        &list.table,
        list.rows[0],
        PAINT,
        1,
        &[11, 12],
        &mut list.visits,
    );
    list.edges.check(&list.table).expect("the edges agree");
    assert_eq!(
        list.storage()[1],
        read[1],
        "three first reads in the room the memo gave back"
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

#[test]
fn a_states_ids_get_their_columns_at_its_insert() {
    let config = Config {
        cells: 64,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    let columns = phases.edges.revs.len();
    let _st = phases.lease().insert_state(|cx| Rows {
        locals: (0..300).map(|_| cx.local(0)).collect(),
        memo: cx.memo(first),
    });
    let end = phases.states.sources_end() as usize;
    assert!(end > columns + 300, "the state's ids run past the cells'");
    assert_eq!(
        [phases.edges.revs.len(), phases.edges.summary.len()],
        [end, end],
        "every id the state took has its column before any frame"
    );
    assert_eq!(
        [phases.edges.walked.len(), phases.edges.memo_of.len()],
        [end, end]
    );
    assert_eq!(
        phases.edges.memos.len(),
        phases.memos.slots_end() as usize,
        "and its memo its span"
    );
}
