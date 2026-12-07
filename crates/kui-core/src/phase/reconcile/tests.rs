//! The keyed reconcile: skips, masked lanes, the walk, the reports.

use std::cell::Cell;
use std::marker::PhantomData;
use std::time::Instant;

use kui_records::{DeltaCapacity, FrameDelta};

use super::super::lane::Lane;
use super::super::*;
use super::AlwaysRebuild;
use crate::cells::Local;
use crate::input::{Button, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text};
use crate::node::{RecordReserve, SegmentSpec};

/// A child of the list: key, props, and what it does ([`Does`]).
type Entry = (u64, u64, u16);

/// Bits of an [`Entry`]'s third field past the six that name the lanes
/// reading the props.
struct Does;

impl Does {
    /// It keeps one grandchild, by a reconcile of its own.
    const GRAND: u16 = 1 << 6;
    /// Its body is an [`Other`], not an [`Item`].
    const OTHER: u16 = 1 << 7;
    /// Its Paint reads [`Items::own`]: a source of its own.
    const OWN: u16 = 1 << 8;
}

crate::state! {
    /// What the list shows and what its children read.
    struct Items {
        /// The children, in order.
        list: Local<Vec<Entry>>,
        /// Read by the root's Build: a re-run that changes no child.
        tick: Local<u64>,
        /// Read in Paint by a child that does [`Does::OWN`].
        own: Local<u64>,
        /// While false, the children's Paint reads no props.
        gate: Local<bool>,
    }
}

/// A list's child: it counts its runs in each lane, and the lanes in
/// `does` read its props (Paint only while the gate is open).
struct Item {
    st: StateId<Items>,
    does: u16,
    runs: [Cell<u32>; 6],
    /// The props its last read saw.
    seen: Cell<u64>,
    /// [`Items::own`], as its last Paint saw it.
    own: u64,
    /// The grandchild it keeps, if any.
    grand: Option<NodeId>,
}

impl Item {
    fn new(st: StateId<Items>, does: u16) -> Self {
        Self {
            st,
            does,
            runs: Default::default(),
            seen: Cell::new(u64::MAX),
            own: u64::MAX,
            grand: None,
        }
    }

    fn run<L: Lane>(&self, rd: &Rd<'_, L>) {
        let lane = L::BIT;
        self.runs[lane as usize].set(self.runs[lane as usize].get() + 1);
        let open = lane != PAINT || *rd.local(&rd.state(self.st).gate);
        if self.does & 1 << lane != 0 && open {
            self.seen.set(*rd.props::<u64>());
        }
    }

    fn runs(&self) -> [u32; 6] {
        self.runs.each_ref().map(Cell::get)
    }
}

impl Body for Item {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.run(rd);
        if self.does & Does::GRAND != 0 {
            let st = self.st;
            self.grand =
                cx.children(|kids| kids.child_with(0, painted(), (), || Item::new(st, 0)).ok());
        }
    }
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.run(rd);
        cx.stack()
    }
    fn place(&mut self, rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {
        self.run(rd);
    }
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.run(rd);
        if self.does & Does::OWN != 0 {
            self.own = *rd.local(&rd.state(self.st).own);
        }
    }
    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.run(rd);
    }
    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, _cx: &mut SemanticsCx) {
        self.run(rd);
    }
}

/// Another body, for a key whose body type changes.
struct Other;

impl Body for Other {}

/// A window's root: told its state before the first frame.
trait Root: Body {
    fn attach(&mut self, st: StateId<Items>);
}

/// The list: its Build reads the entries and names them as its children.
#[derive(Default)]
struct List {
    st: Option<StateId<Items>>,
    /// The children named by the last Build, in order.
    ids: Vec<NodeId>,
    /// What its reconciles unmounted, in order.
    removed: Vec<NodeId>,
    /// Its Measure and Place runs.
    measures: Cell<u32>,
    places: u32,
}

impl Root for List {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for List {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let items = rd.state(st);
        let _ = rd.local(&items.tick);
        let list = rd.local(&items.list);
        let Self { ids, removed, .. } = self;
        ids.clear();
        cx.children_with(
            |gone| removed.push(gone.id),
            |kids| {
                for &(key, props, does) in list {
                    let id = if does & Does::OTHER != 0 {
                        kids.child_with(key, painted(), props, || Other)
                    } else {
                        kids.child_with(key, painted(), props, || Item::new(st, does))
                    };
                    ids.push(id.expect("a mount"));
                }
            },
        );
    }
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        cx.stack()
    }
    fn place(&mut self, _rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {
        self.places += 1;
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Items>,
}

impl Window {
    fn new(list: Vec<Entry>) -> Self {
        Self::rooted(List::default(), list)
    }

    /// A window with `root`, past its first frame.
    fn rooted<R: Root>(root: R, list: Vec<Entry>) -> Self {
        let config = Config {
            nodes: 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, root);
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Items {
            list: cx.local(list),
            tick: cx.local(0),
            own: cx.local(0),
            gate: cx.local(true),
        });
        let node = lease.root();
        lease.body_mut::<R>(node).expect("the root").attach(st);
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
        };
        window.frame();
        window
    }

    /// One frame: what it visited.
    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    /// Write the state, and run a frame.
    fn edit(&mut self, write: impl FnOnce(&mut Items, &mut Marks)) -> Visits {
        let st = self.st;
        self.phases.lease().update(st, write);
        self.frame()
    }

    fn set_list(&mut self, list: Vec<Entry>) -> Visits {
        self.edit(|items, marks| {
            items.list.set(marks, list);
        })
    }

    fn tick(&mut self) -> Visits {
        self.edit(|items, marks| items.tick.edit(marks, |tick| *tick += 1))
    }

    fn root<R: Root>(&self) -> &R {
        self.phases.body(self.phases.root()).expect("the root")
    }

    fn list(&self) -> &List {
        self.root()
    }

    fn item(&self, node: NodeId) -> &Item {
        self.phases
            .body::<Item>(node)
            .expect("an item, seen through")
    }

    /// The root's children, in table order.
    fn children(&self) -> Vec<NodeId> {
        let root = self.phases.root();
        let children = self.phases.nodes().children(root).expect("the root");
        children.iter().collect()
    }
}

/// A reconciled child's spec when it paints: [`Kids::child`]'s plain
/// node with a segment, since Paint runs only on a node with one. The
/// bodies here read their props in Paint.
fn painted() -> MountSpec {
    MountSpec::new(NodeKind::new(0)).segment(SegmentSpec::default())
}

/// Entries keyed `keys`, props equal to the key, reading in Paint.
fn entries(keys: &[u64]) -> Vec<Entry> {
    keys.iter().map(|&key| (key, key, 1 << PAINT)).collect()
}

/// The lanes `now` ran that `then` had not.
fn ran(now: [u32; 6], then: [u32; 6]) -> Vec<u8> {
    (0..6)
        .filter(|&lane| now[lane as usize] != then[lane as usize])
        .collect()
}

/// Bar (b): a parent re-run whose child's props are equal visits nothing
/// at the child or below it; the compare is counted. The positive control:
/// unequal props re-run that child's Paint, which read them, and nothing
/// else of it or below it.
#[test]
fn an_equal_rebind_skips_the_child_and_its_subtree() {
    let grand = 1 << PAINT | Does::GRAND;
    let mut w = Window::new(vec![
        (0, 10, 1 << PAINT),
        (1, 20, grand),
        (2, 30, 1 << PAINT),
    ]);
    let child = w.list().ids[1];
    let below = w.item(child).grand.expect("a grandchild");
    let (runs, grand_runs) = (w.item(child).runs(), w.item(below).runs());
    let step = w.tick();
    assert_eq!(
        (
            step.lane(BUILD),
            step.total(),
            step.compares(),
            step.skips()
        ),
        (1, 1, 3, 3),
        "the list's Build alone, three compares, three skips"
    );
    assert_eq!(w.item(child).runs(), runs);
    assert_eq!(w.item(below).runs(), grand_runs);
    let step = w.set_list(vec![
        (0, 10, 1 << PAINT),
        (1, 21, grand),
        (2, 30, 1 << PAINT),
    ]);
    assert_eq!(
        (step.lane(BUILD), step.lane(PAINT), step.total()),
        (1, 1, 2),
        "the list's Build and the child's Paint"
    );
    assert_eq!((step.compares(), step.skips()), (3, 2));
    assert_eq!(w.item(child).seen.get(), 21);
    assert_eq!(ran(w.item(child).runs(), runs), [PAINT]);
    assert_eq!(
        w.item(below).runs(),
        grand_runs,
        "the grandchild did not run"
    );
}

/// F-230: with Semantics on, a child a reconcile mounts runs its
/// Semantics in its first frame, and so does the grandchild it keeps, once
/// each. Its Semantics then read its props, so an unequal rebind re-runs
/// it, and not its sibling's.
#[test]
fn a_reconciled_mount_runs_its_semantics_while_semantics_is_on() {
    let reads = 1 << SEMANTICS;
    let mut w = Window::new(vec![(0, 1, reads)]);
    w.phases.set_semantics(true);
    w.frame();
    let sibling = w.list().ids[0];
    assert_eq!(w.item(sibling).runs()[SEMANTICS as usize], 1);
    w.set_list(vec![(0, 1, reads), (1, 5, reads | Does::GRAND)]);
    let child = w.list().ids[1];
    let below = w.item(child).grand.expect("a grandchild");
    let semantics = |w: &Window, node| w.item(node).runs()[SEMANTICS as usize];
    assert_eq!(semantics(&w, child), 1, "the new child runs its Semantics");
    assert_eq!(semantics(&w, below), 1, "and so does its grandchild");
    w.frame();
    assert_eq!((semantics(&w, child), semantics(&w, below)), (1, 1), "once");
    w.set_list(vec![(0, 1, reads), (1, 6, reads | Does::GRAND)]);
    assert_eq!(w.item(child).seen.get(), 6);
    assert_eq!(semantics(&w, child), 2, "an unequal rebind re-runs it");
    assert_eq!(semantics(&w, sibling), 1, "and not its equal sibling");
}

