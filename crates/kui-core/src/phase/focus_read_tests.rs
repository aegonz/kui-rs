//! The tracked read of the focused child ([`BuildCx::focused_child`]): a
//! reader's Build runs when a focus move changes its answer, and only
//! then; a dead focus answers none until its fallback moves it; a pop-up
//! holding the focus counts inside the node that declared it, so a list
//! keeps a row whose menu holds the focus; and a model of the tree checks
//! every answer, every Build and every flag over random ops.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, MutexGuard};

use kui_records::DeltaCapacity;

use super::*;
use crate::overlay::{Anchor, Place, PopupSpec, Side};

const KIND: NodeKind = NodeKind::new(1);
const FOCUSABLE: NodeFlags = NodeFlags::FOCUSABLE;
const NONE: NodeFlags = NodeFlags::NONE;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

type Shared = Arc<Mutex<World>>;

fn lock(world: &Shared) -> MutexGuard<'_, World> {
    world.lock().unwrap()
}

/// What the test tells the bodies, and what their Builds report.
#[derive(Default)]
struct World {
    /// The nodes whose Build reads the focused child.
    reads: HashSet<NodeId>,
    /// The nodes whose Build reads its constraints too.
    sizes: HashSet<NodeId>,
    /// The children a node's Measure passes over: they stay hidden.
    skip: HashSet<NodeId>,
    /// The nodes a node's next Build unmounts, and whether it reads the
    /// focus before.
    unmounts: HashMap<NodeId, (Vec<NodeId>, bool)>,
    /// The rows ([`Row`]) whose pop-up is open.
    open: HashSet<NodeId>,
    /// The rows that declare it in their child, not in themselves.
    nest: HashSet<NodeId>,
    /// The focus the frame builds with, for the model's answer at a read.
    focus: Option<NodeId>,
    /// Each node's parent, as the test mounted it or a Build reported it.
    parent: HashMap<NodeId, NodeId>,
    /// Each pop-up's root, with the node that declared it.
    hosts: HashMap<NodeId, NodeId>,
    /// What each row made at its last Build.
    made: HashMap<NodeId, Made>,
    /// The Builds since the test last took them.
    built: Vec<Built>,
    /// The list's ([`Scroller`]) first row in view, and its rows.
    first: usize,
    shown: Vec<Option<NodeId>>,
    /// The window's roots.
    roots: Vec<NodeId>,
}

/// One Build: its node, what it read (none when it did not read), and the
/// model's answer at that read: whether its walk crossed from a pop-up's
/// root to its declarer, and whether the focus was dead.
#[derive(Debug, Clone, Copy)]
struct Built {
    node: NodeId,
    read: Read,
    want: Option<NodeId>,
    hop: bool,
    dead: bool,
}

/// What a Build read: nothing, or the focused child it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Read {
    No,
    Got(Option<NodeId>),
}

/// What a row's Build made: its one child, and its pop-up's root and two
/// items while it is open.
#[derive(Debug, Clone, Copy)]
struct Made {
    child: NodeId,
    pop: Option<(NodeId, [NodeId; 2])>,
}

/// The model's answer for `node`: the node before it on `focus`'s chain,
/// walked by the test's own parent map and pop-up hosts. `None` for a dead
/// focus.
fn answer(
    w: &World,
    focus: Option<NodeId>,
    live: &dyn Fn(NodeId) -> bool,
    node: NodeId,
) -> Option<NodeId> {
    walk(w, focus, live, node).0
}

/// [`answer`], and whether the walk crossed from a pop-up's root to its
/// declarer before it reached `node`.
fn walk(
    w: &World,
    focus: Option<NodeId>,
    live: &dyn Fn(NodeId) -> bool,
    node: NodeId,
) -> (Option<NodeId>, bool) {
    let Some(mut at) = focus.filter(|&focus| live(focus)) else {
        return (None, false);
    };
    let (mut before, mut hop) = (None, false);
    for _ in 0..4096 {
        if at == node {
            return (before, hop);
        }
        before = Some(at);
        let up = match w.parent.get(&at) {
            Some(&up) => up,
            None => match w.hosts.get(&at) {
                Some(&host) => {
                    hop = true;
                    host
                }
                None => return (None, false),
            },
        };
        if !live(up) {
            return (None, false);
        }
        at = up;
    }
    panic!("a cycle in the model's parent map");
}

/// This Build's read, when the world says it reads, with the model's
/// answer beside it.
fn read(world: &Shared, cx: &mut BuildCx<'_>) -> Built {
    let node = cx.node();
    let reads = lock(world).reads.contains(&node);
    if !reads {
        return Built {
            node,
            read: Read::No,
            want: None,
            hop: false,
            dead: false,
        };
    }
    let got = cx.focused_child();
    let w = lock(world);
    let live = |at| cx.nodes().contains(at);
    let (want, hop) = walk(&w, w.focus, &live, node);
    Built {
        node,
        read: Read::Got(got),
        want,
        hop,
        dead: w.focus.is_some_and(|focus| !live(focus)),
    }
}

/// A plain node: its Build reads the focused child (and its constraints)
/// when the world says, and unmounts what the world gives it.
struct Part {
    world: Shared,
}

