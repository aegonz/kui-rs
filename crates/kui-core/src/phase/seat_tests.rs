//! A body's box goes to the next body of its type (`pool`, `seat`); its
//! value never outlives its node, and a new node's never shows the old
//! one's.

use std::sync::Arc;
use std::time::Instant;

use kui_records::{DeltaCapacity, FrameDelta};

use super::*;
use crate::cells::Local;
use crate::input::{Event, Handled, Pending};
use crate::node::{MountSpec, NodeFlags, NodeKind};
use crate::slots::At;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

const PLAIN: MountSpec = MountSpec::new(NodeKind::new(1));

/// Who unmounts a [`Holder`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaves {
    /// Someone else.
    No,
    /// Its own Build.
    InBuild,
    /// Its own handler, as it gains the focus.
    OnFocus,
}

/// Holds what must go with its node.
struct Holder {
    held: Arc<()>,
    builds: u32,
    leaves: Leaves,
}

impl Holder {
    fn new(held: &Arc<()>, leaves: Leaves) -> Self {
        Self {
            held: Arc::clone(held),
            builds: 0,
            leaves,
        }
    }
}

impl Body for Holder {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.builds += 1;
        if self.leaves == Leaves::InBuild {
            let node = cx.node();
            cx.unmount(node, |_| {}).expect("unmounts itself");
            assert!(Arc::strong_count(&self.held) > 1, "it is still here");
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if self.leaves != Leaves::OnFocus || !matches!(event, Event::FocusGained { .. }) {
            return Handled::No;
        }
        let node = cx.node();
        cx.lease().unmount(node).expect("unmounts itself");
        assert!(Arc::strong_count(&self.held) > 1, "it is still here");
        Handled::Yes
    }
}

crate::state! {
    /// The keys the root names.
    struct Keys {
        keys: Local<Vec<u64>>,
    }
}

/// Names a [`Holder`] for each key.
struct Names {
    st: Option<StateId<Keys>>,
    held: Arc<()>,
}

impl Body for Names {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(st) = self.st else {
            return;
        };
        let keys = rd.local(&rd.state(st).keys);
        cx.children(|kids| {
            for &key in keys {
                kids.child_with(key, PLAIN, key, || Holder::new(&self.held, Leaves::No))
                    .expect("a mount");
            }
        });
    }
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
}

impl Window {
    fn new(root: impl Body) -> Self {
        let mut window = Self {
            phases: Phases::new(Config::default(), || {}, root),
            delta: FrameDelta::with_capacity(DELTA),
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn mount(&mut self, spec: MountSpec, body: impl Body) -> NodeId {
        let root = self.phases.root();
        self.phases
            .lease()
            .mount(Some(root), At::End, spec, body)
            .expect("mounts")
    }

    /// Where `node`'s [`Holder`] is in memory.
    fn at(&self, node: NodeId) -> *const Holder {
        self.phases.body::<Holder>(node).expect("a holder")
    }
}

/// A lease's unmount drops the body at once; the next of its type takes
/// its box, starting fresh.
#[test]
fn a_lease_unmount_drops_the_body_and_the_next_takes_its_box() {
    let held = Arc::new(());
    let mut window = Window::new(());
    let one = window.mount(PLAIN, Holder::new(&held, Leaves::No));
    window.frame();
    let at = window.at(one);
    assert_eq!(window.phases.body::<Holder>(one).expect("one").builds, 1);
    window.phases.lease().unmount(one).expect("unmounts");
    assert_eq!(Arc::strong_count(&held), 1, "dropped with its node");
    let two = window.mount(PLAIN, Holder::new(&held, Leaves::No));
    assert_eq!(window.at(two), at, "in the same box");
    assert_eq!(window.phases.body::<Holder>(two).expect("two").builds, 0);
    window.frame();
    let two = window
        .phases
        .lease()
        .body_mut::<Holder>(two)
        .expect("two")
        .builds;
    assert_eq!(two, 1, "its own builds alone");
}

/// A reconcile's child: its body and its props are dropped in the frame
/// that stops naming it, and a new child of the type takes the box.
#[test]
fn a_reconcile_unmount_drops_the_body_in_its_frame() {
    let held = Arc::new(());
    let mut window = Window::new(Names {
        st: None,
        held: Arc::clone(&held),
    });
    let root = window.phases.root();
    let mut lease = window.phases.lease();
    let st = lease.insert_state(|cx| Keys {
        keys: cx.local(vec![1, 2]),
    });
    lease.body_mut::<Names>(root).expect("the root").st = Some(st);
    lease.dirty(root, LaneBits::from_bits(1 << BUILD));
    window.frame();
    assert_eq!(Arc::strong_count(&held), 4, "two children's");
    let kids = |window: &Window| -> Vec<NodeId> {
        let kids = window.phases.nodes().children(root).expect("mounted");
        kids.iter().collect()
    };
    let first = window.at(kids(&window)[0]);
    let set = |window: &mut Window, keys: Vec<u64>| {
        let mut lease = window.phases.lease();
        lease.update(st, |st, marks| st.keys.set(marks, keys));
        window.frame();
    };
    set(&mut window, vec![2]);
    assert_eq!(Arc::strong_count(&held), 3, "the first one's dropped");
    set(&mut window, vec![2, 3]);
    let third = kids(&window)[1];
    assert_eq!(window.at(third), first, "in the first one's box");
    assert_eq!(window.phases.body::<Holder>(third).expect("it").builds, 1);
}

/// A body whose own Build or handler unmounts its node is dropped once
/// that is done, and its box used again.
#[test]
fn a_body_that_unmounts_its_own_node_is_dropped_when_it_is_done() {
    let held = Arc::new(());
    let mut window = Window::new(());
    let one = window.mount(PLAIN, Holder::new(&held, Leaves::InBuild));
    let at = window.at(one);
    window.frame();
    assert!(!window.phases.nodes().contains(one));
    assert_eq!(Arc::strong_count(&held), 1, "dropped in its frame");

    let spec = MountSpec {
        flags: NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let two = window.mount(spec, Holder::new(&held, Leaves::OnFocus));
    assert_eq!(window.at(two), at, "in the same box");
    window.frame();
    window.phases.lease().focus(Some(two));
    window.phases.dispatch(&mut Pending::new(), Instant::now());
    assert!(!window.phases.nodes().contains(two));
    assert_eq!(Arc::strong_count(&held), 1, "dropped in its dispatch");
    let three = window.mount(PLAIN, Holder::new(&held, Leaves::No));
    assert_eq!(window.at(three), at, "and again");
}

/// The window's end drops the bodies it holds, and its spare boxes drop
/// nothing a second time.
#[test]
fn the_windows_end_drops_each_body_once() {
    let held = Arc::new(());
    let mut window = Window::new(());
    let one = window.mount(PLAIN, Holder::new(&held, Leaves::No));
    window.mount(PLAIN, Holder::new(&held, Leaves::No));
    window.phases.lease().unmount(one).expect("unmounts");
    assert_eq!(Arc::strong_count(&held), 2);
    drop(window);
    assert_eq!(Arc::strong_count(&held), 1);
}