/// An unequal rebind re-runs exactly the lanes whose last run read the
/// props: Build and Props for one child, Measure for another.
#[test]
fn an_unequal_rebind_reruns_only_the_lanes_that_read_the_props() {
    let mut w = Window::new(vec![(0, 1, 1 << BUILD | 1 << PROPS), (1, 1, 1 << MEASURE)]);
    let (a, b) = (w.list().ids[0], w.list().ids[1]);
    let (runs_a, runs_b) = (w.item(a).runs(), w.item(b).runs());
    w.set_list(vec![(0, 2, 1 << BUILD | 1 << PROPS), (1, 2, 1 << MEASURE)]);
    assert_eq!(ran(w.item(a).runs(), runs_a), [BUILD, PROPS]);
    assert_eq!(ran(w.item(b).runs(), runs_b), [MEASURE]);
    assert_eq!((w.item(a).seen.get(), w.item(b).seen.get()), (2, 2));
}

/// The mask is exact for each lane's last run: a Paint that stopped
/// reading the props is not re-run by a rebind, and one that reads them
/// again sees the newest.
#[test]
fn the_mask_follows_each_lanes_last_run() {
    let mut w = Window::new(entries(&[0]));
    let child = w.list().ids[0];
    w.edit(|items, marks| {
        items.gate.set(marks, false);
    });
    let runs = w.item(child).runs();
    let step = w.set_list(vec![(0, 5, 1 << PAINT)]);
    assert_eq!((step.lane(PAINT), step.compares(), step.skips()), (0, 1, 0));
    assert_eq!(w.item(child).runs(), runs, "an unequal rebind, no lane");
    w.edit(|items, marks| {
        items.gate.set(marks, true);
    });
    assert_eq!(w.item(child).seen.get(), 5, "the props it reads again");
}

/// Bar (a), the control: a child changed through its own source runs
/// alone, and nothing is compared.
#[test]
fn a_child_changed_through_its_own_source_costs_no_compare() {
    let mut w = Window::new(vec![(0, 0, 1 << PAINT), (1, 1, 1 << PAINT | Does::OWN)]);
    let child = w.list().ids[1];
    let runs = w.item(child).runs();
    let step = w.edit(|items, marks| {
        items.own.set(marks, 9);
    });
    assert_eq!((step.lane(PAINT), step.total(), step.compares()), (1, 1, 0));
    assert_eq!(w.item(child).own, 9);
    assert_eq!(ran(w.item(child).runs(), runs), [PAINT]);
}

/// The walk keeps every named child and moves it into place; a removal is
/// found at the look-ahead, an insert and a move through the index, built
/// once each; unnamed children go, and are reported.
#[test]
fn the_walk_keeps_children_by_key() {
    let mut w = Window::new(entries(&[0, 1, 2, 3, 4]));
    let ids = w.list().ids.clone();
    let builds = w.phases.index_builds();
    // A removal: the cursor's look-ahead finds 2.
    w.set_list(entries(&[0, 2, 3, 4]));
    assert_eq!(w.children(), [ids[0], ids[2], ids[3], ids[4]]);
    assert_eq!(w.phases.index_builds(), builds, "no lookup");
    assert_eq!(w.list().removed, [ids[1]]);
    assert!(!w.phases.nodes().contains(ids[1]));
    // A move to the front: one index build.
    w.set_list(entries(&[4, 0, 2, 3]));
    assert_eq!(w.children(), [ids[4], ids[0], ids[2], ids[3]]);
    assert_eq!(w.phases.index_builds(), builds + 1);
    // An insert: one more.
    w.set_list(entries(&[4, 9, 0, 2, 3]));
    let new = w.list().ids[1];
    assert!(!ids.contains(&new));
    assert_eq!(w.children(), [ids[4], new, ids[0], ids[2], ids[3]]);
    assert_eq!(w.phases.index_builds(), builds + 2);
    // A move toward the back: the look-ahead finds 2, and 0 goes behind
    // the unnamed children until it is named.
    w.set_list(entries(&[4, 9, 2, 3, 0]));
    assert_eq!(w.children(), [ids[4], new, ids[2], ids[3], ids[0]]);
    assert_eq!(w.phases.index_builds(), builds + 2);
    // A swap of neighbours: the look-ahead finds 2, then 9 is behind the
    // unnamed ones, a lookup.
    w.set_list(entries(&[4, 2, 9, 3, 0]));
    assert_eq!(w.children(), [ids[4], ids[2], new, ids[3], ids[0]]);
    assert_eq!(w.phases.index_builds(), builds + 3);
    // Another body type for key 0: a new child in its place, the old one
    // reported.
    let mut list = entries(&[4, 2, 9, 3, 0]);
    list[4].2 |= Does::OTHER;
    w.set_list(list);
    let other = w.list().ids[4];
    assert!(other != ids[0] && w.phases.body::<Other>(other).is_some());
    assert_eq!(w.children(), [ids[4], ids[2], new, ids[3], other]);
    assert_eq!(w.list().removed, [ids[1], ids[0]]);
    // Nothing named: all go, reported in order.
    w.set_list(Vec::new());
    assert!(w.children().is_empty());
    assert_eq!(w.list().removed[2..], [ids[4], ids[2], new, ids[3], other]);
}

/// A key bound to props of another type is a new child, the old one
/// reported.
#[test]
fn another_props_type_is_a_new_child() {
    #[derive(Default)]
    struct Keeps {
        st: Option<StateId<Items>>,
        ids: Vec<NodeId>,
        removed: Vec<NodeId>,
    }
    impl Root for Keeps {
        fn attach(&mut self, st: StateId<Items>) {
            self.st = Some(st);
        }
    }
    impl Body for Keeps {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let st = self.st.expect("attached");
            let wide = *rd.local(&rd.state(st).tick) != 0;
            let Self { ids, removed, .. } = self;
            let id = cx.children_with(
                |gone| removed.push(gone.id),
                |kids| {
                    if wide {
                        kids.child(0, 1_u64, || Item::new(st, 0))
                    } else {
                        kids.child(0, 1_u32, || Item::new(st, 0))
                    }
                },
            );
            ids.push(id.expect("a mount"));
        }
    }
    let mut w = Window::rooted(Keeps::default(), Vec::new());
    w.tick();
    w.tick();
    let keeps = w.root::<Keeps>();
    assert_ne!(keeps.ids[0], keeps.ids[1], "u32 props, then u64: remounted");
    assert_eq!(keeps.ids[1], keeps.ids[2], "u64 props again: kept");
    assert_eq!(keeps.removed, [keeps.ids[0]]);
    assert_eq!(w.children(), [keeps.ids[2]]);
}

/// A remount at a key changes the child's segment as a mount does: a
/// painting child in a plain one's place (another body type) paints the
/// frame it mounts, and a plain child in a painting one's place never
/// paints, its predecessor gone with its edges.
#[test]
fn a_remount_at_a_key_takes_the_new_child_s_segment() {
    #[derive(Default)]
    struct Swaps {
        st: Option<StateId<Items>>,
        ids: Vec<NodeId>,
    }
    impl Root for Swaps {
        fn attach(&mut self, st: StateId<Items>) {
            self.st = Some(st);
        }
    }
    impl Body for Swaps {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let st = self.st.expect("attached");
            let paints = *rd.local(&rd.state(st).tick) % 2 == 1;
            let id = cx.children(|kids| {
                if paints {
                    kids.child_with(0, painted(), 1_u64, || Item::new(st, 1 << PAINT))
                } else {
                    kids.child(0, 1_u64, || Other)
                }
            });
            self.ids.push(id.expect("a mount"));
        }
    }
    let mut w = Window::rooted(Swaps::default(), Vec::new());
    w.tick();
    let ids = w.root::<Swaps>().ids.clone();
    let (plain, item) = (ids[0], ids[1]);
    assert_ne!(plain, item, "another body type: remounted");
    assert!(!w.phases.nodes().contains(plain));
    assert_eq!(w.item(item).runs()[PAINT as usize], 1, "painted at mount");
    assert_eq!(w.item(item).seen.get(), 1, "its Paint read the props");
    assert!(w.phases.stored_segment(item).is_some(), "a segment");
    w.tick();
    let again = *w.root::<Swaps>().ids.last().expect("a child");
    assert!(!w.phases.nodes().contains(item));
    assert!(w.phases.stored_segment(again).is_none(), "no segment");
    assert_eq!(w.phases.check_edges(), Ok(()));
}

/// A removed child's subtree is reported children first.
#[test]
fn a_removed_subtree_is_reported_children_first() {
    let mut w = Window::new(vec![(0, 0, Does::GRAND)]);
    let child = w.list().ids[0];
    let grand = w.item(child).grand.expect("a grandchild");
    w.set_list(Vec::new());
    assert_eq!(w.list().removed, [grand, child]);
}

/// A changed child list runs the list's Measure and Place once; equal
/// rebinds and unequal ones, which change no list, run neither.
#[test]
fn only_a_changed_child_list_lays_the_parent_out() {
    let mut w = Window::new(entries(&[0, 1, 2]));
    let laid = |w: &Window| (w.list().measures.get(), w.list().places);
    let start = laid(&w);
    w.tick();
    w.set_list(vec![
        (0, 7, 1 << PAINT),
        (1, 1, 1 << PAINT),
        (2, 2, 1 << PAINT),
    ]);
    assert_eq!(laid(&w), start, "rebinds lay nothing out");
    for (keys, what) in [
        (&[0, 1, 2, 3][..], "a mount"),
        (&[0, 1, 3][..], "an unmount"),
        (&[3, 0, 1][..], "a move"),
    ] {
        let before = laid(&w);
        w.set_list(entries(keys));
        assert_eq!(laid(&w), (before.0 + 1, before.1 + 1), "{what}");
    }
}