impl Part {
    fn new(world: &Shared) -> Self {
        Self {
            world: Arc::clone(world),
        }
    }
}

impl Body for Part {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        let (gone, first) = lock(&self.world).unmounts.remove(&node).unwrap_or_default();
        let early = first.then(|| read(&self.world, cx));
        for gone in gone {
            let _ = cx.unmount(gone, |_| {});
        }
        if lock(&self.world).sizes.contains(&node) {
            let _ = cx.constraints();
        }
        let built = match early {
            Some(built) => built,
            None => read(&self.world, cx),
        };
        lock(&self.world).built.push(built);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let skip = lock(&self.world).skip.clone();
        let mut child = cx.first_child();
        while let Some(at) = child {
            if !skip.contains(&at) {
                cx.measure(at, Constraints::loose(Size::new(100.0, 100.0)));
            }
            child = cx.next_sibling(at);
        }
        Size::new(10.0, 10.0)
    }
}

/// A row that declares a pop-up while the world opens it, two focusable
/// items in it, in the row itself or, with `nest`, in its one child.
struct Row {
    world: Shared,
}

impl Body for Row {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        let built = read(&self.world, cx);
        let (open, nest) = {
            let w = lock(&self.world);
            (w.open.contains(&node), w.nest.contains(&node))
        };
        let world = Arc::clone(&self.world);
        let made = cx.children(|kids| {
            let child = kids
                .child_with(1, MountSpec::new(KIND), (), || Part::new(&world))
                .expect("the row's child");
            let spec = PopupSpec::new(Anchor::node(node), Place::new(Side::Below));
            let pop = match (open, nest) {
                (false, _) => None,
                (true, false) => declare(kids, &world, spec),
                (true, true) => declare(&mut kids.nest(child), &world, spec),
            };
            Made { child, pop }
        });
        let mut w = lock(&self.world);
        if let Some(old) = w.made.insert(node, made)
            && let Some((root, _)) = old.pop
        {
            w.hosts.remove(&root);
        }
        w.parent.insert(made.child, node);
        if let Some((root, items)) = made.pop {
            w.hosts.insert(root, if nest { made.child } else { node });
            for item in items {
                w.parent.insert(item, root);
            }
        }
        w.built.push(built);
    }
}

/// Declare the row's pop-up in `kids`: its root and two focusable items.
fn declare(kids: &mut Kids<'_>, world: &Shared, spec: PopupSpec) -> Option<(NodeId, [NodeId; 2])> {
    let (root, mut content) = kids
        .portal(1, spec, MountSpec::new(KIND), (), || Part::new(world))
        .expect("the pop-up")?;
    let items = [1, 2].map(|key| {
        let spec = MountSpec {
            flags: FOCUSABLE,
            ..MountSpec::new(KIND)
        };
        content
            .child_with(key, spec, (), || Part::new(world))
            .expect("an item")
    });
    Some((root, items))
}

/// A list of rows ([`Row`]) that shows three from the world's `first`, and
/// keeps its focused child's row wherever it is.
struct Scroller {
    world: Shared,
    rows: Vec<Option<NodeId>>,
}

impl Body for Scroller {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let node = cx.node();
        let first = lock(&self.world).first;
        let keep = cx.focused_child();
        for (i, slot) in self.rows.iter_mut().enumerate() {
            let in_view = (first..first + 3).contains(&i);
            let stays = in_view || (slot.is_some() && *slot == keep);
            match *slot {
                None if in_view => {
                    let body = Row {
                        world: Arc::clone(&self.world),
                    };
                    let row = cx
                        .mount(Some(node), At::End, MountSpec::new(KIND), body)
                        .expect("a row");
                    lock(&self.world).parent.insert(row, node);
                    *slot = Some(row);
                }
                Some(row) if !stays => {
                    cx.unmount(row, |_| {}).expect("a row's unmount");
                    *slot = None;
                }
                _ => {}
            }
        }
        lock(&self.world).shown.clone_from(&self.rows);
    }
}

/// A window of [`Part`]s, its root one too.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    world: Shared,
    now: Instant,
}

