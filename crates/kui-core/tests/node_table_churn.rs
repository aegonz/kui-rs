//! 100,000 random mounts and unmounts on the node table, with moves and
//! header writes between them, each checked against a plain model of the
//! tree.
//!
//! After every operation:
//! - the node id space holds exactly as many slots as the most nodes ever
//!   live at once, and the row space exactly what the most blocks of each
//!   length ever live at once need: ids are bounded by the live count, not
//!   by how many nodes were ever mounted;
//! - when a mount reuses a slot, the id of the slot's last occupant is
//!   refused by every read and write, and its generation is below the new
//!   one's: a stale id never reads the new node. Likewise a reused row
//!   index carries a higher generation than its last owner's;
//! - an unmount reports exactly the model's subtree, children first, and
//!   every id it reports is stale.
//!
//! Every 50 operations the whole tree is compared with the model: roots,
//! each node's children in order, parent, depth, header fields (the flags
//! fixed at mount as the model derives them: ORIGIN for a table root, a
//! segment root or an overlay segment, PAINTS for a segment, OVERLAY
//! inherited), rows and origin rows (distinct row ids, all inside the row
//! space; an origin row exactly when ORIGIN), reserve totals, and tree
//! order from every root.
//!
//! Draw-order labels are given at random points (about one operation in
//! ten). Every check walks the model's whole tree order: the labels given
//! rise strictly along it, an unlabelled node has no labelled child, and
//! right after labelling every node has a label.

use std::collections::{HashMap, HashSet};

use kui_core::node::{
    MountSpec, NodeError, NodeFlags, NodeId, NodeKind, NodeRows, NodeTable, RecordReserve,
    ReserveTotals, SegmentSpec,
};
use kui_core::slots::At;
use kui_records::{KindId, PropId};

/// Mounts and unmounts together; moves and header writes come on top.
const MOUNTS_AND_UNMOUNTS: usize = 100_000;
const TARGET_LIVE: usize = 1_500;
const FULL_CHECK_EVERY: usize = 50;

/// splitmix64: a small deterministic generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

#[derive(Clone)]
struct Model {
    parent: Option<NodeId>,
    children: Vec<NodeId>,
    spec: MountSpec,
    /// The node's flags: the spec's, as the mount fixes them.
    flags: NodeFlags,
}

#[derive(Default)]
struct Tree {
    nodes: HashMap<NodeId, Model>,
    roots: Vec<NodeId>,
    /// Live ids, for picking one at random, and each one's place in it.
    live: Vec<NodeId>,
    place: HashMap<NodeId, usize>,
}

impl Tree {
    fn siblings(&mut self, parent: Option<NodeId>) -> &mut Vec<NodeId> {
        match parent {
            None => &mut self.roots,
            Some(p) => &mut self.nodes.get_mut(&p).unwrap().children,
        }
    }

    /// The flags a node mounted under `parent` with `spec` takes.
    fn mount_flags(&self, parent: Option<NodeId>, spec: MountSpec) -> NodeFlags {
        let free = NodeFlags::from_bits(spec.flags.bits() & !NodeFlags::AT_MOUNT.bits());
        let overlay = spec.flags.contains(NodeFlags::OVERLAY)
            || spec.segment.is_some_and(|segment| segment.overlay)
            || parent.is_some_and(|p| self.nodes[&p].flags.contains(NodeFlags::OVERLAY));
        let origin = parent.is_none()
            || spec
                .segment
                .is_some_and(|segment| segment.root || segment.overlay);
        let mut flags = free;
        for (on, flag) in [
            (overlay, NodeFlags::OVERLAY),
            (origin, NodeFlags::ORIGIN),
            (spec.segment.is_some(), NodeFlags::PAINTS),
        ] {
            if on {
                flags.insert(flag);
            }
        }
        flags
    }

    fn add(&mut self, id: NodeId, parent: Option<NodeId>, at: usize, spec: MountSpec) {
        let flags = self.mount_flags(parent, spec);
        self.siblings(parent).insert(at, id);
        self.nodes.insert(
            id,
            Model {
                parent,
                children: Vec::new(),
                spec,
                flags,
            },
        );
        self.place.insert(id, self.live.len());
        self.live.push(id);
    }

    fn post_order(&self, id: NodeId, out: &mut Vec<NodeId>) {
        for &child in &self.nodes[&id].children {
            self.post_order(child, out);
        }
        out.push(id);
    }

