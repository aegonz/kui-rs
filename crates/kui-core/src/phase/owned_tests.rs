//! Owned state: a node mounted with `MountSpec::init` makes its states
//! once, at its first Build; they are freed at its unmount (a reconcile's,
//! a lease's, its own handler's or Build's, an ancestor's), with their
//! inboxes, memos and edges, and a remount makes them fresh.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use kui_records::{DeltaCapacity, FrameDelta};

use super::state::ErasedStateId;
use super::*;
use crate::cells::{Capacity, Local, RowError, RowTable};
use crate::inbox::{Inbox, Never};
use crate::input::{Event, Handled, Pending};
use crate::node::{MountSpec, NodeFlags, NodeKind, NodeRef};
use crate::slots::At;

thread_local! {
    /// What the owners did, in order.
    static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn log(entry: String) {
    LOG.with_borrow_mut(|log| log.push(entry));
}

/// The log since the last call.
fn taken() -> Vec<String> {
    LOG.with_borrow_mut(std::mem::take)
}

crate::state! {
    /// What the host names: its children's keys and their props.
    struct Shown {
        keys: Local<Vec<u64>>,
        /// Read by the host's Build: a re-run that changes no child.
        tick: Local<u64>,
        /// Added to each child's props (`key + 100 * epoch`): an unequal
        /// rebind.
        epoch: Local<u64>,
        /// The children's props are `u32`, not `u64`: a rebind to another
        /// props type, which remounts.
        alt: Local<bool>,
    }
}

crate::state! {
    /// A state an owner makes at its init.
    struct Open {
        open: Local<bool>,
        /// Read by the owner's Build: its source and its edges go with the
        /// state.
        shown: Memo<bool>,
    }
}

fn shown(rd: &Rd<'_, lane::Memo>, st: StateId<Open>) -> bool {
    *rd.local(&rd.state(st).open)
}

/// Whether `node` carries `OWNS_STATE`.
fn owns(table: &NodeTable, node: NodeId) -> bool {
    table
        .node(node)
        .is_some_and(|node| node.flags().contains(NodeFlags::OWNS_STATE))
}

/// The states the core keeps for `node`.
fn owned(phases: &Phases, node: NodeId) -> Vec<ErasedStateId> {
    let overlay = phases.tree.overlay.as_deref();
    overlay
        .and_then(|overlay| overlay.owners.get(node))
        .map(|owned| owned.iter().collect())
        .unwrap_or_default()
}

/// The kind the owners are mounted with.
const OWNER: NodeKind = NodeKind::new(3);

/// What an owner unmounts at a deadline or when it gains the focus.
#[derive(Default, Clone, Copy)]
enum Leave {
    #[default]
    Itself,
    Parent,
}

/// A node that owns an [`Open`] (two with `twice`) and reads it in Build.
#[derive(Default)]
struct Owner {
    /// Its first one.
    open: Option<StateId<Open>>,
    twice: bool,
    leave: Leave,
    /// Its Build unmounts its own node.
    leave_in_build: bool,
}

impl Body for Owner {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        let key = cx.props::<u64>().copied();
        log(format!("init {key:?}"));
        for _ in 0..if self.twice { 2 } else { 1 } {
            let made = cx
                .state(|s| Open {
                    open: s.local(false),
                    shown: s.memo(shown),
                })
                .expect("room for it");
            self.open.get_or_insert(made);
        }
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = cx.owned::<Open>(rd);
        assert_eq!(st, self.open, "the first it made");
        let open = st.map(|st| *rd.memo(&rd.state(st).shown));
        log(format!("build {open:?}"));
        if self.leave_in_build {
            let node = cx.node();
            cx.unmount(node, |_| {}).expect("unmounts itself");
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if !matches!(event, Event::Deadline { .. } | Event::FocusGained { .. }) {
            return Handled::No;
        }
        let node = cx.node();
        let lease = cx.lease();
        let gone = match self.leave {
            Leave::Itself => node,
            Leave::Parent => lease
                .nodes()
                .node(node)
                .and_then(NodeRef::parent)
                .expect("a parent"),
        };
        lease.unmount(gone).expect("unmounts");
        // Its own state stays until this returns.
        let there = self.open.and_then(|open| lease.state(open)).is_some();
        log(format!("left, its state there: {there}"));
        Handled::Yes
    }
}

/// The window's root: names an [`Owner`] for each key, mounted with
/// `init` unless `plain`.
#[derive(Default)]
struct Host {
    st: Option<StateId<Shown>>,
    plain: bool,
}

impl Body for Host {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let shown = rd.state(st);
        let _ = rd.local(&shown.tick);
        let epoch = *rd.local(&shown.epoch);
        let alt = *rd.local(&shown.alt);
        let keys = rd.local(&shown.keys);
        let spec = if self.plain {
            MountSpec::new(OWNER)
        } else {
            MountSpec::new(OWNER).init()
        };
        cx.children(|kids| {
            for &key in keys {
                let props = key + 100 * epoch;
                if alt {
                    let props = u32::try_from(props).expect("small");
                    kids.child_with(key, spec, props, Owner::default)
                } else {
                    kids.child_with(key, spec, props, Owner::default)
                }
                .expect("a mount");
            }
        });
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

fn config() -> Config {
    Config {
        nodes: 64,
        rows: 64,
        ..Config::default()
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shown>,
    /// The states before any owner's.
    base: usize,
}

impl Window {
    /// A window whose host names `keys`, past its first frame.
    fn new(keys: Vec<u64>, plain: bool) -> Self {
        taken();
        let mut phases = Phases::new(config(), || {}, Host::default());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Shown {
            keys: cx.local(keys),
            tick: cx.local(0),
            epoch: cx.local(0),
            alt: cx.local(false),
        });
        let root = lease.root();
        let host = lease.body_mut::<Host>(root).expect("the host");
        host.st = Some(st);
        host.plain = plain;
        let base = phases.state_count();
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            base,
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    /// Write the host's state, and run a frame.
    fn edit<R>(&mut self, write: impl FnOnce(&mut Shown, &mut Marks) -> R) {
        let st = self.st;
        self.phases.lease().update(st, write);
        self.frame();
    }

    fn set_keys(&mut self, keys: Vec<u64>) {
        self.edit(|shown, marks| shown.keys.set(marks, keys));
    }

    /// The host's children, in order.
    fn kids(&self) -> Vec<NodeId> {
        self.kids_of(self.phases.root())
    }

    fn kids_of(&self, node: NodeId) -> Vec<NodeId> {
        self.phases
            .nodes()
            .children(node)
            .map(|kids| kids.iter().collect())
            .unwrap_or_default()
    }

    /// `node`'s owned [`Open`].
    fn open_of(&self, node: NodeId) -> StateId<Open> {
        let owner = self.phases.body::<Owner>(node).expect("an owner");
        let open = owner.open.expect("made at its init");
        assert_eq!(owned(&self.phases, node), [ErasedStateId::from(open)]);
        open
    }

    /// Owned states in the window.
    fn owned_states(&self) -> usize {
        self.phases.state_count() - self.base
    }

    fn set_open(&mut self, node: NodeId, open: bool) {
        let id = self.open_of(node);
        self.phases
            .lease()
            .update(id, |st, marks| st.open.set(marks, open));
        self.frame();
    }

    /// Mount an owner under `parent` with `spec`, past a frame.
    fn mount(&mut self, parent: NodeId, spec: MountSpec, owner: Owner) -> NodeId {
        let node = self
            .phases
            .lease()
            .mount(Some(parent), At::End, spec, owner)
            .expect("mounts");
        self.frame();
        node
    }

    /// A plain container under the root, with no state of its own.
    fn group(&mut self) -> NodeId {
        let root = self.phases.root();
        self.phases
            .lease()
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(9)), ())
            .expect("mounts")
    }
}

/// Init runs once, before the node's first Build and with its props; a
/// re-run of the host that keeps the node, and the node's own rebuild,
/// make nothing more.
#[test]
fn init_runs_once_before_the_first_build() {
    let mut window = Window::new(vec![7], false);
    assert_eq!(taken(), ["init Some(7)", "build Some(false)"]);
    assert_eq!(window.owned_states(), 1);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    assert!(owns(window.phases.nodes(), node));
    window.edit(|shown, marks| shown.tick.edit(marks, |tick| *tick += 1));
    assert!(taken().is_empty(), "an equal child is skipped whole");
    window.set_open(node, true);
    assert_eq!(taken(), ["build Some(true)"], "its own state rebuilds it");
    assert_eq!(window.owned_states(), 1, "and makes nothing more");
}

/// An owner that looks its state up first and then names two children, the
/// state's value in their props.
struct Parent;

impl Body for Parent {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        cx.state(|s| Open {
            open: s.local(false),
            shown: s.memo(shown),
        });
    }

    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = cx.owned::<Open>(rd).expect("made at its init");
        let open = *rd.memo(&rd.state(st).shown);
        cx.children(|kids| {
            assert_eq!(kids.owned::<Open>(rd), Some(st), "in its reconcile too");
            for key in 0..2 {
                kids.child_with(key, MountSpec::new(NodeKind::new(9)), open, || ())
                    .expect("a mount");
            }
        });
    }
}