/// A random walk over key lists: the children follow the list's order,
/// every key kept keeps its node, every key dropped loses it, a new key
/// gets a new node, and a frame builds the index at most once.
#[test]
fn random_lists_keep_their_children_by_key() {
    let mut rng = 0x5eed_u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut keys: Vec<u64> = Vec::new();
    let mut w = Window::new(Vec::new());
    for step in 0..2_000 {
        let mut now = keys.clone();
        let len = now.len() as u64;
        match next() % 6 {
            0 if len > 0 => {
                now.remove((next() % len) as usize);
            }
            1 | 2 => {
                let key = next() % 24;
                if !now.contains(&key) {
                    now.insert((next() % (len + 1)) as usize, key);
                }
            }
            3 if len > 1 => {
                let key = now.remove((next() % len) as usize);
                now.insert((next() % len) as usize, key);
            }
            4 => {
                for k in (1..now.len()).rev() {
                    now.swap(k, (next() % (k as u64 + 1)) as usize);
                }
            }
            _ => now.reverse(),
        }
        let old: Vec<(u64, NodeId)> = keys.iter().copied().zip(w.list().ids.clone()).collect();
        let builds = w.phases.index_builds();
        w.set_list(entries(&now));
        let ids = &w.list().ids;
        assert_eq!(&w.children(), ids, "step {step}: the table's order");
        assert!(w.phases.index_builds() <= builds + 1, "step {step}");
        for &(key, id) in &old {
            match now.iter().position(|&k| k == key) {
                Some(at) => assert_eq!(ids[at], id, "step {step}: key {key} kept"),
                None => assert!(!w.phases.nodes().contains(id), "step {step}: {key} went"),
            }
        }
        for (at, key) in now.iter().enumerate() {
            if !keys.contains(key) {
                let fresh = old.iter().all(|&(_, id)| id != ids[at]);
                assert!(fresh, "step {step}: key {key} is a new node");
            }
        }
        keys = now;
    }
}

/// A parent that binds `AlwaysRebuild` props, or plain ones.
#[derive(Default)]
struct Binds {
    st: Option<StateId<Items>>,
    always: bool,
    child: Option<NodeId>,
}

/// It reads its props, a `P`, in Paint and counts its Paints.
struct Counts<P> {
    paints: u32,
    props: PhantomData<fn() -> P>,
}

impl<P> Counts<P> {
    const fn new() -> Self {
        Self {
            paints: 0,
            props: PhantomData,
        }
    }
}

impl Root for Binds {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Binds {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let _ = rd.local(&rd.state(self.st.expect("attached")).tick);
        let always = self.always;
        self.child = cx.children(|kids| {
            if always {
                kids.child_with(
                    0,
                    painted(),
                    AlwaysRebuild(7_u64),
                    Counts::<AlwaysRebuild<u64>>::new,
                )
                .ok()
            } else {
                kids.child_with(0, painted(), 7_u64, Counts::<u64>::new)
                    .ok()
            }
        });
    }
}

impl<P: 'static> Body for Counts<P> {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let _ = rd.props::<P>();
    }
}

/// `AlwaysRebuild` props are never equal: each re-run of the parent
/// re-runs the lanes that read them. The control: the same parent with
/// plain props that are equal skips the child.
#[test]
fn always_rebuild_props_rerun_every_time() {
    for always in [true, false] {
        let binds = Binds {
            always,
            ..Binds::default()
        };
        let mut w = Window::rooted(binds, Vec::new());
        let child = w.root::<Binds>().child.expect("a child");
        let paints = |w: &Window| {
            let phases = &w.phases;
            phases
                .body::<Counts<AlwaysRebuild<u64>>>(child)
                .map(|c| c.paints)
                .or_else(|| phases.body::<Counts<u64>>(child).map(|c| c.paints))
                .expect("a counter")
        };
        for ticks in 1..4 {
            let step = w.tick();
            assert_eq!(
                (step.compares(), step.skips()),
                (1, u64::from(!always)),
                "always: {always}"
            );
            let want = if always { 1 + ticks } else { 1 };
            assert_eq!(paints(&w), want, "always: {always}");
        }
    }
}

/// An action rides in props: equal while its reducer, state and message
/// are, so a parent's re-run skips the child; a new message rebinds it.
#[test]
fn an_action_in_props_compares() {
    fn add(cx: &mut ActionCx<'_>, st: StateId<Items>, by: u64, (): ()) {
        cx.update(st, |items, marks| items.own.edit(marks, |own| *own += by));
    }
    #[derive(Default)]
    struct Button {
        st: Option<StateId<Items>>,
        child: Option<NodeId>,
    }
    impl Root for Button {
        fn attach(&mut self, st: StateId<Items>) {
            self.st = Some(st);
        }
    }
    impl Body for Button {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let st = self.st.expect("attached");
            let by = *rd.local(&rd.state(st).tick) / 2;
            let click = Action::new(st, by, add);
            self.child = cx.children(|kids| kids.child_with(0, painted(), click, || Pressed).ok());
        }
    }
    struct Pressed;
    impl Body for Pressed {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            let _ = rd.props::<Action<Items, u64>>();
        }
    }
    let mut w = Window::rooted(Button::default(), Vec::new());
    let step = w.tick();
    assert_eq!((step.compares(), step.skips(), step.lane(PAINT)), (1, 1, 0));
    let step = w.tick();
    assert_eq!((step.compares(), step.skips(), step.lane(PAINT)), (1, 0, 1));
    let child = w.root::<Button>().child.expect("a child");
    assert_eq!(w.children(), [child]);
    let st = w.st;
    let mut lease = w.phases.lease();
    lease.fire(&Action::new(st, 1, add), ());
    lease.fire(&Action::new(st, 1, add), ());
    assert_eq!(*lease.state(st).unwrap().own.get(&lease), 2);
}

/// A node no reconcile made has no props.
#[test]
#[should_panic(expected = "which a reconcile did not make")]
fn props_of_a_plain_node_panic() {
    struct Plain;
    impl Body for Plain {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            let _ = rd.props::<u64>();
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Plain);
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
}

/// Props read as another type panic, naming it.
#[test]
#[should_panic(expected = "as u32, which they are not")]
fn props_of_another_type_panic() {
    struct Wrong;
    impl Body for Wrong {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            cx.children(|kids| {
                kids.child_with(0, painted(), 3_u64, || Reads32).ok();
            });
        }
    }
    struct Reads32;
    impl Body for Reads32 {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            let _ = rd.props::<u32>();
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Wrong);
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
}

/// `body` and `body_mut` see through a reconcile's child to its body.
#[test]
fn bodies_are_seen_through() {
    let mut w = Window::new(entries(&[0]));
    let child = w.list().ids[0];
    assert!(w.phases.body::<Item>(child).is_some());
    let mut lease = w.phases.lease();
    lease.body_mut::<Item>(child).expect("seen through").does = 0;
    assert_eq!(lease.body::<Item>(child).unwrap().does, 0);
    assert!(lease.body::<List>(child).is_none(), "not another type");
}

/// A reconcile's child answers the cursor query with its own body's
/// answer, at the same size and point, and with its props; a plain
/// node's query has none.
#[test]
fn the_cursor_is_seen_through() {
    struct Edge;
    impl Body for Edge {
        fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
            let near = cx.local().x >= cx.size().width - 4.0;
            near.then(|| cx.props::<CursorIcon>().copied())?
        }
    }
    let bound = super::Bound {
        body: Edge,
        props: CursorIcon::ColResize,
        mask: Cell::new(0),
    };
    let size = Size::new(100.0, 20.0);
    let at = |x| CursorCx::new(size, Point::new(x, 5.0));
    assert_eq!(bound.cursor(&at(98.0)), Some(CursorIcon::ColResize));
    assert_eq!(bound.cursor(&at(10.0)), None);
    assert_eq!(Edge.cursor(&at(98.0)), None, "a plain node has no props");
    assert_eq!(bound.mask.get(), 0, "the read joins no lane");
}

/// A cursor query that reads its props as a `u32`, bound to a `u64`.
fn reads_u32_of_u64() -> Option<CursorIcon> {
    struct Reads32;
    impl Body for Reads32 {
        fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
            cx.props::<u32>().map(|_| CursorIcon::Pointer)
        }
    }
    let bound = super::Bound {
        body: Reads32,
        props: 3_u64,
        mask: Cell::new(0),
    };
    bound.cursor(&CursorCx::new(Size::new(1.0, 1.0), Point::new(0.0, 0.0)))
}

/// Props read as another type in the cursor query stop a debug build,
/// naming the type.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "as u32, which they are not")]
fn cursor_props_of_another_type_panic() {
    reads_u32_of_u64();
}

/// A release build reads props of another type as `None`: the query
/// answers as for a node with no props, and the input goes on.
#[cfg(not(debug_assertions))]
#[test]
fn cursor_props_of_another_type_are_none_in_release() {
    assert_eq!(reads_u32_of_u64(), None);
}