impl Rig {
    fn new() -> Self {
        let world = Shared::default();
        let config = Config {
            cells: 64,
            nodes: 256,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, Part::new(&world));
        phases.set_viewport(1000, 1000, 1.0);
        let root = phases.root();
        lock(&world).roots.push(root);
        let mut rig = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            world,
            now: Instant::now(),
        };
        rig.settle();
        rig
    }

    fn root(&self) -> NodeId {
        self.phases.root()
    }

    fn w(&self) -> MutexGuard<'_, World> {
        lock(&self.world)
    }

    fn live(&self, node: NodeId) -> bool {
        self.phases.tree.table.contains(node)
    }

    /// Mount `body` under `parent` with `flags`.
    fn mount(&mut self, parent: NodeId, flags: NodeFlags, body: impl Body) -> NodeId {
        let spec = MountSpec {
            flags,
            ..MountSpec::new(KIND)
        };
        let node = self
            .phases
            .lease()
            .mount(Some(parent), At::End, spec, body)
            .expect("a mount");
        self.w().parent.insert(node, parent);
        node
    }

    fn part(&mut self, parent: NodeId, flags: NodeFlags) -> NodeId {
        let body = Part::new(&self.world);
        self.mount(parent, flags, body)
    }

    fn reader(&mut self, parent: NodeId, flags: NodeFlags) -> NodeId {
        let node = self.part(parent, flags);
        self.w().reads.insert(node);
        node
    }

    fn row(&mut self, parent: NodeId) -> NodeId {
        let body = Row {
            world: Arc::clone(&self.world),
        };
        self.mount(parent, NONE, body)
    }

    fn made(&self, row: NodeId) -> Made {
        self.w().made[&row]
    }

    /// Ask for the focus to move to `to`, and re-test: it lands now.
    fn focus(&mut self, to: Option<NodeId>) {
        self.phases.lease().focus(to);
        self.phases.rehover(self.now);
    }

    fn dirty(&mut self, node: NodeId) {
        self.phases
            .lease()
            .dirty(node, LaneBits::from_bits(1 << BUILD));
    }

    fn frame(&mut self) {
        let focus = self.phases.focused();
        self.w().focus = focus;
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    /// The Builds since the last take, each read checked against the
    /// model's answer at its time.
    fn take(&self) -> Vec<Built> {
        let built = std::mem::take(&mut self.w().built);
        for b in &built {
            if let Read::Got(got) = b.read {
                assert_eq!(got, b.want, "{:?}'s read", b.node);
            }
        }
        built
    }

    /// Frames, each with its re-test, until none is wanted; the Builds
    /// they ran.
    fn settle(&mut self) -> Vec<Built> {
        let mut built = Vec::new();
        for _ in 0..16 {
            self.frame();
            built.extend(self.take());
            self.phases.rehover(self.now);
            if !self.phases.wants_frame() {
                return built;
            }
        }
        panic!("frames still wanted after 16");
    }
}

/// The readers that built, each with its last read.
fn ran(built: &[Built]) -> HashMap<NodeId, Option<NodeId>> {
    built
        .iter()
        .filter_map(|b| match b.read {
            Read::Got(read) => Some((b.node, read)),
            Read::No => None,
        })
        .collect()
}

fn map<const N: usize>(pairs: [(NodeId, Option<NodeId>); N]) -> HashMap<NodeId, Option<NodeId>> {
    pairs.into_iter().collect()
}

/// A reader runs when the focus enters it, moves to another of its
/// children, lands on it or leaves it, and not for a move inside one of
/// its children; a reader on the focus answers none.
#[test]
fn a_reader_runs_when_its_answer_changes_and_only_then() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, FOCUSABLE);
    let one = rig.reader(list, FOCUSABLE);
    let two = rig.part(list, FOCUSABLE);
    let field = rig.part(one, FOCUSABLE);
    let other = rig.part(one, FOCUSABLE);
    assert_eq!(
        ran(&rig.settle()),
        map([(list, None), (one, None)]),
        "the first Builds"
    );
    let steps = [
        (Some(field), map([(list, Some(one)), (one, Some(field))])),
        (Some(other), map([(one, Some(other))])),
        (Some(one), map([(one, None)])),
        (Some(two), map([(list, Some(two))])),
        (Some(list), map([(list, None)])),
        (None, map([])),
        // The focus lands on a reader that answered none: it stays none.
        (Some(one), map([(list, Some(one))])),
        (Some(field), map([(one, Some(field))])),
        (None, map([(list, None), (one, None)])),
    ];
    for (to, want) in steps {
        rig.focus(to);
        let built = rig.settle();
        assert_eq!(ran(&built), want, "the focus to {to:?}");
        assert_eq!(built.len(), want.len(), "only the readers: {built:?}");
    }
}

/// A focus that unmounted answers none until its fallback moves it, and
/// the fallback runs each reader whose last answer it changes: one that
/// read the dead focus as none, and one that read the row its Build then
/// removed.
#[test]
fn a_dead_focus_answers_none_and_its_fallback_runs_the_changed_readers() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, NONE);
    let row = rig.part(list, FOCUSABLE);
    let field = rig.part(row, FOCUSABLE);
    rig.settle();
    rig.focus(Some(field));
    assert_eq!(ran(&rig.settle()), map([(list, Some(row))]));
    // The field unmounts between frames, and the list builds for another
    // reason before the re-test: it reads the dead focus as none.
    rig.phases
        .lease()
        .unmount(field)
        .expect("the field's unmount");
    rig.dirty(list);
    rig.frame();
    assert_eq!(ran(&rig.take()), map([(list, None)]), "the dead focus");
    // The fallback lands on the row: the list's answer moves back.
    rig.phases.rehover(rig.now);
    assert_eq!(rig.phases.focused(), Some(row));
    assert_eq!(ran(&rig.settle()), map([(list, Some(row))]), "the fallback");
    // The list reads the row, then removes it in the same Build: the
    // fallback goes to none, and the list runs again to read it.
    rig.w().unmounts.insert(list, (vec![row], true));
    rig.dirty(list);
    rig.frame();
    assert_eq!(
        ran(&rig.take()),
        map([(list, Some(row))]),
        "read, then removed"
    );
    rig.phases.rehover(rig.now);
    assert_eq!(rig.phases.focused(), None);
    assert_eq!(
        ran(&rig.settle()),
        map([(list, None)]),
        "the fallback to none"
    );
}