/// A Build that looks its state up before its reconcile keeps its children.
#[test]
fn a_lookup_before_the_reconcile_keeps_the_children() {
    let mut window = Window::new(Vec::new(), false);
    let root = window.phases.root();
    let spec = MountSpec::new(OWNER).init();
    let node = window
        .phases
        .lease()
        .mount(Some(root), At::End, spec, Parent)
        .expect("mounts");
    window.frame();
    let kids = window.kids_of(node);
    assert_eq!(kids.len(), 2);
    let st = window.phases.tree.overlay.as_deref().and_then(|overlay| {
        let owned = overlay.owners.get(node)?;
        owned.find::<Open>(&window.phases.states)
    });
    for open in [true, false] {
        let before = window.phases.visits();
        let st = st.expect("made at its init");
        let mut lease = window.phases.lease();
        lease.update(st, |st, marks| st.open.set(marks, open));
        window.frame();
        let visits = window.phases.visits().since(before);
        assert_eq!(visits.lane(BUILD), 1, "its children, kept, do not build");
        assert_eq!(window.kids_of(node), kids, "the same two");
    }
}

/// An owner's id finds nothing once its slot holds another owner.
#[test]
fn a_stale_owner_does_not_find_the_next_owners_states() {
    let mut window = Window::new(vec![1], false);
    let [old] = window.kids()[..] else {
        panic!("one child");
    };
    window.set_keys(vec![]);
    window.set_keys(vec![2]);
    let [new] = window.kids()[..] else {
        panic!("one child");
    };
    assert_eq!((new.index(), new == old), (old.index(), false));
    assert_eq!(owned(&window.phases, new).len(), 1);
    assert!(owned(&window.phases, old).is_empty());
}

