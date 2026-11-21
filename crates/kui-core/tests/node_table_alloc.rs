//! The node table allocates nothing at a steady size, counted by
//! `kui-counters`' allocator on this thread.
//!
//! A tree of 2,000 nodes churns: a random subtree is unmounted and as many
//! nodes are mounted back (with the same row counts) under random parents,
//! and nodes are moved, re-flagged, given new reserves and new rows,
//! walked, and labelled in draw order. After a warm-up the churn makes 0
//! allocations. The control: a mount that needs a new slot does allocate,
//! and the count sees it.

use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, NodeTable, RecordReserve};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::KindId;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const NODES: usize = 2_000;

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

/// The churn's state, every buffer sized up front.
struct Churn {
    t: NodeTable,
    rng: Rng,
    /// Live ids, and each slot's place in `live`.
    live: Vec<NodeId>,
    place: Vec<usize>,
    /// The row counts of the nodes the last unmount removed.
    gone_rows: Vec<u8>,
    /// Nodes unmounted (and mounted back) so far.
    churned: usize,
}

impl Churn {
    fn new() -> Self {
        let mut churn = Self {
            t: NodeTable::new(),
            rng: Rng(0x0A11_0C05),
            live: Vec::with_capacity(NODES),
            place: vec![0; NODES],
            gone_rows: Vec::with_capacity(NODES),
            churned: 0,
        };
        let root = churn.t.mount(None, At::End, spec(0)).unwrap();
        churn.track(root);
        while churn.live.len() < NODES {
            let rows = (churn.live.len() % 4) as u8;
            churn.mount_random(rows);
        }
        // Every row length in use has had a spare block, so replacing a
        // node's rows never needs a new one later.
        for rows in 1..4 {
            let id = churn.live[rows];
            let len = churn.t.node(id).unwrap().rows().len() as u8;
            churn.t.set_rows(id, len).unwrap();
        }
        churn
    }

    fn track(&mut self, id: NodeId) {
        self.place[id.index() as usize] = self.live.len();
        self.live.push(id);
    }

    fn mount_random(&mut self, rows: u8) {
        let parent = if self.live.is_empty() {
            None
        } else {
            Some(self.live[self.rng.below(self.live.len())])
        };
        let at = match parent.and_then(|p| self.t.children(p).unwrap().first()) {
            Some(first) if self.rng.below(2) == 0 => At::After(first),
            _ => At::Start,
        };
        let id = self.t.mount(parent, at, spec(rows)).unwrap();
        self.track(id);
    }

    /// One round: unmount a subtree and mount as many nodes back, then
    /// move, rewrite and walk.
    fn round(&mut self) {
        let victim = self.live[self.rng.below(self.live.len())];
        self.gone_rows.clear();
        let (live, place, gone_rows) = (&mut self.live, &mut self.place, &mut self.gone_rows);
        self.t
            .unmount(victim, |gone| {
                gone_rows.push(gone.rows.len() as u8);
                let at = place[gone.id.index() as usize];
                live.swap_remove(at);
                if let Some(moved) = live.get(at) {
                    place[moved.index() as usize] = at;
                }
            })
            .unwrap();
        self.churned += self.gone_rows.len();
        while let Some(rows) = self.gone_rows.pop() {
            self.mount_random(rows);
        }
        let id = self.live[self.rng.below(self.live.len())];
        let sibling = self.t.node(id).unwrap().next_sibling();
        if let Some(sibling) = sibling {
            self.t.move_to(id, At::After(sibling)).unwrap();
        }
        self.t.move_to(id, At::Start).unwrap();
        self.t.set_flags(id, NodeFlags::FOCUSABLE).unwrap();
        self.t
            .lanes_mut(id)
            .unwrap()
            .insert(LaneBits::from_bits(0b11));
        let reserve = RecordReserve::NONE.glyph_run(self.rng.below(64) as u32);
        self.t.set_reserve(id, reserve).unwrap();
        let len = self.t.node(id).unwrap().rows().len() as u8;
        self.t.set_rows(id, len).unwrap();
        let walked = self.t.ancestors(id).count() + self.t.preorder(id).unwrap().count();
        assert!(walked >= 2);
        self.t.label_pending(|_, _, _| ());
    }
}

fn spec(rows: u8) -> MountSpec {
    MountSpec {
        rows,
        reserve: RecordReserve::NONE.records(KindId::Quad, 2),
        ..MountSpec::new(NodeKind::new(3))
    }
}

#[test]
fn churn_at_a_steady_size_allocates_nothing() {
    let mut churn = Churn::new();
    for _ in 0..2_000 {
        churn.round();
    }
    let slots = churn.t.slots();
    let churned = churn.churned;
    let labelled = churn.t.order_stats().labelled;
    let before = Snapshot::now();
    for _ in 0..20_000 {
        churn.round();
    }
    let counted = Snapshot::now().since(before);
    let churned = churn.churned - churned;
    let labelled = churn.t.order_stats().labelled - labelled;
    println!(
        "20,000 rounds: {churned} nodes unmounted and mounted back, {labelled} labels given, \
         {counted:?}"
    );
    assert_eq!(counted.allocs(), 0, "{counted:?}");
    assert!(
        labelled > churned as u64,
        "the labelling did real work: {labelled}"
    );
    assert!(
        churned > 100_000,
        "the churn did real work: {churned} nodes"
    );
    assert_eq!(churn.t.len(), NODES);
    assert_eq!(churn.t.slots(), slots, "no new slot after the warm-up");
}

#[test]
fn the_count_sees_a_mount_that_needs_a_new_slot() {
    let mut t = NodeTable::new();
    let before = Snapshot::now();
    t.mount(None, At::End, spec(2)).unwrap();
    let counted = Snapshot::now().since(before);
    assert!(counted.allocs() > 0, "{counted:?}");
}

#[test]
fn mounts_and_unmounts_with_no_labelling_between_them_allocate_nothing() {
    let mut t = NodeTable::with_capacity(64, 64);
    let root = t.mount(None, At::End, spec(0)).unwrap();
    t.label_pending(|_, _, _| ());
    let churn = |t: &mut NodeTable, times: usize| {
        for _ in 0..times {
            let id = t.mount(Some(root), At::End, spec(1)).unwrap();
            t.unmount(id, |_| ()).unwrap();
        }
    };
    churn(&mut t, 1_000);
    let before = Snapshot::now();
    churn(&mut t, 100_000);
    let counted = Snapshot::now().since(before);
    assert_eq!(counted.allocs(), 0, "{counted:?}");
    assert!(t.labels_pending(), "the churn listed nodes");
    t.label_pending(|_, _, _| ());
    assert_eq!(t.len(), 1);
}