/// A focus in a pop-up counts inside the node that declared it: that
/// node answers the pop-up's root, and the nodes above it answer as for a
/// focus in it. A declaration moved into the declarer's child runs the
/// readers whose answer that moves, the list above them not.
#[test]
fn a_focus_in_a_pop_up_counts_inside_the_node_that_declared_it() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, NONE);
    let row = rig.row(list);
    {
        let mut w = rig.w();
        w.reads.insert(row);
        w.open.insert(row);
    }
    rig.settle();
    let made = rig.made(row);
    let (pop, items) = made.pop.expect("the row's pop-up");
    for node in [made.child, pop] {
        rig.w().reads.insert(node);
        rig.dirty(node);
    }
    rig.settle();
    rig.focus(Some(items[0]));
    assert_eq!(
        ran(&rig.settle()),
        map([(list, Some(row)), (row, Some(pop)), (pop, Some(items[0]))]),
        "the focus in the pop-up"
    );
    // Declared in the row's child now: the row answers its child, and the
    // child the pop-up's root.
    rig.w().nest.insert(row);
    rig.dirty(row);
    let built = rig.settle();
    assert_eq!(
        ran(&built),
        map([(row, Some(made.child)), (made.child, Some(pop))]),
        "the declaration moved"
    );
    assert!(built.iter().all(|b| b.node != list), "{built:?}");
    assert_eq!(rig.made(row).pop.map(|(root, _)| root), Some(pop), "kept");
    assert_eq!(rig.phases.focused(), Some(items[0]));
    rig.focus(Some(items[1]));
    assert_eq!(ran(&rig.settle()), map([(pop, Some(items[1]))]));
    rig.focus(None);
    assert_eq!(
        ran(&rig.settle()),
        map([(list, None), (row, None), (made.child, None), (pop, None)]),
        "the focus gone"
    );
}

/// A host move waits in the table's gate byte for the re-test's compare,
/// whatever else the frame does to the table: another row's pop-up that
/// opens, or closes, in the same frame counts the table again and keeps
/// it. Each row takes each part, so the count comes after the move in one
/// of the two orders the frame builds the rows in.
#[test]
fn a_host_move_outlasts_another_pop_ups_open_or_close_in_its_frame() {
    for (moved, other) in [(0, 1), (1, 0)] {
        for opens in [true, false] {
            let mut rig = Rig::new();
            let root = rig.root();
            let list = rig.reader(root, NONE);
            let rows = [rig.row(list), rig.row(list)];
            {
                let mut w = rig.w();
                w.reads.insert(rows[moved]);
                w.open.insert(rows[moved]);
                if !opens {
                    w.open.insert(rows[other]);
                }
            }
            rig.settle();
            let made = rig.made(rows[moved]);
            let (pop, items) = made.pop.expect("the moved row's pop-up");
            rig.w().reads.insert(made.child);
            rig.dirty(made.child);
            rig.settle();
            rig.focus(Some(items[0]));
            rig.settle();
            // One frame: the declaration moves into the row's child, and
            // the other row's pop-up opens or closes.
            {
                let mut w = rig.w();
                w.nest.insert(rows[moved]);
                if opens {
                    w.open.insert(rows[other]);
                } else {
                    w.open.remove(&rows[other]);
                }
            }
            rig.dirty(rows[moved]);
            rig.dirty(rows[other]);
            let built = rig.settle();
            let case = format!(
                "row {moved} moved, the other {}",
                if opens { "opened" } else { "closed" }
            );
            assert_eq!(
                rig.made(rows[moved]).pop.map(|(root, _)| root),
                Some(pop),
                "{case}: kept"
            );
            assert_eq!(rig.made(rows[other]).pop.is_some(), opens, "{case}");
            let ran = ran(&built);
            assert_eq!(
                ran.get(&rows[moved]),
                Some(&Some(made.child)),
                "{case}: {built:?}"
            );
            assert_eq!(ran.get(&made.child), Some(&Some(pop)), "{case}: {built:?}");
        }
    }
}

/// A list that keeps its focused child keeps a row whose menu holds the
/// focus while the row is scrolled out of view: the row stays mounted and
/// its menu open. Once the focus leaves, the row goes, and its menu with
/// it.
#[test]
fn a_row_whose_menu_holds_the_focus_stays_when_scrolled_out() {
    let mut rig = Rig::new();
    let root = rig.root();
    let body = Scroller {
        world: Arc::clone(&rig.world),
        rows: vec![None; 10],
    };
    let list = rig.mount(root, NONE, body);
    rig.settle();
    let row = rig.w().shown[1].expect("row 1 in view");
    rig.w().open.insert(row);
    rig.dirty(row);
    rig.settle();
    let (_, items) = rig.made(row).pop.expect("its menu");
    rig.focus(Some(items[0]));
    rig.settle();
    // Scrolled to rows 5 to 7: row 1 stays, the other rows above go.
    rig.w().first = 5;
    rig.dirty(list);
    rig.settle();
    let shown = rig.w().shown.clone();
    assert_eq!(shown[1], Some(row), "the row whose menu holds the focus");
    assert!(shown[0].is_none() && shown[2].is_none(), "{shown:?}");
    assert!(shown[5..8].iter().all(Option::is_some), "{shown:?}");
    assert!(rig.live(row));
    assert_eq!(rig.phases.popups().open, 1, "its menu stays open");
    assert_eq!(rig.phases.focused(), Some(items[0]));
    // The focus leaves: the row goes, and its menu with it.
    rig.focus(None);
    rig.settle();
    assert_eq!(rig.w().shown[1], None);
    assert!(!rig.live(row));
    assert_eq!(rig.phases.popups().open, 0);
}