/// A key named twice mounts a new child the second time, before an index
/// build or after one, and the next reconcile keeps both, in order.
#[test]
fn a_key_named_twice_is_two_children() {
    // Before an index build: the second 0 is a lookup that finds nothing.
    let mut w = Window::new(entries(&[0, 1, 2]));
    let ids = w.list().ids.clone();
    w.set_list(entries(&[0, 0, 1, 2]));
    let twice = w.list().ids.clone();
    assert_eq!(twice[0], ids[0]);
    assert!(!ids.contains(&twice[1]), "a new child");
    assert_eq!(twice[2..], ids[1..]);
    assert_eq!(w.children(), twice);
    let builds = w.phases.index_builds();
    w.set_list(entries(&[0, 0, 1, 2]));
    assert_eq!(w.list().ids, twice, "both kept, in order");
    assert_eq!(w.phases.index_builds(), builds, "on the cursor");
    // After one: 0, named at the cursor while the index holds it, is not
    // given out again.
    let mut w = Window::new(entries(&[0, 1, 2]));
    let ids = w.list().ids.clone();
    let builds = w.phases.index_builds();
    w.set_list(entries(&[2, 0, 0, 1]));
    assert_eq!(w.phases.index_builds(), builds + 1);
    let now = w.list().ids.clone();
    assert_eq!([now[0], now[1], now[3]], [ids[2], ids[0], ids[1]]);
    assert!(!ids.contains(&now[2]), "a new child");
    assert_eq!(w.children(), now);
}

/// A stale index entry is not given out: after the index is built, key
/// 1's child changes body type, so it is unmounted and the new child
/// takes its slot (whose stamp a mount clears); the second 1 looks the
/// key up and finds the old id, which is no longer the slot's child, so
/// it mounts a third.
#[test]
fn a_stale_entry_in_a_reused_slot_is_not_given_out() {
    let mut w = Window::new(entries(&[0, 1, 2, 3]));
    let ids = w.list().ids.clone();
    let mut list = entries(&[3, 0, 1, 1, 2]);
    list[2].2 |= Does::OTHER;
    w.set_list(list);
    let now = w.list().ids.clone();
    assert_eq!([now[0], now[1], now[4]], [ids[3], ids[0], ids[2]]);
    assert_eq!(now[2].index(), ids[1].index(), "the slot is reused");
    assert!(!ids.contains(&now[2]) && !ids.contains(&now[3]));
    assert_eq!(w.children(), now);
}

/// Past half the stamps' range, an outermost reconcile starts them again,
/// cleared: a child named that many builds ago is not taken for one named
/// now. Its control is the stamp itself: without the clear, the old stamp
/// equals the new.
#[test]
fn the_stamps_start_again_cleared() {
    let mut w = Window::new(entries(&[0, 1, 2, 3]));
    let ids = w.list().ids.clone();
    let keyed = &mut w.phases.tree.keyed;
    keyed.stamp = u32::MAX;
    keyed.slots[ids[2].index() as usize].named = 1;
    w.set_list(entries(&[3, 2, 0, 1]));
    assert_eq!(w.phases.tree.keyed.stamp, 1);
    assert_eq!(
        w.list().ids,
        [ids[3], ids[2], ids[0], ids[1]],
        "every child kept"
    );
}

/// A node a reconcile did not mount has no key, even in a slot a keyed
/// child left: the index does not take it for that key's child, which is
/// kept, and the reconcile, which owns the parent's children, unmounts it.
#[test]
fn a_plain_child_in_a_keyed_childs_slot_has_no_key() {
    let mut w = Window::new(entries(&[0, 3, 1, 1, 2]));
    let ids = w.list().ids.clone();
    w.set_list(entries(&[0, 3, 1, 2]));
    assert!(!w.phases.nodes().contains(ids[3]), "the second 1 went");
    let root = w.phases.root();
    let plain = w
        .phases
        .lease()
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(0)), ())
        .expect("a mount");
    assert_eq!(plain.index(), ids[3].index(), "the slot the second 1 left");
    w.set_list(entries(&[2, 1, 0, 3]));
    assert_eq!(w.list().ids, [ids[4], ids[2], ids[0], ids[1]]);
    assert!(!w.phases.nodes().contains(plain));
}

/// The root of [`renames_from_below`]: it names a [`Holds`] (key 0) and a
/// [`Reads`] (key 1, props 0).
struct Top {
    root: Option<NodeId>,
}

impl Body for Top {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let root = self.root.expect("told its id");
        cx.children(|kids| {
            kids.child(0, (), || Holds { root }).ok();
            kids.child(1, 0_u64, Reads::default).ok();
        });
    }
}

/// It keeps a [`Renames`], below the root's list.
struct Holds {
    root: NodeId,
}

impl Body for Holds {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let root = self.root;
        cx.children(|kids| kids.child(0, (), || Renames { root }).ok());
    }
}

/// Its Build reads its props.
#[derive(Default)]
struct Reads {
    builds: u32,
    seen: u64,
}

impl Body for Reads {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {
        self.builds += 1;
        self.seen = *rd.props::<u64>();
    }
}

/// From below the root's list, it names the list again through
/// `children_of`, the [`Reads`] with props 1.
struct Renames {
    root: NodeId,
}

impl Body for Renames {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let root = self.root;
        cx.children_of(
            root,
            |_| {},
            |kids| {
                kids.child(0, (), || Holds { root }).ok();
                kids.child(1, 1_u64, Reads::default).ok();
            },
        );
    }
}

/// A Build below a list rebinds the list's child, which built this frame:
/// the rebind stands, the child's Build waits for the next frame, counted,
/// and the rest of the list is kept.
fn renames_from_below(strict: bool) {
    let config = Config {
        strict_phase_writes: strict,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, Top { root: None });
    let root = phases.root();
    phases.lease().body_mut::<Top>(root).expect("the root").root = Some(root);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let first = phases.frame(false, &mut delta);
    delta.reset();
    let kids: Vec<NodeId> = phases
        .nodes()
        .children(root)
        .expect("the root")
        .iter()
        .collect();
    assert_eq!(kids.len(), 2);
    assert!(phases.body::<Holds>(kids[0]).is_some(), "kept, equal");
    let reads = |phases: &Phases| {
        let reads = phases.body::<Reads>(kids[1]).expect("kept");
        (reads.builds, reads.seen)
    };
    assert_eq!((first.deferred, reads(&phases)), (1, (1, 0)), "it waits");
    let second = phases.frame(false, &mut delta);
    assert_eq!((second.deferred, reads(&phases)), (0, (2, 1)), "then runs");
}

#[test]
fn a_rebind_from_below_defers_a_built_childs_build() {
    renames_from_below(false);
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "was marked again after it built in this round")
)]
fn a_rebind_from_below_stops_a_strict_debug_build() {
    renames_from_below(true);
}

/// A Build that names its own node in its parent's list panics: its body
/// is out of the tree, so it could only be remounted. (The node it would
/// mount instead names nothing, so without the panic the frame ends.)
#[test]
#[should_panic(expected = "cannot name its own node")]
fn a_build_naming_itself_panics() {
    struct Lists;
    impl Body for Lists {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            cx.children(|kids| kids.child(0, (), || NamesItself(true)).ok());
        }
    }
    /// While `.0`, its Build names itself in its parent's list.
    struct NamesItself(bool);
    impl Body for NamesItself {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if !self.0 {
                return;
            }
            let parent = cx.nodes().node(cx.node).and_then(NodeRef::parent);
            cx.children_of(
                parent.expect("a parent"),
                |_| {},
                |kids| kids.child(0, (), || NamesItself(false)).ok(),
            );
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Lists);
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
}

/// A node a [`Nests`] root names, and the children it names nested in it.
#[derive(Clone)]
struct Spec {
    key: u64,
    /// Its props: an [`Item`]'s, read in the lanes `does` names.
    props: u64,
    does: u16,
    kids: Vec<Self>,
}

/// Key `key` (props equal to it, read by no lane) with `kids` nested.
fn spec(key: u64, kids: Vec<Spec>) -> Spec {
    Spec {
        key,
        props: key,
        does: 0,
        kids,
    }
}

/// Childless specs keyed `keys`.
fn leaves(keys: &[u64]) -> Vec<Spec> {
    keys.iter().map(|&key| spec(key, Vec::new())).collect()
}

/// A root whose Build names a whole subtree in one depth-first pass: each
/// node, then its children in a reconcile nested in its parent's
/// ([`Kids::nest`]), as a declarative builder does. A node that does
/// [`Does::GRAND`] is a component: its own Build names its children, so
/// none is nested in it.
#[derive(Default)]
struct Nests {
    st: Option<StateId<Items>>,
    spec: Vec<Spec>,
    /// The nodes the last Build named, depth first.
    ids: Vec<NodeId>,
    /// What its reconciles unmounted, in order.
    removed: Vec<NodeId>,
}

impl Nests {
    fn new(spec: Vec<Spec>) -> Self {
        Self {
            spec,
            ..Self::default()
        }
    }
}

impl Root for Nests {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

/// Name `specs` and, nested, each one's children; push each id.
fn name_nested(kids: &mut Kids<'_>, st: StateId<Items>, specs: &[Spec], ids: &mut Vec<NodeId>) {
    for spec in specs {
        let does = spec.does;
        let id = kids
            .child_with(spec.key, painted(), spec.props, || Item::new(st, does))
            .expect("a mount");
        ids.push(id);
        if does & Does::GRAND == 0 {
            name_nested(&mut kids.nest(id), st, &spec.kids, ids);
        }
    }
}

impl Body for Nests {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let _ = rd.local(&rd.state(st).tick);
        let Self {
            spec, ids, removed, ..
        } = self;
        ids.clear();
        cx.children_with(
            |gone| removed.push(gone.id),
            |kids| name_nested(kids, st, spec, ids),
        );
    }
}

impl Window {
    /// Change the root's body with `change`, re-run its Build, and run a
    /// frame.
    fn rebuild<R: Root>(&mut self, change: impl FnOnce(&mut R)) -> Visits {
        let mut lease = self.phases.lease();
        let root = lease.root();
        change(lease.body_mut::<R>(root).expect("the root"));
        lease.dirty(root, LaneBits::from_bits(1 << BUILD));
        self.frame()
    }