    fn pre_order(&self, id: NodeId, out: &mut Vec<NodeId>) {
        out.push(id);
        for &child in &self.nodes[&id].children {
            self.pre_order(child, out);
        }
    }

    fn remove(&mut self, id: NodeId) -> Vec<NodeId> {
        let mut gone = Vec::new();
        self.post_order(id, &mut gone);
        let parent = self.nodes[&id].parent;
        self.siblings(parent).retain(|&s| s != id);
        for dead in &gone {
            self.nodes.remove(dead);
            let at = self.place.remove(dead).unwrap();
            self.live.swap_remove(at);
            if let Some(&moved) = self.live.get(at) {
                self.place.insert(moved, at);
            }
        }
        gone
    }

    fn depth(&self, id: NodeId) -> u16 {
        let mut depth = 0;
        let mut node = &self.nodes[&id];
        while let Some(parent) = node.parent {
            depth += 1;
            node = &self.nodes[&parent];
        }
        depth
    }
}

/// Bounds and reuse bookkeeping.
struct Bounds {
    peak_live: usize,
    /// Per row-block length: blocks live now, and the most ever live.
    live_blocks: [usize; 65],
    peak_blocks: [usize; 65],
    /// The last id handed out for each slot index.
    last_at: Vec<Option<NodeId>>,
    reuses: usize,
    highest_generation: u32,
    dead: Vec<NodeId>,
    /// The last generation handed out for each row index (0: never).
    last_row_generation: Vec<u32>,
    row_reuses: usize,
}

impl Bounds {
    fn new() -> Self {
        Self {
            peak_live: 0,
            live_blocks: [0; 65],
            peak_blocks: [0; 65],
            last_at: Vec::new(),
            reuses: 0,
            highest_generation: 0,
            dead: Vec::new(),
            last_row_generation: Vec::new(),
            row_reuses: 0,
        }
    }

    /// Rows just handed out: each reused index must carry a generation
    /// above its last owner's.
    fn rows_handed_out(&mut self, rows: NodeRows) {
        rows.iter().for_each(|row| self.row_handed_out(row));
    }

    fn row_handed_out(&mut self, row: PropId) {
        let index = row.index() as usize;
        if index >= self.last_row_generation.len() {
            self.last_row_generation.resize(index + 1, 0);
        }
        let last = self.last_row_generation[index];
        if last != 0 {
            assert!(
                row.generation() > last,
                "row {row:?} after generation {last}"
            );
            self.row_reuses += 1;
        }
        self.last_row_generation[index] = row.generation();
    }

    fn block_added(&mut self, len: u8) {
        let len = len as usize;
        if len > 0 {
            self.live_blocks[len] += 1;
            self.peak_blocks[len] = self.peak_blocks[len].max(self.live_blocks[len]);
        }
    }

    fn block_freed(&mut self, len: u8) {
        if len > 0 {
            self.live_blocks[len as usize] -= 1;
        }
    }

    fn row_space(&self) -> u32 {
        (1..=64)
            .map(|len| (self.peak_blocks[len] * len) as u32)
            .sum()
    }

    fn live_rows(&self) -> u32 {
        (1..=64)
            .map(|len| (self.live_blocks[len] * len) as u32)
            .sum()
    }
}

fn stale_everywhere(t: &mut NodeTable, old: NodeId) {
    assert!(!t.contains(old), "{old:?} still answers");
    assert!(t.node(old).is_none(), "{old:?} still reads a node");
    assert!(t.children(old).is_none());
    assert!(t.preorder(old).is_none());
    assert_eq!(t.ancestors(old).count(), 0);
    assert!(t.lanes_mut(old).is_none());
    assert_eq!(t.set_flags(old, NodeFlags::KEYS), Err(NodeError::Stale));
    assert_eq!(
        t.set_reserve(old, RecordReserve::NONE),
        Err(NodeError::Stale)
    );
    assert_eq!(t.set_rows(old, 1), Err(NodeError::Stale));
    assert_eq!(t.move_to(old, At::Start), Err(NodeError::Stale));
    assert_eq!(t.unmount(old, |_| ()), Err(NodeError::Stale));
    assert_eq!(
        t.mount(Some(old), At::End, MountSpec::new(NodeKind::new(0))),
        Err(NodeError::StaleParent)
    );
}