/// A node mounted without `init` never runs it and owns nothing: the
/// control for the owed byte.
#[test]
fn a_node_mounted_without_init_owns_nothing() {
    let mut window = Window::new(vec![7], true);
    assert_eq!(taken(), ["build None"]);
    assert_eq!(window.owned_states(), 0);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    assert!(!owns(window.phases.nodes(), node));
    window.set_keys(vec![7, 8]);
    assert_eq!(taken(), ["build None"], "the new one builds, inits nothing");
}

/// A reconcile's unmount (inside the host's Build, where the reader holds
/// the states) frees the gone node's states in the same frame, with their
/// memos' edges; the kept node's stay.
#[test]
fn a_reconcile_unmount_frees_the_states_in_its_frame() {
    let mut window = Window::new(vec![1, 2], false);
    taken();
    let [one, two] = window.kids()[..] else {
        panic!("two children");
    };
    let (gone, kept) = (window.open_of(one), window.open_of(two));
    assert_eq!(window.owned_states(), 2);
    window.set_keys(vec![2]);
    assert_eq!(window.owned_states(), 1, "freed in the frame");
    assert!(
        window.phases.lease().state(gone).is_none(),
        "its id reads nothing"
    );
    assert!(
        window.phases.lease().state(kept).is_some(),
        "the kept one stays"
    );
    window.phases.check_edges().expect("the edges agree");
    window.set_open(two, true);
    assert_eq!(
        taken(),
        ["build Some(true)"],
        "the kept one still reads its own"
    );
}