    fn nests(&self) -> &Nests {
        self.root()
    }

    /// Give a [`Nests`] root `spec`, and run a frame.
    fn set_spec(&mut self, spec: Vec<Spec>) -> Visits {
        self.rebuild(|nests: &mut Nests| nests.spec = spec)
    }

    /// `node`'s children, in table order.
    fn children_of(&self, node: NodeId) -> Vec<NodeId> {
        let children = self.phases.nodes().children(node).expect("mounted");
        children.iter().collect()
    }
}

/// Two levels index in one Build. The root's reconcile builds its index
/// (4 is a lookup), a child's nested reconcile builds its own (13), and
/// the root's then looks 5 up in its index again: every node at both
/// levels is kept, and a second child's nested reconcile reuses its
/// depth's index. A map shared by the depths would have lost the root's
/// entries to the child's build, and mounted a new 5.
#[test]
fn nested_reconciles_index_at_once_and_keep_every_node() {
    let mut w = Window::rooted(
        Nests::new(vec![
            spec(1, leaves(&[11, 12, 13])),
            spec(2, leaves(&[21, 22, 23])),
            spec(3, Vec::new()),
            spec(4, Vec::new()),
            spec(5, Vec::new()),
        ]),
        Vec::new(),
    );
    let old = w.nests().ids.clone();
    let by_key = |keys: &[u64]| -> Vec<NodeId> {
        let order = [1, 11, 12, 13, 2, 21, 22, 23, 3, 4, 5];
        keys.iter()
            .map(|key| old[order.iter().position(|k| k == key).expect("a key")])
            .collect()
    };
    let builds = w.phases.index_builds();
    w.set_spec(vec![
        spec(4, Vec::new()),
        spec(1, leaves(&[13, 11, 12])),
        spec(5, Vec::new()),
        spec(2, leaves(&[23, 21, 22])),
        spec(3, Vec::new()),
    ]);
    assert_eq!(
        w.phases.index_builds(),
        builds + 3,
        "the root's, then 1's and 2's"
    );
    assert_eq!(
        w.nests().ids,
        by_key(&[4, 1, 13, 11, 12, 5, 2, 23, 21, 22, 3]),
        "every node kept"
    );
    assert!(w.nests().removed.is_empty());
    let root = w.phases.root();
    assert_eq!(w.children_of(root), by_key(&[4, 1, 5, 2, 3]));
    assert_eq!(w.children_of(by_key(&[1])[0]), by_key(&[13, 11, 12]));
    assert_eq!(w.children_of(by_key(&[2])[0]), by_key(&[23, 21, 22]));
}

/// The scenario of the stamp tests: 4 is looked up (the root's index
/// build), 1 is named at the cursor (stamped), 1's nested reconcile builds
/// its own index, and 1 is named again after 2. Returns the old ids and
/// the new.
fn named_again_after_a_nested_build(w: &mut Window) -> (Vec<NodeId>, Vec<NodeId>) {
    let old = w.nests().ids.clone();
    w.set_spec(vec![
        spec(4, Vec::new()),
        spec(1, leaves(&[13, 11, 12])),
        spec(2, Vec::new()),
        spec(1, Vec::new()),
    ]);
    (old, w.nests().ids.clone())
}

/// The window of [`named_again_after_a_nested_build`]: 1 (with 11, 12
/// and 13), 2, 3 and 4.
fn stamps_window() -> Window {
    Window::rooted(
        Nests::new(vec![
            spec(1, leaves(&[11, 12, 13])),
            spec(2, Vec::new()),
            spec(3, Vec::new()),
            spec(4, Vec::new()),
        ]),
        Vec::new(),
    )
}

/// Each live reconcile has its own stamp: 1's nested index build does not
/// un-name 1, which the root's reconcile named, so the second 1 mounts a
/// new child, as a key named twice does.
#[test]
fn a_nested_index_build_keeps_the_outer_names() {
    let mut w = stamps_window();
    let (old, now) = named_again_after_a_nested_build(&mut w);
    // Old, depth first: 1, 11, 12, 13, 2, 3, 4.
    assert_eq!(now[..6], [old[6], old[0], old[3], old[1], old[2], old[4]]);
    assert!(!old.contains(&now[6]), "a new child");
    assert_eq!(w.nests().removed, [old[5]], "3 went");
}

/// The planted shared stamp (`ReconcileMutant::SharedStamp`): 1's nested
/// index build moves the stamp 1 was named with, so the root's index gives
/// 1 out again, and the second 1 takes the first's node.
#[cfg(feature = "mutants")]
#[test]
fn a_shared_stamp_gives_a_named_child_out_again() {
    let mut w = stamps_window();
    w.phases.plant_reconcile(ReconcileMutant::SharedStamp);
    let (old, now) = named_again_after_a_nested_build(&mut w);
    assert_eq!(now[1], old[0]);
    assert_eq!(now[6], old[0], "1 given out twice");
}

/// The stamps start again only when an outermost reconcile starts, never
/// while one is live: with the counter at its last but one, the root's
/// reconcile starts it again (cleared, so 4's old mark of 1 is not taken
/// for the root's 1), and 1's nested index build, past what was the end,
/// leaves the root's names alone.
#[test]
fn the_stamps_start_again_with_no_reconcile_live() {
    let mut w = stamps_window();
    let four = w.nests().ids[6];
    let keyed = &mut w.phases.tree.keyed;
    keyed.stamp = u32::MAX - 1;
    keyed.slots[four.index() as usize].named = 1;
    let (old, now) = named_again_after_a_nested_build(&mut w);
    assert_eq!(now[..6], [old[6], old[0], old[3], old[1], old[2], old[4]]);
    assert!(!old.contains(&now[6]), "a new child");
    assert_eq!(w.phases.tree.keyed.stamp, 2, "the root's 1, then 1's 2");
}

/// A reconcile nests only in the child it named last.
#[test]
#[should_panic(expected = "nests only in the child it named last")]
fn nesting_in_another_child_panics() {
    struct Wrong;
    impl Body for Wrong {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            cx.children(|kids| {
                let first = kids.child(0, (), || Other).expect("a mount");
                kids.child(1, (), || Other).expect("a mount");
                drop(kids.nest(first));
            });
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Wrong);
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
}

/// A reconcile nests once in a child: a second would unmount what the
/// first named.
#[test]
#[should_panic(expected = "nests only in the child it named last, once")]
fn nesting_twice_in_one_child_panics() {
    struct Twice;
    impl Body for Twice {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            cx.children(|kids| {
                let child = kids.child(0, (), || Other).expect("a mount");
                kids.nest(child).child(0, (), || Other).expect("a mount");
                drop(kids.nest(child));
            });
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Twice);
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
}

/// A component: its Build names one child and, nested in it, the keys of
/// its props, and with `.0` set it panics after the first key, which a
/// reorder makes a lookup (an index build at depth 1).
struct Panicky;

impl Body for Panicky {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let (panics, keys) = *rd.props::<(bool, [u64; 3])>();
        cx.children(|kids| {
            let child = kids.child(0, (), || Other).expect("a mount");
            let mut nested = kids.nest(child);
            for (n, &key) in keys.iter().enumerate() {
                nested.child(key, (), || Other).expect("a mount");
                assert!(!(panics && n == 0), "a planted panic in a nested reconcile");
            }
        });
    }
}

/// A component whose Build names one child and, nested in it, `keys`.
struct Nester {
    keys: Vec<u64>,
    /// The nested children it named last.
    ids: Vec<NodeId>,
}

impl Body for Nester {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Self { keys, ids } = self;
        ids.clear();
        cx.children(|kids| {
            let child = kids.child(0, (), || Other).expect("a mount");
            let mut nested = kids.nest(child);
            for &key in keys.iter() {
                ids.push(nested.child(key, (), || Other).expect("a mount"));
            }
        });
    }
}

/// The root of the unwind test: a [`Panicky`] (key 0, with `panicky` for
/// props) and a [`Nester`] (key 1).
struct Holder {
    st: Option<StateId<Items>>,
    panicky: (bool, [u64; 3]),
}

impl Root for Holder {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Holder {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let _ = rd.local(&rd.state(self.st.expect("attached")).tick);
        let panicky = self.panicky;
        cx.children(|kids| {
            kids.child(0, panicky, || Panicky).expect("a mount");
            let make = || Nester {
                keys: vec![10, 11, 12],
                ids: Vec::new(),
            };
            kids.child(1, (), make).expect("a mount");
        });
    }
}

/// A panic that unwinds through nested reconciles ends none of them: the
/// children the nested one had not named yet stay mounted. The index it
/// built stays in its depth's map, stale, and the next index build there,
/// another component's over another node, clears it before any lookup:
/// key 1, which the stale map holds for the panicked component's node, is
/// a new child under the other node.
#[test]
fn an_unwinding_reconcile_unmounts_nothing_and_its_stale_index_is_cleared() {
    let mut w = Window::rooted(
        Holder {
            st: None,
            panicky: (false, [1, 2, 3]),
        },
        Vec::new(),
    );
    let root = w.phases.root();
    let [panicky, nester] = w.children_of(root)[..] else {
        panic!("two children")
    };
    let inner = w.children_of(panicky)[0];
    let old = w.children_of(inner);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.rebuild(|holder: &mut Holder| holder.panicky = (true, [3, 1, 2]));
    }));
    assert!(caught.is_err(), "the planted panic");
    assert_eq!(
        w.children_of(inner),
        [old[2], old[0], old[1]],
        "3 moved by its lookup; 1 and 2, not named, stay"
    );
    assert!(!w.phases.tree.keyed.pool[1].is_empty(), "the stale index");
    let mut lease = w.phases.lease();
    let body = lease.body_mut::<Nester>(nester).expect("the nester");
    let before = body.ids.clone();
    body.keys = vec![12, 1, 10, 11];
    lease.dirty(nester, LaneBits::from_bits(1 << BUILD));
    w.frame();
    let ids = &w.phases.body::<Nester>(nester).expect("the nester").ids;
    assert_eq!([ids[0], ids[2], ids[3]], [before[2], before[0], before[1]]);
    assert!(
        !before.contains(&ids[1]) && !old.contains(&ids[1]),
        "a new 1"
    );
    assert_eq!(w.children_of(inner), [old[2], old[0], old[1]], "untouched");
}