fn random_spec(rng: &mut Rng) -> MountSpec {
    let rows = if rng.chance(2) {
        rng.below(65) as u8
    } else {
        rng.below(4) as u8
    };
    let mut flags = NodeFlags::NONE;
    if rng.chance(20) {
        flags |= NodeFlags::FOCUSABLE;
    }
    if rng.chance(20) {
        flags |= NodeFlags::KEYS;
    }
    // Fixed bits named in the flags: dropped at mount, kept by set_flags.
    for flag in [NodeFlags::OVERLAY, NodeFlags::ORIGIN, NodeFlags::PAINTS] {
        if rng.chance(5) {
            flags |= flag;
        }
    }
    let reserve = RecordReserve::NONE
        .records(KindId::Quad, rng.below(8) as u32)
        .glyph_run(rng.below(32) as u32);
    let segment = rng.chance(40).then(|| SegmentSpec {
        overlay: rng.chance(5),
        root: rng.chance(30),
    });
    MountSpec {
        kind: NodeKind::new(rng.below(16) as u16),
        flags,
        reserve,
        rows,
        segment,
        child_row: None,
        hotkeys_preempt: false,
        init: false,
    }
}

/// A position among `siblings` (the model's order), and the index the
/// model inserts at once the moving node (if any) is out of the list.
fn random_place(rng: &mut Rng, siblings: &[NodeId]) -> (At, usize) {
    if siblings.is_empty() {
        return if rng.chance(50) {
            (At::Start, 0)
        } else {
            (At::End, 0)
        };
    }
    match rng.below(4) {
        0 => (At::Start, 0),
        1 => (At::End, siblings.len()),
        2 => {
            let k = rng.below(siblings.len());
            (At::Before(siblings[k]), k)
        }
        _ => {
            let k = rng.below(siblings.len());
            (At::After(siblings[k]), k + 1)
        }
    }
}

/// The labels along the model's whole tree order: those given rise
/// strictly, none sits under an unlabelled parent, and with `all` every
/// node has one.
fn check_order(t: &NodeTable, tree: &Tree, all: bool) {
    let mut order = Vec::with_capacity(tree.live.len());
    for &root in &tree.roots {
        tree.pre_order(root, &mut order);
    }
    let mut last = 0;
    for id in order {
        let node = t.node(id).unwrap();
        match node.label() {
            Some(label) => {
                assert!(label > last, "{id:?}'s label {label} is not past {last}");
                last = label;
                if let Some(parent) = node.parent() {
                    assert!(
                        t.node(parent).unwrap().label().is_some(),
                        "{id:?} is labelled under an unlabelled parent"
                    );
                }
            }
            None => assert!(!all, "{id:?} has no label after labelling"),
        }
    }
}

fn full_check(t: &NodeTable, tree: &Tree, bounds: &Bounds, rng: &mut Rng) {
    check_order(t, tree, false);
    assert_eq!(t.roots().iter().collect::<Vec<_>>(), tree.roots, "roots");
    let mut totals = ReserveTotals::default();
    let mut row_ids = HashSet::new();
    for (&id, model) in &tree.nodes {
        let node = t.node(id).expect("a live node reads");
        assert_eq!(node.parent(), model.parent, "parent of {id:?}");
        assert_eq!(node.depth(), tree.depth(id), "depth of {id:?}");
        assert_eq!(node.kind(), model.spec.kind);
        assert_eq!(node.flags(), model.flags, "flags of {id:?}");
        assert_eq!(node.reserve(), model.spec.reserve);
        let children: Vec<_> = node.children().iter().collect();
        assert_eq!(children, model.children, "children of {id:?}");
        let back: Vec<_> = node.children().iter().rev().collect();
        assert!(
            back.iter().rev().eq(model.children.iter()),
            "reversed children of {id:?}"
        );
        assert_eq!(node.children().len(), model.children.len());
        let rows = node.rows();
        assert_eq!(rows.len(), model.spec.rows as usize);
        let origin = node.origin_row();
        assert_eq!(
            origin.is_some(),
            model.flags.contains(NodeFlags::ORIGIN),
            "origin row of {id:?}"
        );
        for row in rows.iter().chain(origin) {
            assert!(row.index() < t.row_slots(), "row inside the row space");
            assert!(
                row_ids.insert(row.index()),
                "row {} owned twice",
                row.index()
            );
        }
        totals.record_bytes += u64::from(model.spec.reserve.record_bytes());
        totals.runs += u64::from(model.spec.reserve.runs());
        totals.glyphs += u64::from(model.spec.reserve.glyphs());
        totals.given_runs += u64::from(model.spec.reserve.given_runs());
    }
    assert_eq!(t.reserve_totals(), totals);
    for &root in &tree.roots {
        let mut want = Vec::new();
        tree.pre_order(root, &mut want);
        assert_eq!(
            t.preorder(root).unwrap().collect::<Vec<_>>(),
            want,
            "tree order"
        );
    }
    // A sample of every id that ever died: the newest and some at random.
    let newest = bounds.dead.len().saturating_sub(200);
    for &old in &bounds.dead[newest..] {
        assert!(!t.contains(old) && t.node(old).is_none(), "{old:?} answers");
    }
    for _ in 0..200.min(bounds.dead.len()) {
        let old = bounds.dead[rng.below(bounds.dead.len())];
        assert!(!t.contains(old) && t.node(old).is_none(), "{old:?} answers");
    }
}