/// A Build that stops reading keeps its flag until a move that changes
/// its last answer: that move runs it once more, and the next runs
/// nothing.
#[test]
fn a_reader_that_stops_reading_runs_once_more_then_never() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, NONE);
    let one = rig.part(list, FOCUSABLE);
    let two = rig.part(list, FOCUSABLE);
    rig.settle();
    rig.focus(Some(one));
    assert_eq!(ran(&rig.settle()), map([(list, Some(one))]));
    rig.w().reads.remove(&list);
    rig.focus(Some(two));
    let built = rig.settle();
    assert_eq!(built.len(), 1, "{built:?}");
    assert_eq!((built[0].node, built[0].read), (list, Read::No));
    for to in [Some(one), None, Some(two)] {
        rig.focus(to);
        let built = rig.settle();
        assert!(built.is_empty(), "the focus to {to:?}: {built:?}");
    }
}

/// A node mounted in the slot of a reader that unmounted starts with no
/// flag: a move into it runs nothing.
#[test]
fn a_node_in_a_readers_old_slot_starts_unflagged() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, NONE);
    let one = rig.part(list, FOCUSABLE);
    rig.settle();
    rig.focus(Some(one));
    assert_eq!(ran(&rig.settle()), map([(list, Some(one))]));
    rig.phases
        .lease()
        .unmount(list)
        .expect("the reader's unmount");
    rig.settle();
    let mut node = rig.part(root, NONE);
    for _ in 0..8 {
        if node.index() == list.index() {
            break;
        }
        node = rig.part(root, NONE);
    }
    assert_eq!(node.index(), list.index(), "the reader's slot taken again");
    let field = rig.part(node, FOCUSABLE);
    rig.settle();
    let flags = rig.phases.tree.table.node(node).map(|at| at.flags());
    assert!(
        flags.is_some_and(|flags| !flags.contains(NodeFlags::READS_FOCUS)),
        "{flags:?}"
    );
    rig.focus(Some(field));
    let built = rig.settle();
    assert!(built.is_empty(), "no reader: {built:?}");
}

/// A window where no Build reads the focus keeps no reader state: its
/// moves test one bit and make nothing.
#[test]
fn a_window_with_no_reader_keeps_no_reader_state() {
    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.part(root, FOCUSABLE);
    let one = rig.part(list, FOCUSABLE);
    rig.settle();
    for to in [Some(one), Some(list), None, Some(one)] {
        rig.focus(to);
        assert!(rig.settle().is_empty());
    }
    assert!(!rig.phases.tree.reads_focus);
    assert!(rig.phases.tree.overlay.is_none());
}

/// A reader's mark asks for a frame, so an ask for a hidden node right
/// after the move it marks lands on trust; the re-test after that frame,
/// which does not show the node, moves the focus on to its deepest shown
/// focusable ancestor.
#[test]
fn a_readers_mark_lets_a_later_ask_land_on_trust() {
    for reads in [false, true] {
        let mut rig = Rig::new();
        let root = rig.root();
        let list = rig.part(root, NONE);
        if reads {
            rig.w().reads.insert(list);
        }
        let one = rig.part(list, FOCUSABLE);
        let two = rig.part(list, FOCUSABLE);
        let card = rig.part(root, FOCUSABLE);
        let hidden = rig.part(card, FOCUSABLE);
        rig.w().skip.insert(hidden);
        rig.settle();
        rig.focus(Some(one));
        rig.settle();
        rig.focus(Some(two));
        let wanted = rig.phases.wants_frame();
        assert!(!reads || wanted, "the reader's mark asks for a frame");
        rig.focus(Some(hidden));
        let trusted = if wanted { hidden } else { two };
        assert_eq!(rig.phases.focused(), Some(trusted), "reads {reads}");
        rig.settle();
        let after = if wanted { card } else { two };
        assert_eq!(rig.phases.focused(), Some(after), "reads {reads}");
    }
}