/// A nested reconcile unmounts the children it did not name when it ends,
/// reported to the outermost reconcile's `removed`, children first: 13,
/// then 11's subtree (111, then 11), which the walk moved behind.
#[test]
fn a_nested_reconcile_unmounts_and_reports_what_it_did_not_name() {
    let mut w = Window::rooted(
        Nests::new(vec![spec(
            1,
            vec![
                spec(11, leaves(&[111])),
                spec(12, Vec::new()),
                spec(13, Vec::new()),
            ],
        )]),
        Vec::new(),
    );
    let old = w.nests().ids.clone();
    // Depth first: 1, 11, 111, 12, 13.
    w.set_spec(vec![spec(1, leaves(&[12]))]);
    assert_eq!(w.nests().ids, [old[0], old[3]]);
    assert_eq!(w.nests().removed, [old[4], old[2], old[1]]);
    for gone in [old[1], old[2], old[4]] {
        assert!(!w.phases.nodes().contains(gone));
    }
    assert_eq!(w.children_of(old[0]), [old[3]]);
}

/// A root that keeps its reconcile as a value ([`BuildCx::kids`]) and
/// names keys 0 to `n - 1`, and `inner`'s keys nested in key 0.
struct Owns {
    st: Option<StateId<Items>>,
    n: u64,
    inner: Vec<u64>,
}

impl Root for Owns {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Owns {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let mut kids = cx.kids();
        for key in 0..self.n {
            let child = kids.child(key, (), || Other).expect("a mount");
            if key == 0 {
                let mut nested = kids.nest(child);
                for &key in &self.inner {
                    nested.child(key, (), || Other).expect("a mount");
                }
            }
        }
    }
}

/// A reconcile kept as a value ends when it is dropped: the children it
/// did not name are unmounted. One nested in it keeps its children by key
/// (an index build) and unmounts its rest too.
#[test]
fn a_reconcile_kept_as_a_value_unmounts_the_rest_when_dropped() {
    let mut w = Window::rooted(
        Owns {
            st: None,
            n: 3,
            inner: vec![1, 2, 3],
        },
        Vec::new(),
    );
    let root = w.phases.root();
    let old = w.children_of(root);
    let inner = w.children_of(old[0]);
    assert_eq!((old.len(), inner.len()), (3, 3));
    let builds = w.phases.index_builds();
    w.rebuild(|owns: &mut Owns| owns.inner = vec![3, 1, 2]);
    assert_eq!(w.phases.index_builds(), builds + 1);
    assert_eq!(w.children_of(old[0]), [inner[2], inner[0], inner[1]]);
    w.rebuild(|owns: &mut Owns| {
        owns.n = 1;
        owns.inner = vec![3];
    });
    assert_eq!(w.children_of(root), [old[0]]);
    assert_eq!(w.children_of(old[0]), [inner[2]]);
    for gone in [old[1], old[2], inner[0], inner[1]] {
        assert!(!w.phases.nodes().contains(gone));
    }
}

/// A third depth indexes as the first two do: its map, the pool's first
/// (the window's first index build is there), is made on the way, and the
/// nodes are kept.
#[test]
fn a_third_depth_indexes_too() {
    let deep = |keys: &[u64]| vec![spec(1, vec![spec(11, leaves(keys))])];
    let mut w = Window::rooted(Nests::new(deep(&[111, 112, 113])), Vec::new());
    let old = w.nests().ids.clone();
    assert!(w.phases.tree.keyed.pool.is_empty(), "no index built yet");
    w.set_spec(deep(&[113, 111, 112]));
    assert_eq!(w.phases.tree.keyed.pool.len(), 3);
    assert_eq!(w.phases.index_builds(), 1);
    assert_eq!(w.nests().ids, [old[0], old[1], old[4], old[2], old[3]]);
    assert!(w.nests().removed.is_empty());
}

/// A root that names an [`Item`] and, nested in it, a child whose parent
/// data and flags follow the root's fields, and whose reserve follows its
/// props (`glyphs`), applied by the reconcile after each rebind.
struct Verbs {
    st: Option<StateId<Items>>,
    data: ParentData,
    flags: NodeFlags,
    glyphs: u32,
    /// The item and its child.
    ids: Option<(NodeId, NodeId)>,
}

impl Root for Verbs {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Verbs {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let _ = rd.local(&rd.state(st).tick);
        let (data, flags, glyphs) = (self.data, self.flags, self.glyphs);
        self.ids = cx.children(|kids| {
            let item = kids.child(0, 0_u64, || Item::new(st, 0)).expect("a mount");
            let mut nested = kids.nest(item);
            let child = nested.child(0, glyphs, || Other).expect("a mount");
            nested.set_parent_data(child, data).expect("mounted");
            nested.set_flags(child, flags).expect("mounted");
            let reserve = RecordReserve::NONE.glyph_run(glyphs);
            nested.set_reserve(child, reserve).expect("mounted");
            Some((item, child))
        });
    }
}

/// The verbs a nested reconcile offers for the child it named: new parent
/// data runs the parent's Measure and Place, and equal data runs nothing;
/// a hit flag that comes or goes is a restructure, equal flags are not;
/// the reserve follows the child's props, re-applied after an unequal
/// rebind.
#[test]
fn a_nested_reconcile_sets_data_flags_and_reserve() {
    let mut w = Window::rooted(
        Verbs {
            st: None,
            data: ParentData::NONE,
            flags: NodeFlags::NONE,
            glyphs: 4,
            ids: None,
        },
        Vec::new(),
    );
    let (item, child) = w.root::<Verbs>().ids.expect("named");
    let reserve = |w: &Window| w.phases.nodes().node(child).expect("mounted").reserve();
    let flags = |w: &Window| w.phases.nodes().node(child).expect("mounted").flags();
    assert_eq!(reserve(&w), RecordReserve::NONE.glyph_run(4));
    // Data.
    let runs = w.item(item).runs();
    w.rebuild(|verbs: &mut Verbs| verbs.data = ParentData::flex(2));
    assert_eq!(
        w.phases.tree.entries[child.index() as usize].data,
        ParentData::flex(2)
    );
    assert_eq!(ran(w.item(item).runs(), runs), [MEASURE, PLACE]);
    let runs = w.item(item).runs();
    w.tick();
    assert_eq!(w.item(item).runs(), runs, "equal data runs nothing");
    // Flags.
    let restructures = w.phases.tree.restructures;
    w.rebuild(|verbs: &mut Verbs| verbs.flags = NodeFlags::POINTER);
    assert_eq!(flags(&w), NodeFlags::POINTER);
    assert_eq!(w.phases.tree.restructures, restructures + 1);
    w.tick();
    assert_eq!(w.phases.tree.restructures, restructures + 1, "equal flags");
    w.rebuild(|verbs: &mut Verbs| verbs.flags = NodeFlags::NONE);
    assert_eq!(w.phases.tree.restructures, restructures + 2);
    // Reserve: an unequal rebind, re-applied.
    w.rebuild(|verbs: &mut Verbs| verbs.glyphs = 9);
    assert_eq!(w.root::<Verbs>().ids, Some((item, child)), "kept");
    assert_eq!(reserve(&w), RecordReserve::NONE.glyph_run(9));
}

/// A root that names the list's children through [`Kids::child_named`],
/// then nests one child in the last, and keeps each answer.
#[derive(Default)]
struct Names {
    st: Option<StateId<Items>>,
    /// The outer reconcile's answers, in order.
    outer: Vec<Named>,
    /// The nested one's.
    nested: Vec<Named>,
}

impl Root for Names {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Names {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let items = rd.state(st);
        let _ = rd.local(&items.tick);
        let list = rd.local(&items.list);
        let Self { outer, nested, .. } = self;
        outer.clear();
        nested.clear();
        let spec = MountSpec::new(NodeKind::new(0));
        cx.children(|kids| {
            let mut newest = None;
            for &(key, props, does) in list {
                let named = if does & Does::OTHER != 0 {
                    kids.child_named(key, spec, props, ParentData::NONE, || Other)
                } else {
                    kids.child_named(key, spec, props, ParentData::NONE, || Item::new(st, does))
                };
                let (id, named) = named.expect("a mount");
                newest = Some(id);
                outer.push(named);
            }
            if let Some(newest) = newest {
                let mut inner = kids.nest(newest);
                let (_, named) = inner
                    .child_named(0, spec, (), ParentData::NONE, || Other)
                    .expect("a mount");
                nested.push(named);
            }
        });
    }
}

/// `Kids::child_named`, for a builder whose flags follow its props: a new
/// key is mounted, equal props keep the child, unequal props rebind it,
/// and another body type mounts a new one; a nested reconcile answers for
/// its own children.
#[test]
fn named_says_how_each_child_was_named() {
    use Named::{Kept, Mounted, Rebound};
    let mut w = Window::rooted(Names::default(), entries(&[1, 2]));
    let names = |w: &Window| {
        let names = w.root::<Names>();
        (names.outer.clone(), names.nested.clone())
    };
    assert_eq!(names(&w), (vec![Mounted, Mounted], vec![Mounted]));
    w.tick();
    assert_eq!(names(&w), (vec![Kept, Kept], vec![Kept]));
    w.set_list(vec![(1, 1, 1 << PAINT), (2, 7, 1 << PAINT)]);
    assert_eq!(names(&w), (vec![Kept, Rebound], vec![Kept]));
    w.set_list(vec![(1, 1, Does::OTHER), (2, 7, 1 << PAINT)]);
    assert_eq!(names(&w), (vec![Mounted, Kept], vec![Kept]));
}