/// Each init reserves the queue's room for every owned state alive, in
/// the mount's frame: an unmount of all of them at once grows nothing.
#[test]
fn the_free_queue_has_room_for_every_owned_state() {
    let mut window = Window::new(vec![1, 2, 3], false);
    assert_eq!(window.owned_states(), 3);
    assert!(window.phases.free_room() >= 3, "room for all three");
    window.set_keys(Vec::new());
    assert_eq!(window.owned_states(), 0, "all three freed");
    assert!(window.phases.free_room() >= 3, "and the room kept");
}

/// One Build unmounts one owner and mounts another: the gone one's
/// states are freed, the new one's (made in the same pass) stay and are
/// read.
#[test]
fn one_build_that_swaps_owners_keeps_the_new_owners_states() {
    let mut window = Window::new(vec![1], false);
    let [one] = window.kids()[..] else {
        panic!("one child");
    };
    let gone = window.open_of(one);
    taken();
    window.set_keys(vec![2]);
    assert_eq!(taken(), ["init Some(2)", "build Some(false)"]);
    let [two] = window.kids()[..] else {
        panic!("one child");
    };
    assert_eq!(window.owned_states(), 1);
    assert!(window.phases.lease().state(gone).is_none());
    window.phases.check_edges().expect("the edges agree");
    window.set_open(two, true);
    assert_eq!(taken(), ["build Some(true)"], "the new one reads its own");
}

/// A rebind with unequal props keeps the node: its init does not run
/// again and its states stay.
#[test]
fn an_unequal_rebind_makes_nothing_new() {
    let mut window = Window::new(vec![1], false);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    let open = window.open_of(node);
    taken();
    window.edit(|shown, marks| shown.epoch.set(marks, 1));
    assert_eq!(window.kids(), [node], "kept");
    assert!(
        !taken().iter().any(|entry| entry.starts_with("init")),
        "no init at a rebind"
    );
    assert_eq!(window.owned_states(), 1);
    assert_eq!(window.open_of(node), open, "the same state");
}

/// A rebind to another props type unmounts the node and mounts a new one
/// at the same key in the same Build: the old states go, the new node
/// makes its own.
#[test]
fn a_rebind_to_another_props_type_makes_fresh_states() {
    let mut window = Window::new(vec![1], false);
    let [old] = window.kids()[..] else {
        panic!("one child");
    };
    let gone = window.open_of(old);
    taken();
    window.edit(|shown, marks| shown.alt.set(marks, true));
    assert_eq!(
        taken(),
        ["init None", "build Some(false)"],
        "u32 props: no u64"
    );
    let [new] = window.kids()[..] else {
        panic!("one child");
    };
    assert_ne!(new, old);
    assert_eq!(window.owned_states(), 1);
    assert!(window.phases.lease().state(gone).is_none());
    assert_ne!(window.open_of(new), gone);
    window.phases.check_edges().expect("the edges agree");
}

/// A lease's unmount frees them at once (no reader is alive), the
/// subtree's included.
#[test]
fn a_lease_unmount_frees_the_states_at_once() {
    let mut window = Window::new(vec![1, 2, 3], false);
    let kids = window.kids();
    let opens: Vec<_> = kids.iter().map(|&node| window.open_of(node)).collect();
    assert_eq!(window.owned_states(), 3);
    let mut lease = window.phases.lease();
    lease.unmount(kids[1]).expect("unmounts");
    assert!(lease.state(opens[1]).is_none(), "its id reads nothing");
    assert!(lease.state(opens[0]).is_some(), "the others stay");
    assert_eq!(window.owned_states(), 2, "freed before any frame");
    window.phases.check_edges().expect("the edges agree");

    let group = window.group();
    for _ in 0..2 {
        window.mount(group, MountSpec::new(OWNER).init(), Owner::default());
    }
    assert_eq!(window.owned_states(), 4);
    window.phases.lease().unmount(group).expect("unmounts");
    assert_eq!(window.owned_states(), 2, "with the subtree");
    window.phases.check_edges().expect("the edges agree");
}