/// A focus moved by input runs the readers it moves, as an ask does: a
/// Tab press from one child of a reader to the next runs it once, with its
/// new answer. A modal root mounted over the focus clears it, which runs
/// the reader with none; an ask for a node below the modal is refused and
/// runs nothing; and a move into the modal, outside the reader, runs
/// nothing either.
#[test]
fn a_tab_press_runs_the_reader_it_moves_and_a_refused_ask_runs_none() {
    use crate::input::{Input, Key, Modifiers, NamedKey, Pending, Text};

    let mut rig = Rig::new();
    let root = rig.root();
    let list = rig.reader(root, NONE);
    let one = rig.part(list, FOCUSABLE);
    let two = rig.part(list, FOCUSABLE);
    rig.settle();
    rig.focus(Some(one));
    assert_eq!(ran(&rig.settle()), map([(list, Some(one))]));
    let mut pending = Pending::new();
    pending.push(Input::Key {
        key: Key::Named(NamedKey::Tab),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: super::dispatch_tests::stamp(),
    });
    rig.phases.dispatch(&mut pending, rig.now);
    assert_eq!(rig.phases.focused(), Some(two), "Tab");
    let built = rig.settle();
    assert_eq!(built.iter().filter(|b| b.node == list).count(), 1, "once");
    assert_eq!(ran(&built), map([(list, Some(two))]));
    let spec = MountSpec {
        flags: NodeFlags::MODAL | NodeFlags::KEYS | NodeFlags::POINTER,
        ..MountSpec::new(KIND)
    };
    let body = Part::new(&rig.world);
    let modal = rig
        .phases
        .lease()
        .mount(None, At::End, spec, body)
        .expect("a modal root");
    rig.w().roots.push(modal);
    let inside = rig.part(modal, FOCUSABLE);
    let built = rig.settle();
    assert_eq!(
        rig.phases.focused(),
        None,
        "the modal clears a focus below it"
    );
    assert_eq!(ran(&built), map([(list, None)]));
    rig.focus(Some(one));
    assert_eq!(rig.phases.focused(), None, "refused below the modal");
    assert!(rig.settle().is_empty(), "a refused ask runs nothing");
    rig.focus(Some(inside));
    assert_eq!(rig.phases.focused(), Some(inside));
    assert!(ran(&rig.settle()).is_empty(), "outside the reader");
}

/// A seeded generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }

    fn pick(&mut self, from: &[NodeId]) -> Option<NodeId> {
        (!from.is_empty()).then(|| from[self.below(from.len())])
    }
}

/// What the core should do, kept by the test: the readers' flags with the
/// answers they last read, and the Builds owed.
#[derive(Default)]
struct Model {
    /// Each flagged node, with the answer of its last read.
    flags: HashMap<NodeId, Option<NodeId>>,
    /// The Builds owed: marked by the test, or by a move the model saw.
    owed: HashSet<NodeId>,
    /// The nodes that ever built.
    seen: HashSet<NodeId>,
    /// The focus and the pop-up hosts at the last comparison.
    focus: Option<NodeId>,
    hosts: HashMap<NodeId, NodeId>,
    /// What the ops reached, so a run that reached nothing fails.
    counts: Counts,
}

/// What a run reached: reads, those that answered a node, crossed a
/// pop-up's root to its declarer or read a dead focus, and the marks
/// a move gave, from a dead focus, and from a declaration moved with no
/// focus move.
#[derive(Debug, Default, Clone, Copy)]
struct Counts {
    reads: u32,
    answered: u32,
    crossed: u32,
    dead: u32,
    marks: u32,
    from_dead: u32,
    host_moves: u32,
}

impl Counts {
    const fn with(self, other: Self) -> Self {
        Self {
            reads: self.reads + other.reads,
            answered: self.answered + other.answered,
            crossed: self.crossed + other.crossed,
            dead: self.dead + other.dead,
            marks: self.marks + other.marks,
            from_dead: self.from_dead + other.from_dead,
            host_moves: self.host_moves + other.host_moves,
        }
    }
}

impl Model {
    /// Compare each flagged reader's answer with the core's moves: the
    /// focus moved, or a pop-up kept open was named in another node.
    fn observe(&mut self, rig: &Rig) {
        let focus = rig.phases.focused();
        let w = rig.w();
        let moved = w
            .hosts
            .iter()
            .any(|(root, host)| self.hosts.get(root).is_some_and(|old| old != host));
        self.hosts.clone_from(&w.hosts);
        if focus == self.focus && !moved {
            return;
        }
        let from_dead = self.focus.is_some_and(|old| !rig.live(old));
        let host_move = focus == self.focus;
        self.focus = focus;
        let live = |node| rig.live(node);
        let before = self.flags.len();
        self.flags.retain(|&node, &mut last| {
            if answer(&w, focus, &live, node) == last {
                return true;
            }
            if live(node) {
                self.owed.insert(node);
            }
            false
        });
        let marks = (before - self.flags.len()) as u32;
        self.counts.marks += marks;
        if from_dead {
            self.counts.from_dead += marks;
        }
        if host_move {
            self.counts.host_moves += marks;
        }
    }