/// A root that names an [`Item`] and, nested in it, a child through
/// [`Kids::child_named`] with the root's parent data and props, and keeps
/// each answer; with `refuse`, a second child too, whose mount the node
/// table refuses (too many rows).
struct NamedData {
    st: Option<StateId<Items>>,
    data: ParentData,
    props: u64,
    refuse: bool,
    /// The item and its child.
    ids: Option<(NodeId, NodeId)>,
    named: Vec<Named>,
    /// The refused child's error.
    refusal: Option<NodeError>,
}

impl Root for NamedData {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for NamedData {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let _ = rd.local(&rd.state(st).tick);
        let (data, props, refuse) = (self.data, self.props, self.refuse);
        let spec = MountSpec::new(NodeKind::new(0));
        let Self { named, refusal, .. } = self;
        self.ids = cx.children(|kids| {
            let item = kids.child(0, 0_u64, || Item::new(st, 0)).expect("a mount");
            let mut nested = kids.nest(item);
            let (child, how) = nested
                .child_named(0, spec, props, data, || Other)
                .expect("a mount");
            named.push(how);
            if refuse {
                let rows = MountSpec { rows: 65, ..spec };
                *refusal = nested
                    .child_named(1, rows, (), ParentData::flex(5), || Other)
                    .err();
            }
            Some((item, child))
        });
    }
}

/// `Kids::child_named` gives the child its parent data in the naming call
/// (F-369), by `set_parent_data`'s rule whether the child was mounted,
/// kept or rebound: data that differs runs the parent's Measure and Place
/// and is no restructure; equal data runs nothing. A refused mount writes
/// no data and marks nothing.
#[test]
fn named_gives_the_parent_data_in_the_naming_call() {
    use Named::{Kept, Mounted, Rebound};
    let mut w = Window::rooted(
        NamedData {
            st: None,
            data: ParentData::flex(1),
            props: 0,
            refuse: false,
            ids: None,
            named: Vec::new(),
            refusal: None,
        },
        Vec::new(),
    );
    let (item, child) = w.root::<NamedData>().ids.expect("named");
    let data = |w: &Window| w.phases.tree.entries[child.index() as usize].data;
    let names = |w: &Window| w.root::<NamedData>().named.clone();
    assert_eq!((data(&w), names(&w)), (ParentData::flex(1), vec![Mounted]));
    // Kept, with new data.
    let runs = w.item(item).runs();
    let restructures = w.phases.tree.restructures;
    w.rebuild(|named: &mut NamedData| named.data = ParentData::flex(2));
    assert_eq!(names(&w), [Mounted, Kept]);
    assert_eq!(data(&w), ParentData::flex(2));
    assert_eq!(ran(w.item(item).runs(), runs), [MEASURE, PLACE]);
    assert_eq!(w.phases.tree.restructures, restructures, "no restructure");
    // Kept, with equal data: the Build ran, and named the child again.
    let runs = w.item(item).runs();
    assert_eq!(w.tick().lane(BUILD), 1);
    assert_eq!(names(&w), [Mounted, Kept, Kept]);
    assert_eq!(data(&w), ParentData::flex(2));
    assert_eq!(w.item(item).runs(), runs, "equal data runs nothing");
    // Rebound, with new data.
    w.rebuild(|named: &mut NamedData| {
        named.data = ParentData::flex(3);
        named.props = 1;
    });
    assert_eq!(names(&w), [Mounted, Kept, Kept, Rebound]);
    assert_eq!(data(&w), ParentData::flex(3));
    assert_eq!(ran(w.item(item).runs(), runs), [MEASURE, PLACE]);
    // Rebound, with equal data.
    let runs = w.item(item).runs();
    w.rebuild(|named: &mut NamedData| named.props = 2);
    assert_eq!(names(&w), [Mounted, Kept, Kept, Rebound, Rebound]);
    assert_eq!(data(&w), ParentData::flex(3));
    assert_eq!(w.item(item).runs(), runs, "equal data runs nothing");
    // A refused mount: no node, no data, and the item's layout not run.
    let restructures = w.phases.tree.restructures;
    w.rebuild(|named: &mut NamedData| named.refuse = true);
    assert_eq!(
        w.root::<NamedData>().refusal,
        Some(NodeError::TooManyRows { asked: 65 })
    );
    assert_eq!(names(&w), [Mounted, Kept, Kept, Rebound, Rebound, Kept]);
    assert_eq!(w.phases.nodes().children(item).map(|c| c.len()), Some(1));
    assert_eq!(w.item(item).runs(), runs, "a refusal runs nothing");
    assert_eq!(w.phases.tree.restructures, restructures, "no restructure");
    w.phases.check_edges().unwrap();
}

/// The narrower skip: a re-run of a Build that names a subtree nested
/// compares every node in it, equal or not (and skips each), but a child
/// whose own Build names its children (5, a component) is skipped whole,
/// its child not compared. The positive control: new props on the nested
/// 4 re-run its Paint, which reads them, and nothing else.
#[test]
fn a_nested_subtree_is_compared_whole_and_a_component_is_skipped_whole() {
    let mut four = spec(4, Vec::new());
    four.does = 1 << PAINT;
    let mut five = spec(5, Vec::new());
    five.does = Does::GRAND;
    let tree = |four: &Spec| {
        vec![
            spec(1, vec![spec(2, Vec::new()), spec(3, vec![four.clone()])]),
            five.clone(),
        ]
    };
    let mut w = Window::rooted(Nests::new(tree(&four)), Vec::new());
    let ids = w.nests().ids.clone();
    let grand = w.item(ids[4]).grand.expect("5's own child");
    let grand_runs = w.item(grand).runs();
    let step = w.tick();
    assert_eq!(
        (
            step.lane(BUILD),
            step.total(),
            step.compares(),
            step.skips()
        ),
        (1, 1, 5, 5),
        "the root's Build: 1 to 5 compared and skipped, 5's child not"
    );
    four.props = 40;
    let runs = w.item(ids[3]).runs();
    let step = w.set_spec(tree(&four));
    assert_eq!(
        (step.lane(BUILD), step.lane(PAINT), step.total()),
        (1, 1, 2),
        "the root's Build and 4's Paint"
    );
    assert_eq!((step.compares(), step.skips()), (5, 4));
    assert_eq!(ran(w.item(ids[3]).runs(), runs), [PAINT]);
    assert_eq!(w.item(ids[3]).seen.get(), 40);
    assert_eq!(w.item(grand).runs(), grand_runs, "5's child did not run");
}

/// A reconcile's child that takes the pointer and the focus, and logs
/// each event it gets with the props its handler reads. Its Paint reads
/// its props when it does `1 << PAINT`.
#[derive(Default)]
struct Tap {
    /// The state a down's handler writes its props to ([`Items::tick`]).
    st: Option<StateId<Items>>,
    does: u16,
    /// Each event: its kind and the props read as a `u64` ("-" for
    /// none), marked "u32!" if a `u32` read found any (release builds
    /// only: a debug one panics on that read), and a gained focus's cause.
    log: Vec<String>,
    /// Each down's context: node, origin, size, stamps and clock sample.
    downs: Vec<(NodeId, Point, Size, Stamp, Instant)>,
    /// It handles nothing, so its pointer events bubble to its parent.
    passes: bool,
}

impl Tap {
    /// It gives the pointer back on a move.
    const RELEASES: u16 = 1 << 9;
    /// Its handler reads its `u64` props as a `u32`.
    const WRONG: u16 = 1 << 10;
}

impl Body for Tap {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.stack();
        cx.constraints().constrain(Size::new(100.0, 100.0))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        if self.does & 1 << PAINT != 0 {
            let _ = rd.props::<u64>();
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let props = cx.props::<u64>();
        let kind = match event {
            Event::Down { .. } => "down",
            Event::Up { .. } => "up",
            Event::Move { .. } => "move",
            Event::Click { .. } => "click",
            Event::Key { .. } => "key",
            Event::FocusGained { .. } => "gained",
            Event::FocusLost => "lost",
            _ => "other",
        };
        if self.does & Self::WRONG != 0 {
            let _ = cx.props::<u32>();
        }
        // Another type reads `None` in a release build; a debug one stops
        // (`a_handler_reading_another_props_type_panics`).
        let wrong = if !cfg!(debug_assertions) && cx.props::<u32>().is_some() {
            " u32!"
        } else {
            ""
        };
        let shown = props.map_or_else(|| "-".to_owned(), u64::to_string);
        let cause = match event {
            Event::FocusGained { by, .. } => format!(" by {by:?}"),
            _ => String::new(),
        };
        self.log.push(format!("{kind} {shown}{wrong}{cause}"));
        if self.passes {
            return Handled::No;
        }
        // `props` is still held: the context's verbs follow the read.
        match event {
            Event::Down { .. } => {
                cx.capture();
                let at = (cx.node(), cx.origin(), cx.size(), cx.stamp(), cx.now());
                self.downs.push(at);
                let (st, value) = (self.st.expect("attached"), *props.expect("bound"));
                cx.update(st, |items, marks| items.tick.set(marks, value));
            }
            Event::Move { .. } => {
                // Only a down's handler captures.
                cx.capture();
                if self.does & Self::RELEASES != 0 {
                    cx.release();
                }
                cx.focus();
            }
            // A focus event's handler cannot take the focus.
            Event::FocusGained { .. } | Event::FocusLost => cx.focus(),
            _ => {}
        }
        assert!(props.is_some(), "a reconcile made it");
        Handled::Yes
    }
}