fn mount_one(t: &mut NodeTable, tree: &mut Tree, bounds: &mut Bounds, rng: &mut Rng) {
    let parent = if tree.live.is_empty() || rng.chance(2) {
        None
    } else {
        Some(tree.live[rng.below(tree.live.len())])
    };
    let (at, model_at) = random_place(rng, tree.siblings(parent));
    let spec = random_spec(rng);
    let id = t.mount(parent, at, spec).expect("mount");
    let index = id.index() as usize;
    if index >= bounds.last_at.len() {
        bounds.last_at.resize(index + 1, None);
    }
    if let Some(old) = bounds.last_at[index] {
        // The old id must read nothing, before anything else is asked.
        stale_everywhere(t, old);
        assert!(id.generation() > old.generation(), "{old:?} then {id:?}");
        bounds.reuses += 1;
    }
    bounds.last_at[index] = Some(id);
    bounds.highest_generation = bounds.highest_generation.max(id.generation());
    bounds.block_added(spec.rows);
    bounds.rows_handed_out(t.node(id).unwrap().rows());
    if let Some(origin) = t.node(id).unwrap().origin_row() {
        bounds.block_added(1);
        bounds.row_handed_out(origin);
    }
    tree.add(id, parent, model_at, spec);
}

fn unmount_one(t: &mut NodeTable, tree: &mut Tree, bounds: &mut Bounds, rng: &mut Rng) {
    let id = tree.live[rng.below(tree.live.len())];
    let want = tree.remove(id);
    let mut got = Vec::new();
    let removed = t
        .unmount(id, |gone| {
            got.push(gone.id);
            assert_eq!(gone.rows.len(), gone.rows.iter().count());
            bounds.block_freed(gone.rows.len() as u8);
            assert_eq!(
                gone.origin.is_some(),
                gone.flags.contains(NodeFlags::ORIGIN)
            );
            if gone.origin.is_some() {
                bounds.block_freed(1);
            }
        })
        .expect("unmount");
    assert_eq!(got, want, "the subtree, children first");
    assert_eq!(removed as usize, want.len());
    for &dead in &got {
        assert!(!t.contains(dead));
        bounds.dead.push(dead);
    }
}

fn move_one(t: &mut NodeTable, tree: &mut Tree, rng: &mut Rng) {
    let id = tree.live[rng.below(tree.live.len())];
    let parent = tree.nodes[&id].parent;
    let siblings = tree.siblings(parent);
    let from = siblings.iter().position(|&s| s == id).unwrap();
    let (at, _) = random_place(rng, siblings);
    // The model's answer: take it out, then place it as the table does (a
    // move next to itself stays put).
    let mut order = siblings.clone();
    order.remove(from);
    let to = match at {
        At::Start => 0,
        At::End => order.len(),
        At::Before(s) | At::After(s) if s == id => from,
        At::Before(s) => order.iter().position(|&x| x == s).unwrap(),
        At::After(s) => order.iter().position(|&x| x == s).unwrap() + 1,
    };
    order.insert(to, id);
    t.move_to(id, at).expect("move");
    *tree.siblings(parent) = order;
}

