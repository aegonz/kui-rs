//! The keyed reconcile: skips, masked lanes, the walk, the reports.

use std::cell::Cell;
use std::marker::PhantomData;

use kui_records::{DeltaCapacity, FrameDelta};

use super::super::lane::Lane;
use super::super::*;
use super::AlwaysRebuild;
use crate::cells::Local;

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
            self.grand = cx.children(|kids| kids.child(0, (), || Item::new(st, 0)).ok());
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
        rd.local(&items.tick);
        let list = rd.local(&items.list);
        let Self { ids, removed, .. } = self;
        ids.clear();
        cx.children_with(
            |gone| removed.push(gone.id),
            |kids| {
                for &(key, props, does) in list {
                    let id = if does & Does::OTHER != 0 {
                        kids.child(key, props, || Other)
                    } else {
                        kids.child(key, props, || Item::new(st, does))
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
        rd.local(&rd.state(self.st.expect("attached")).tick);
        let always = self.always;
        self.child = cx.children(|kids| {
            if always {
                kids.child(0, AlwaysRebuild(7_u64), Counts::<AlwaysRebuild<u64>>::new)
                    .ok()
            } else {
                kids.child(0, 7_u64, Counts::<u64>::new).ok()
            }
        });
    }
}

impl<P: 'static> Body for Counts<P> {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        rd.props::<P>();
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
            self.child = cx.children(|kids| kids.child(0, click, || Pressed).ok());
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
            rd.props::<u64>();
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
                kids.child(0, 3_u64, || Reads32).ok();
            });
        }
    }
    struct Reads32;
    impl Body for Reads32 {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            rd.props::<u32>();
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
/// answer, at the same size and point.
#[test]
fn the_cursor_is_seen_through() {
    struct Edge;
    impl Body for Edge {
        fn cursor(&self, size: Size, local: Point) -> Option<CursorIcon> {
            (local.x >= size.width - 4.0).then_some(CursorIcon::ColResize)
        }
    }
    let bound = super::Bound {
        body: Edge,
        props: 0_u64,
        mask: Cell::new(0),
    };
    let size = Size::new(100.0, 20.0);
    assert_eq!(
        bound.cursor(size, Point::new(98.0, 5.0)),
        Some(CursorIcon::ColResize)
    );
    assert_eq!(bound.cursor(size, Point::new(10.0, 5.0)), None);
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

/// Past `u32::MAX` index builds the stamps start again, cleared: a child
/// named that many builds ago is not taken for one named now. Its control
/// is the stamp itself: without the clear, the old stamp equals the new.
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