/// A root whose Build names the list's entries as [`Tap`]s, each 100
/// points wide, side by side, taking the pointer and the focus. An entry
/// that does [`Does::GRAND`] nests a passing `Tap` in its own, bound to
/// its props plus 100.
#[derive(Default)]
struct Taps {
    st: Option<StateId<Items>>,
    ids: Vec<NodeId>,
}

impl Root for Taps {
    fn attach(&mut self, st: StateId<Items>) {
        self.st = Some(st);
    }
}

impl Body for Taps {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let list = rd.local(&rd.state(st).list);
        let ids = &mut self.ids;
        ids.clear();
        // A segment: a tap may read its props in Paint.
        let spec = MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
        };
        cx.children(|kids| {
            for &(key, props, does) in list {
                let make = || Tap {
                    st: Some(st),
                    does,
                    ..Tap::default()
                };
                let id = kids.child_with(key, spec, props, make);
                ids.push(id.expect("a mount"));
                if does & Does::GRAND != 0 {
                    let passes = || Tap {
                        st: Some(st),
                        passes: true,
                        ..Tap::default()
                    };
                    let mut inner = kids.nest(ids[ids.len() - 1]);
                    inner
                        .child_with(0, spec, props + 100, passes)
                        .expect("a mount");
                }
            }
        });
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut x = 0.0;
        while let Some(at) = child {
            cx.place(at, x, 0.0);
            x += 100.0;
            child = cx.next_sibling(at);
        }
    }
}

impl Window {
    /// A [`Taps`] window, 1000 points square, with Semantics on, past
    /// its first frame.
    fn taps(list: Vec<Entry>) -> Self {
        let mut w = Self::rooted(Taps::default(), list);
        w.phases.set_viewport(1000, 1000, 1.0);
        w.phases.set_semantics(true);
        w.frame();
        w
    }

    /// [`Items::tick`], which a [`Tap`]'s down writes.
    fn ticks(&mut self) -> u64 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("the items").tick.get(&lease)
    }

    /// Dispatch `inputs` at `now`.
    fn send_at(&mut self, inputs: &[Input], now: Instant) {
        let mut pending = Pending::new();
        for &input in inputs {
            pending.push(input);
        }
        self.phases.dispatch(&mut pending, now);
    }

    /// Dispatch `inputs` now.
    fn send(&mut self, inputs: &[Input]) {
        self.send_at(inputs, Instant::now());
    }

    fn tap(&self, node: NodeId) -> &Tap {
        self.phases.body::<Tap>(node).expect("a tap, seen through")
    }

    /// `node`'s log lines of the kinds in `kinds`.
    fn seen(&self, node: NodeId, kinds: &[&str]) -> Vec<String> {
        let log = &self.tap(node).log;
        let kind = |line: &String| line.split(' ').next().unwrap_or_default().to_owned();
        log.iter()
            .filter(|line| kinds.contains(&kind(line).as_str()))
            .cloned()
            .collect()
    }
}

/// A move (`down` `None`), a down or an up at `(x, y)`, stamped `at`.
fn pointer_at(down: Option<bool>, x: f32, y: f32, at: Instant) -> Input {
    let (point, stamp) = (Point::new(x, y), Stamp::at(at));
    let (button, modifiers) = (Button::Primary, Modifiers::NONE);
    match down {
        None => Input::Move { at: point, stamp },
        Some(true) => Input::Down {
            button,
            at: point,
            modifiers,
            stamp,
        },
        Some(false) => Input::Up {
            button,
            at: point,
            modifiers,
            stamp,
        },
    }
}

fn pointer(down: Option<bool>, x: f32, y: f32) -> Input {
    pointer_at(down, x, y, Instant::now())
}

/// A press and release at `(x, y)`: a down, an up and a click.
fn press(x: f32, y: f32) -> [Input; 2] {
    [pointer(Some(true), x, y), pointer(Some(false), x, y)]
}

/// A reconcile's child's handler reads the props it is bound to
/// (`EventCx::props`) in a pointer event, a gesture and a key, and, in a
/// release build, `None` for another type. The read is untracked: an unequal rebind re-runs no
/// lane of a child whose lanes read nothing, and its next handler sees
/// the new props. The control: the other child's Paint reads its props,
/// and its rebind re-runs that Paint, its handler's reads having left the
/// lane's bit in place.
#[test]
fn a_handler_reads_its_props_untracked() {
    let mut w = Window::taps(vec![(0, 7, 0), (1, 9, 1 << PAINT)]);
    let ids = w.root::<Taps>().ids.clone();
    w.send(&press(50.0, 50.0));
    w.send(&press(150.0, 50.0));
    let key = Input::Key {
        key: Key::Named(NamedKey::Enter),
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    };
    w.send(&[key]);
    let kinds = ["down", "up", "click", "key"];
    assert_eq!(w.seen(ids[0], &kinds), ["down 7", "up 7", "click 7"]);
    assert_eq!(
        w.seen(ids[1], &kinds),
        ["down 9", "up 9", "click 9", "key 9"]
    );
    let visits = w.set_list(vec![(0, 8, 0), (1, 10, 1 << PAINT)]);
    assert_eq!(w.root::<Taps>().ids, ids, "kept");
    assert_eq!((visits.compares(), visits.skips()), (2, 0));
    assert_eq!(
        (0..6).map(|lane| visits.lane(lane)).collect::<Vec<_>>(),
        [1, 0, 0, 1, 0, 0],
        "the root's Build, and the second child's Paint alone"
    );
    w.send(&press(50.0, 50.0));
    assert_eq!(w.seen(ids[0], &["down"]), ["down 7", "down 8"]);
    for id in ids {
        assert!(!w.tap(id).log.iter().any(|line| line.contains("u32!")));
    }
}

/// A handler that reads its props as another type stops a debug build, as
/// `Rd::props` does, rather than reading `None` and never firing.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "read its props as u32, which they are not")]
fn a_handler_reading_another_props_type_panics() {
    let mut w = Window::taps(vec![(0, 7, Tap::WRONG)]);
    w.send(&press(50.0, 50.0));
}

/// A reconcile's child's handler sees its own node, origin and size, and
/// the input's stamps and the dispatch's clock sample.
#[test]
fn a_reconciled_handlers_context_is_its_own() {
    let mut w = Window::taps(vec![(0, 7, 0), (1, 9, 0)]);
    let ids = w.root::<Taps>().ids.clone();
    let (at, now) = (Instant::now(), Instant::now());
    w.send_at(&[pointer_at(Some(true), 150.0, 50.0, at)], now);
    assert_eq!(
        w.tap(ids[1]).downs,
        [(
            ids[1],
            Point::new(100.0, 0.0),
            Size::new(100.0, 100.0),
            Stamp::at(at),
            now
        )]
    );
}

/// What a reconcile's child's handler does comes back to the dispatch: a
/// down's capture holds the pointer, its state write lands (made while it
/// holds its props), a captured move's release gives the pointer back, a
/// move's capture does nothing, and a move's focus moves the focus. A
/// focus event's handler asks for it and does not get it.
#[test]
fn a_reconciled_handlers_asks_come_back() {
    let mut w = Window::taps(vec![(0, 7, Tap::RELEASES), (1, 9, 0)]);
    let ids = w.root::<Taps>().ids.clone();
    w.send(&[pointer(Some(true), 50.0, 50.0)]);
    assert_eq!(w.phases.captor(), Some(ids[0]), "the down captured");
    assert_eq!(w.phases.focused(), Some(ids[0]), "the down focused it");
    assert_eq!(w.ticks(), 7, "the down wrote its props");
    w.send(&[pointer(None, 60.0, 50.0)]);
    assert_eq!(w.phases.captor(), None, "the captured move released");
    w.send(&[pointer(None, 150.0, 50.0)]);
    assert_eq!(w.phases.captor(), None, "a move's capture, button held");
    assert_eq!(
        w.phases.focused(),
        Some(ids[1]),
        "the move's handler took it"
    );
    assert_eq!(w.seen(ids[0], &["lost"]), ["lost 7"]);
    assert_eq!(w.seen(ids[1], &["gained"]), ["gained 9 by Pointer"]);
}

/// An event a reconcile's grandchild leaves bubbles to its bound parent,
/// whose handler reads its own props, not the grandchild's.
#[test]
fn a_bubbled_event_reads_each_nodes_own_props() {
    let mut w = Window::taps(vec![(0, 7, Does::GRAND), (1, 9, 0)]);
    let ids = w.root::<Taps>().ids.clone();
    let inner = w.phases.nodes().children(ids[0]).expect("a tap").first();
    let inner = inner.expect("the nested tap");
    w.send(&[pointer(Some(true), 50.0, 50.0)]);
    assert_eq!(w.seen(inner, &["down"]), ["down 107"]);
    assert_eq!(w.seen(ids[0], &["down"]), ["down 7"]);
    assert_eq!(w.phases.captor(), Some(ids[0]), "the parent handled it");
}

/// A plain node's handler reads no props.
#[test]
fn a_plain_nodes_handler_reads_no_props() {
    let mut w = Window::taps(vec![]);
    let root = w.phases.root();
    let spec = MountSpec {
        flags: NodeFlags::POINTER,
        ..MountSpec::new(NodeKind::new(1))
    };
    let tap = Tap {
        passes: true,
        ..Tap::default()
    };
    let plain = w
        .phases
        .lease()
        .mount(Some(root), At::End, spec, tap)
        .unwrap();
    w.frame();
    w.send(&[pointer(Some(true), 50.0, 50.0)]);
    assert_eq!(w.seen(plain, &["down"]), ["down -"]);
}