fn rewrite_one(t: &mut NodeTable, tree: &mut Tree, bounds: &mut Bounds, rng: &mut Rng) {
    let id = tree.live[rng.below(tree.live.len())];
    let fresh = random_spec(rng);
    let node = tree.nodes.get_mut(&id).unwrap();
    let model = &mut node.spec;
    match rng.below(3) {
        0 => {
            assert_eq!(t.set_flags(id, fresh.flags), Ok(node.flags));
            let fixed = node.flags.bits() & NodeFlags::AT_MOUNT.bits();
            let free = fresh.flags.bits() & !NodeFlags::AT_MOUNT.bits();
            node.flags = NodeFlags::from_bits(fixed | free);
        }
        1 => {
            assert_eq!(t.set_reserve(id, fresh.reserve), Ok(model.reserve));
            model.reserve = fresh.reserve;
        }
        _ => {
            let old = t.set_rows(id, fresh.rows).expect("set rows");
            assert_eq!(old.len(), model.rows as usize);
            bounds.block_added(fresh.rows);
            bounds.block_freed(model.rows);
            bounds.rows_handed_out(t.node(id).unwrap().rows());
            model.rows = fresh.rows;
        }
    }
}

/// The bounds every operation must leave: exact, so a slot or a row block
/// cut where a free one existed fails here at once.
fn check_bounds(t: &NodeTable, tree: &Tree, bounds: &mut Bounds, op: usize) {
    bounds.peak_live = bounds.peak_live.max(tree.live.len());
    assert_eq!(t.len(), tree.live.len(), "op {op}");
    assert_eq!(t.retired(), 0);
    assert_eq!(
        t.slots() as usize,
        bounds.peak_live,
        "op {op}: node ids past the peak"
    );
    assert_eq!(
        t.row_slots(),
        bounds.row_space(),
        "op {op}: row ids past the peaks"
    );
    assert_eq!(t.live_rows(), bounds.live_rows(), "op {op}");
}

#[test]
fn random_churn_keeps_ids_bounded_and_never_aliases_a_stale_id() {
    let mut rng = Rng(0x5EED_0003);
    let mut t = NodeTable::new();
    let mut tree = Tree::default();
    let mut bounds = Bounds::new();
    let (mut mounts, mut unmounts, mut moves) = (0_usize, 0_usize, 0_usize);
    let mut op = 0_usize;
    while mounts + unmounts < MOUNTS_AND_UNMOUNTS {
        op += 1;
        // A random node's subtree averages several nodes, so unmounts are
        // rarer than mounts; the mix holds the tree near its target size.
        let (mount, unmount, shift) = if tree.live.len() < TARGET_LIVE {
            (70, 8, 12)
        } else {
            (50, 15, 20)
        };
        let roll = rng.below(100);
        if tree.live.is_empty() || roll < mount {
            mount_one(&mut t, &mut tree, &mut bounds, &mut rng);
            mounts += 1;
        } else if roll < mount + unmount {
            unmount_one(&mut t, &mut tree, &mut bounds, &mut rng);
            unmounts += 1;
        } else if roll < mount + unmount + shift {
            move_one(&mut t, &mut tree, &mut rng);
            moves += 1;
        } else {
            rewrite_one(&mut t, &mut tree, &mut bounds, &mut rng);
        }
        check_bounds(&t, &tree, &mut bounds, op);
        if rng.chance(10) {
            t.label_pending(|_, _, _| ());
            check_order(&t, &tree, true);
        }
        if op.is_multiple_of(FULL_CHECK_EVERY) {
            full_check(&t, &tree, &bounds, &mut rng);
        }
    }
    full_check(&t, &tree, &bounds, &mut rng);
    for &old in &bounds.dead {
        assert!(!t.contains(old) && t.node(old).is_none(), "{old:?} answers");
    }
    t.label_pending(|_, _, _| ());
    check_order(&t, &tree, true);
    let order = t.order_stats();
    let ever_mounted = mounts;
    println!("labels: {order:?}");
    assert!(order.labelled >= mounts as u64, "every mount was labelled");
    println!(
        "{op} ops: {mounts} mounts, {unmounts} unmounts, {moves} moves; {} live at the end, \
         peak {} = slots {}; {ever_mounted} ids handed out, {} slot reuses, highest generation {}; \
         rows: {} live, space {}, {} row reuses",
        t.len(),
        bounds.peak_live,
        t.slots(),
        bounds.reuses,
        bounds.highest_generation,
        t.live_rows(),
        t.row_slots(),
        bounds.row_reuses,
    );
    // The churn did reuse slots, many times over.
    assert!(bounds.reuses > ever_mounted / 2, "{} reuses", bounds.reuses);
    assert!(bounds.highest_generation > 10);
    assert!(
        bounds.row_reuses > 10_000,
        "{} row reuses",
        bounds.row_reuses
    );
    assert!((t.slots() as usize) < ever_mounted / 10);
}