    /// Each Build the frame ran must be owed, a first, a constraints
    /// reader's, or made by a row that built in it. Not held: the last two
    /// are excused whole, so an extra focus mark on a constraints reader,
    /// or on a row's content in a frame its row built, passes here; the
    /// flags still match at the check.
    fn builds(&mut self, rig: &Rig, built: &[Built]) {
        let w = rig.w();
        let rows: HashSet<NodeId> = built
            .iter()
            .map(|b| b.node)
            .filter(|node| w.made.contains_key(node))
            .collect();
        for b in built {
            let first = self.seen.insert(b.node);
            let owed = self.owed.remove(&b.node);
            let made = w
                .made
                .iter()
                .find(|(_, made)| {
                    made.child == b.node
                        || made
                            .pop
                            .is_some_and(|(root, items)| root == b.node || items.contains(&b.node))
                })
                .is_some_and(|(row, _)| rows.contains(row));
            assert!(
                first || owed || made || w.sizes.contains(&b.node),
                "a Build no mark explains: {b:?}"
            );
            if let Read::Got(got) = b.read {
                self.flags.insert(b.node, got);
                self.counts.reads += 1;
                self.counts.answered += u32::from(got.is_some());
                self.counts.crossed += u32::from(b.hop && got.is_some());
                self.counts.dead += u32::from(b.dead);
            }
        }
    }

    /// Frames and re-tests until none is wanted, then the checks: no Build
    /// owed, every flagged reader's answer the model's, and each node's
    /// flag the model's.
    fn settle(&mut self, rig: &mut Rig) {
        for _ in 0..16 {
            rig.frame();
            let built = rig.take();
            self.builds(rig, &built);
            rig.phases.rehover(rig.now);
            self.observe(rig);
            if !rig.phases.wants_frame() {
                self.check(rig);
                return;
            }
        }
        panic!("frames still wanted after 16");
    }

    fn check(&mut self, rig: &Rig) {
        self.owed.retain(|&node| rig.live(node));
        assert!(
            self.owed.is_empty(),
            "owed Builds never ran: {:?}",
            self.owed
        );
        let focus = rig.phases.focused();
        let w = rig.w();
        let live = |node| rig.live(node);
        self.flags.retain(|&node, _| live(node));
        for (&node, &last) in &self.flags {
            assert_eq!(last, answer(&w, focus, &live, node), "{node:?}'s answer");
        }
        for node in live_nodes(rig, &w) {
            let flagged = rig
                .phases
                .tree
                .table
                .node(node)
                .is_some_and(|at| at.flags().contains(NodeFlags::READS_FOCUS));
            assert_eq!(flagged, self.flags.contains_key(&node), "{node:?}'s flag");
        }
    }
}

/// The live nodes the test knows, in slot order (a seed replays).
fn live_nodes(rig: &Rig, w: &World) -> Vec<NodeId> {
    let mut nodes: Vec<NodeId> = w
        .parent
        .keys()
        .chain(w.hosts.keys())
        .chain(&w.roots)
        .copied()
        .filter(|&node| rig.live(node))
        .collect();
    nodes.sort_by_key(|node| node.index());
    nodes.dedup();
    nodes
}

/// The rows the test mounted.
struct Fixed {
    rows: Vec<NodeId>,
}

impl Fixed {
    /// Where an op mounts a node or has a Build unmount one: the live
    /// nodes but the rows (their Build keeps their children) and the
    /// pop-up roots.
    fn parents(&self, rig: &Rig, w: &World) -> Vec<NodeId> {
        live_nodes(rig, w)
            .into_iter()
            .filter(|node| !self.rows.contains(node) && !w.hosts.contains_key(node))
            .collect()
    }

    /// What an op unmounts: the live nodes but the roots, the pop-up roots
    /// and what a row's Build keeps (its child, its pop-up's items).
    fn removable(&self, rig: &Rig, w: &World) -> Vec<NodeId> {
        let kept = |node: &NodeId| {
            w.made.values().any(|made| {
                made.child == *node || made.pop.is_some_and(|(_, items)| items.contains(node))
            })
        };
        live_nodes(rig, w)
            .into_iter()
            .filter(|node| !w.roots.contains(node) && !w.hosts.contains_key(node) && !kept(node))
            .collect()
    }
}