/// A node whose own deadline handler unmounts it (its body is out of the
/// tree as it goes) frees its states once the body comes back.
#[test]
fn a_node_that_unmounts_itself_at_a_deadline_frees_its_states() {
    let mut window = Window::new(vec![1, 2], false);
    let [one, _] = window.kids()[..] else {
        panic!("two children");
    };
    let gone = window.open_of(one);
    taken();
    let now = Instant::now();
    assert!(window.phases.lease().arm_deadline(one, Some(now)));
    window
        .phases
        .dispatch(&mut Pending::new(), now + Duration::from_millis(1));
    assert_eq!(taken(), ["left, its state there: true"]);
    assert_eq!(window.kids().len(), 1, "it unmounted itself");
    assert_eq!(window.owned_states(), 1, "its state went with it");
    assert!(window.phases.lease().state(gone).is_none());
    window.phases.check_edges().expect("the edges agree");
}

/// The same through the plain delivery: a node that unmounts itself when
/// it gains the focus.
#[test]
fn a_node_that_unmounts_itself_on_focus_frees_its_states() {
    let mut window = Window::new(vec![], false);
    let root = window.phases.root();
    let spec = MountSpec {
        flags: NodeFlags::FOCUSABLE,
        ..MountSpec::new(OWNER).init()
    };
    let node = window.mount(root, spec, Owner::default());
    assert_eq!(window.owned_states(), 1);
    window.phases.lease().focus(Some(node));
    window.phases.dispatch(&mut Pending::new(), Instant::now());
    assert!(!window.phases.nodes().contains(node), "it unmounted itself");
    assert_eq!(window.owned_states(), 0);
    window.phases.check_edges().expect("the edges agree");
}

/// A node mounted in the slot an owner left owns nothing of it, whether
/// the owner's body was in the tree as it went or running.
#[test]
fn a_node_in_a_gone_owners_slot_owns_nothing() {
    for by_itself in [false, true] {
        let mut window = Window::new(vec![], false);
        let root = window.phases.root();
        let owner = window.mount(root, MountSpec::new(OWNER).init(), Owner::default());
        assert_eq!(owned(&window.phases, owner).len(), 1);
        if by_itself {
            let now = Instant::now();
            assert!(window.phases.lease().arm_deadline(owner, Some(now)));
            window
                .phases
                .dispatch(&mut Pending::new(), now + Duration::from_millis(1));
        } else {
            window.phases.lease().unmount(owner).expect("unmounts");
        }
        taken();
        let plain = window.mount(root, MountSpec::new(OWNER), Owner::default());
        assert_eq!(plain.index(), owner.index(), "the slot was reused");
        assert!(owned(&window.phases, plain).is_empty());
        assert_eq!(taken(), ["build None"]);
        window.phases.lease().unmount(plain).expect("unmounts");
        assert_eq!(window.owned_states(), 0);
    }
}

/// A handler that unmounts its own parent: one walk meets an owner whose
/// body is in the tree and the handler's, whose body is out. Both are
/// freed, none twice.
#[test]
fn a_handler_that_unmounts_its_parent_frees_every_owner() {
    let mut window = Window::new(vec![], false);
    let group = window.group();
    let spec = MountSpec {
        flags: NodeFlags::FOCUSABLE,
        ..MountSpec::new(OWNER).init()
    };
    let leaver = window.mount(
        group,
        spec,
        Owner {
            leave: Leave::Parent,
            ..Owner::default()
        },
    );
    window.mount(group, MountSpec::new(OWNER).init(), Owner::default());
    assert_eq!(window.owned_states(), 2);
    taken();
    window.phases.lease().focus(Some(leaver));
    window.phases.dispatch(&mut Pending::new(), Instant::now());
    assert_eq!(taken(), ["left, its state there: true"]);
    assert!(!window.phases.nodes().contains(group), "the parent went");
    assert_eq!(window.owned_states(), 0, "both owners' states");
    window.phases.check_edges().expect("the edges agree");
}