/// One random op, logged.
#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn op(rng: &mut Rng, rig: &mut Rig, model: &mut Model, fixed: &mut Fixed, log: &mut Vec<String>) {
    let (live, parts, removable) = {
        let w = rig.w();
        (
            live_nodes(rig, &w),
            fixed.parents(rig, &w),
            fixed.removable(rig, &w),
        )
    };
    match rng.below(11) {
        0..=2 => {
            let to = if rng.chance(10) {
                None
            } else {
                rng.pick(&live)
            };
            log.push(format!("focus {to:?}"));
            rig.focus(to);
            model.observe(rig);
        }
        3 => {
            if let Some(node) = rng.pick(&removable) {
                log.push(format!("unmount {node:?}"));
                let _ = rig.phases.lease().unmount(node);
                // A re-test now and then: the fallback between frames.
                if rng.chance(30) {
                    rig.phases.rehover(rig.now);
                    model.observe(rig);
                }
            }
        }
        4 => {
            // A Part's Build unmounts one of its descendants.
            let Some(builder) = rng.pick(&parts) else {
                return;
            };
            let below: Vec<NodeId> = {
                let w = rig.w();
                removable
                    .iter()
                    .copied()
                    .filter(|&node| {
                        let mut at = node;
                        while let Some(&up) = w.parent.get(&at) {
                            if up == builder {
                                return true;
                            }
                            at = up;
                        }
                        false
                    })
                    .collect()
            };
            if let Some(node) = rng.pick(&below) {
                let first = rng.chance(50);
                log.push(format!("{builder:?} unmounts {node:?}, read first {first}"));
                rig.w().unmounts.insert(builder, (vec![node], first));
                rig.dirty(builder);
                model.owed.insert(builder);
            }
        }
        5 => {
            if let Some(parent) = rng.pick(&parts) {
                let flags = if rng.chance(70) { FOCUSABLE } else { NONE };
                let node = if rng.chance(15) {
                    let row = rig.row(parent);
                    fixed.rows.push(row);
                    row
                } else {
                    rig.part(parent, flags)
                };
                if rng.chance(50) {
                    rig.w().reads.insert(node);
                }
                log.push(format!("mount {node:?} under {parent:?}"));
            }
        }
        6 => {
            if let Some(node) = rng.pick(&live) {
                let mut w = rig.w();
                if !w.reads.remove(&node) {
                    w.reads.insert(node);
                }
                log.push(format!("reads {node:?} {}", w.reads.contains(&node)));
            }
        }
        7 => {
            if let Some(node) = rng.pick(&live) {
                log.push(format!("dirty {node:?}"));
                rig.dirty(node);
                model.owed.insert(node);
            }
        }
        8 => {
            if let Some(node) = rng.pick(&live) {
                let mut w = rig.w();
                if !w.sizes.remove(&node) {
                    w.sizes.insert(node);
                }
                log.push(format!("sizes {node:?} {}", w.sizes.contains(&node)));
            }
        }
        _ => {
            let rows: Vec<NodeId> = fixed
                .rows
                .iter()
                .copied()
                .filter(|&row| rig.live(row))
                .collect();
            if let Some(row) = rng.pick(&rows) {
                let nest = rng.chance(50);
                {
                    let mut w = rig.w();
                    let set = if nest { &mut w.nest } else { &mut w.open };
                    if !set.remove(&row) {
                        set.insert(row);
                    }
                }
                log.push(format!(
                    "{row:?} toggles {}",
                    if nest { "nest" } else { "open" }
                ));
                rig.dirty(row);
                model.owed.insert(row);
            }
        }
    }
}

/// One seed: a random tree with a second root and two rows, then steps of
/// one to four ops, each step settled and checked; what it reached.
fn run(seed: u64, log: &mut Vec<String>) -> Counts {
    let mut rng = Rng(seed);
    let mut rig = Rig::new();
    let mut model = Model::default();
    let root = rig.root();
    let body = Part::new(&rig.world);
    let other = rig
        .phases
        .lease()
        .mount(None, At::End, MountSpec::new(KIND), body)
        .expect("a second root");
    rig.w().roots.push(other);
    let mut fixed = Fixed { rows: Vec::new() };
    let mut parents = vec![root, other];
    for k in 0..12 {
        let parent = parents[rng.below(parents.len())];
        let node = if k % 6 == 5 {
            let row = rig.row(parent);
            fixed.rows.push(row);
            if rng.chance(70) {
                rig.w().open.insert(row);
            }
            row
        } else {
            let flags = if rng.chance(70) { FOCUSABLE } else { NONE };
            let node = rig.part(parent, flags);
            parents.push(node);
            node
        };
        let mut w = rig.w();
        if rng.chance(50) {
            w.reads.insert(node);
        }
        if rng.chance(15) {
            w.sizes.insert(node);
        }
    }
    model.settle(&mut rig);
    for step in 0..48 {
        log.push(format!("step {step}"));
        for _ in 0..=rng.below(4) {
            op(&mut rng, &mut rig, &mut model, &mut fixed, log);
        }
        model.settle(&mut rig);
    }
    model.counts
}

/// The model over random ops: every read answers the model's chain at its
/// time; after each step settles no Build is owed, every flagged reader's
/// last answer is the model's and each node's flag is the model's; and
/// every Build is one a mark explains. The seed and its ops are printed
/// on a failure, and the runs together must reach every case: reads that
/// answer a node, cross a pop-up's root to its declarer and read a dead
/// focus, and marks from a move, a dead focus's fallback and a moved
/// declaration.
#[test]
fn the_reads_the_builds_and_the_flags_hold_over_random_ops() {
    let mut counts = Counts::default();
    for seed in 0..64 {
        let mut log = Vec::new();
        match catch_unwind(AssertUnwindSafe(|| run(seed, &mut log))) {
            Ok(run) => counts = counts.with(run),
            Err(cause) => {
                eprintln!("seed {seed}:\n{}", log.join("\n"));
                resume_unwind(cause);
            }
        }
    }
    eprintln!("reached: {counts:?}");
    let Counts {
        reads,
        answered,
        crossed,
        dead,
        marks,
        from_dead,
        host_moves,
    } = counts;
    assert!(reads > 1000 && answered > 100, "{counts:?}");
    assert!(crossed > 0 && dead > 0, "{counts:?}");
    assert!(marks > 100 && from_dead > 0 && host_moves > 0, "{counts:?}");
}