/// A Build that unmounts its own node (its body out of the tree): its
/// states are freed in that frame.
#[test]
fn a_build_that_unmounts_its_own_node_frees_its_states() {
    let mut window = Window::new(vec![], false);
    let root = window.phases.root();
    let node = window.mount(
        root,
        MountSpec::new(OWNER).init(),
        Owner {
            leave_in_build: true,
            ..Owner::default()
        },
    );
    assert_eq!(taken(), ["init None", "build Some(false)"]);
    assert!(!window.phases.nodes().contains(node), "it unmounted itself");
    assert_eq!(window.owned_states(), 0, "in the same frame");
    window.phases.check_edges().expect("the edges agree");
}

/// An owner unmounted before its first Build never inits and owns
/// nothing; a node mounted without `init` in the slot it left inherits
/// no owed init.
#[test]
fn an_owner_gone_before_its_first_build_makes_nothing() {
    let mut window = Window::new(vec![], false);
    let root = window.phases.root();
    let mut lease = window.phases.lease();
    let early = lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(OWNER).init(),
            Owner::default(),
        )
        .expect("mounts");
    lease.unmount(early).expect("unmounts");
    let plain = lease
        .mount(Some(root), At::End, MountSpec::new(OWNER), Owner::default())
        .expect("mounts");
    assert_eq!(plain.index(), early.index(), "the slot was reused");
    window.frame();
    assert_eq!(taken(), ["build None"], "no init, for either");
    assert_eq!(window.owned_states(), 0);
}

/// A remount (the key goes and comes back) makes the states fresh: the
/// old ones were freed, and `make` runs again.
#[test]
fn a_remount_makes_fresh_states() {
    let mut window = Window::new(vec![1], false);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    window.set_open(node, true);
    taken();
    window.set_keys(vec![]);
    assert_eq!(window.owned_states(), 0);
    window.set_keys(vec![1]);
    assert_eq!(taken(), ["init Some(1)", "build Some(false)"], "fresh");
    assert_eq!(window.owned_states(), 1);
}

/// An inbox given to an owned state is closed at the owner's unmount.
#[test]
fn an_owned_states_inbox_is_closed_at_the_unmount() {
    let mut window = Window::new(vec![1], false);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    let open = window.open_of(node);
    let (inbox, tx) = Inbox::<u64>::new(window.phases.changes(), 8, Never);
    window.phases.lease().own_inbox(inbox, open, |_, _, _| {});
    assert!(tx.push(1).is_ok(), "open while the state lives");
    window.set_keys(vec![]);
    assert!(tx.push(2).is_err(), "closed with the state");
}

/// A row table given to an owned state is closed at the owner's unmount.
#[test]
fn an_owned_states_row_table_is_closed_at_the_unmount() {
    let mut window = Window::new(vec![1], false);
    let [node] = window.kids()[..] else {
        panic!("one child");
    };
    let open = window.open_of(node);
    let RowTable {
        tx,
        feed,
        slots: _slots,
        worker: _worker,
    } = RowTable::<u64>::new(window.phases.changes(), Capacity::new(8, 2), 2);
    window
        .phases
        .lease()
        .own_row_table(feed, open, |_: &mut Open, _, _, _| {});
    let mut keys = Vec::new();
    assert_eq!(
        tx.extend(&[1], &mut keys),
        Ok(()),
        "open while the state lives"
    );
    assert_eq!(keys.len(), 1, "the row's key");
    window.set_keys(vec![]);
    assert_eq!(
        tx.upsert(keys[0], 2),
        Err(RowError::Closed),
        "closed with the state"
    );
}

/// `OWNS_STATE` is the core's: a mount's spec cannot set it, and
/// `set_flags` neither sets nor clears it.
#[test]
fn owns_state_is_set_by_the_core_alone() {
    let mut window = Window::new(vec![1], false);
    let [owner] = window.kids()[..] else {
        panic!("one child");
    };
    let root = window.phases.root();
    let mut lease = window.phases.lease();
    let spec = MountSpec {
        flags: NodeFlags::OWNS_STATE,
        ..MountSpec::new(OWNER)
    };
    let plain = lease.mount(Some(root), At::End, spec, ()).expect("mounts");
    assert!(!owns(lease.nodes(), plain));
    lease
        .set_flags(plain, NodeFlags::OWNS_STATE)
        .expect("flags");
    assert!(!owns(lease.nodes(), plain));
    lease.set_flags(owner, NodeFlags::NONE).expect("flags");
    assert!(owns(lease.nodes(), owner));
}

/// Two states at one init are both kept, found by type and freed.
#[test]
fn every_state_an_init_makes_is_freed() {
    taken();
    let mut phases = Phases::new(config(), || {}, ());
    let root = phases.root();
    let base = phases.state_count();
    let node = phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(OWNER).init(),
            Owner {
                twice: true,
                ..Owner::default()
            },
        )
        .expect("mounts");
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
    assert_eq!(phases.state_count(), base + 2);
    assert_eq!(owned(&phases, node).len(), 2);
    assert_eq!(
        taken(),
        ["init None", "build Some(false)"],
        "no props: not a reconcile's"
    );
    phases.lease().unmount(node).expect("unmounts");
    assert_eq!(phases.state_count(), base);
}

/// A body that makes `count` states of no cell at its init.
struct Maker {
    count: usize,
    made: usize,
}

impl Body for Maker {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        for _ in 0..self.count {
            if cx.state(|_| ()).is_some() {
                self.made += 1;
            }
        }
    }
}

/// Mount a [`Maker`] and run a frame: the states it left in the window.
fn make(count: usize) -> usize {
    let mut phases = Phases::new(config(), || {}, ());
    let root = phases.root();
    let base = phases.state_count();
    let maker = Maker { count, made: 0 };
    let node = phases
        .lease()
        .mount(Some(root), At::End, MountSpec::new(OWNER).init(), maker)
        .expect("mounts");
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
    let made = phases.body::<Maker>(node).expect("a maker").made;
    assert_eq!(phases.state_count(), base + made);
    assert_eq!(owned(&phases, node).len(), made);
    made
}

/// More than `MAX_OWNED` states at one init stop a debug build.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "states at its init")]
fn a_fifth_state_stops_a_debug_build() {
    make(MAX_OWNED + 1);
}

/// In a release build the fifth is refused: nothing is made for it.
#[cfg(not(debug_assertions))]
#[test]
fn a_fifth_state_is_refused_in_a_release_build() {
    assert_eq!(make(MAX_OWNED + 1), MAX_OWNED);
}

/// The core keeps the ids of every state an init makes, whatever the body
/// does with them: a body that keeps none frees them all.
#[test]
fn the_states_of_a_body_that_keeps_no_id_are_freed() {
    assert_eq!(make(MAX_OWNED), MAX_OWNED);
    let mut phases = Phases::new(config(), || {}, ());
    let root = phases.root();
    let base = phases.state_count();
    let maker = Maker { count: 3, made: 0 };
    let node = phases
        .lease()
        .mount(Some(root), At::End, MountSpec::new(OWNER).init(), maker)
        .expect("mounts");
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
    assert_eq!(phases.state_count(), base + 3);
    phases.lease().unmount(node).expect("unmounts");
    assert_eq!(phases.state_count(), base);
    assert!(owned(&phases, node).is_empty());
}

/// `OwnedStateLeaks` keeps the states of an unmounted owner: the count
/// that the frees bring back to its base catches it.
#[cfg(feature = "mutants")]
#[test]
fn owned_state_leaks_is_caught() {
    let left = |plant: bool| {
        let mut window = Window::new(vec![1, 2], false);
        if plant {
            window
                .phases
                .plant_popup(super::PopupMutant::OwnedStateLeaks);
        }
        window.set_keys(vec![]);
        window.owned_states()
    };
    assert_eq!(left(false), 0);
    assert_eq!(left(true), 2, "planted: the states outlive their nodes");
}
