//! The keyed reconcile: a Build names its children by key and props, and
//! an equal child is skipped whole (design rule 4).
//!
//! [`BuildCx::children`] runs a closure whose [`Kids::child`] calls name the
//! node's children in order, each by a key and its props (`P: PartialEq`):
//! - a key the node had, with the same body and props types, keeps its
//!   child. Equal props are a skip: nothing at the child or below it runs.
//!   Unequal props replace the old ones and re-run the child's lanes whose
//!   last run read them ([`Rd::props`] sets the lane's bit in the child's
//!   props mask), and only those, at once: the child is deeper than its
//!   parent, so its Build, if it read them, still runs in this pass;
//! - a new key, or another body or props type, mounts a new child (the old
//!   one of that key is unmounted first);
//! - the children the call did not name are unmounted when it returns.
//!
//! The node's Measure and Place run when its child list changes (a mount,
//! an unmount or a reorder), since the children's sizes and order feed
//! them: every change goes through the tree's mount, unmount and move,
//! which mark them.
//!
//! **The walk.** The old children not yet named stay in sibling order
//! after the last one named, so the next is at a cursor. A key there, or
//! at the sibling after it, is found without a lookup: the second case is
//! a removal, and the skipped child goes behind the unnamed ones. Any other
//! key (a move, or a new one) is looked up in a scratch index the window
//! keeps, built once per reconcile over the unnamed children and keeping
//! its capacity, so a warm reconcile allocates nothing. A new key at the
//! cursor therefore builds it: an insert, or a swap of neighbours, costs
//! O(the unnamed children) once.
//!
//! **Cost.** A parent that re-runs compares each child it names: one
//! compare a child ([`crate::visits::Visits::compares`]), and one skip a
//! child found equal ([`crate::visits::Visits::skips`]). One child's data
//! that reaches it through a source it reads itself (its state's cell, or
//! its props) is written without re-running the parent, which is how a
//! list of 100,000 children stays O(1) a change.
//!
//! **Keys** are `u64`s and should be unique among a parent's children; a
//! key named twice in one call mounts a new child the second time.

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::cx::{BuildCx, Rd};
use super::lane::{self, Lane};
use super::{Body, EventCx, MeasureCx, PaintCx, Phases, PlaceCx, PropsCx, SemanticsCx, Tree, seal};
use crate::input::{CursorIcon, Event, Handled, Point};
use crate::layout::Size;
use crate::node::{LaneBits, MountSpec, NodeError, NodeId, NodeKind, NodeRef, Unmounted};
use crate::slots::At;

/// A planted reconcile bug (`mutants`), for the incremental oracle's tests.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReconcileMutant {
    /// Every rebind is unequal: each child named re-runs its masked lanes.
    EqualityIgnored,
    /// The compare is inverted: an equal rebind re-runs its masked lanes
    /// and an unequal one is skipped.
    EqualityInverted,
    /// An unequal rebind leaves lane `.0` out, though the child's last run
    /// there read its props.
    MaskDrops(u8),
}

/// Props that are never equal.
///
/// A child bound with them re-runs its props lanes at every reconcile of
/// its parent. For a payload that cannot be compared, which should be
/// rare: the gates (`scripts/v2-gates.sh`) count every use against a
/// ceiling, 0 now.
pub struct AlwaysRebuild<T>(pub T);

impl<T> PartialEq for AlwaysRebuild<T> {
    /// Never.
    fn eq(&self, _other: &Self) -> bool {
        false
    }
}

/// splitmix64's finish: every bit of a key reaches the bits the index's
/// table reads.
#[derive(Default)]
pub(crate) struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        let mut x = self.0;
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
        }
    }

    fn write_u64(&mut self, key: u64) {
        self.0 = key;
    }
}

/// A node slot's reconcile data.
#[derive(Clone, Copy, Default)]
struct Slot {
    /// The key of the child a reconcile mounted in the slot.
    key: u64,
    /// That child's generation: the key is its own and no later
    /// occupant's (0: no reconcile mounted one here).
    owner: u32,
    /// The index build during which it was named ([`Keyed::stamp`]; 0:
    /// none).
    named: u32,
}

/// The window's keys and scratch index.
#[derive(Default)]
pub(crate) struct Keyed {
    /// By slot: the reconcile's child there, its key and when it was named.
    slots: Vec<Slot>,
    /// During a reconcile that looked a key up: each unnamed child, by
    /// key. Empty between reconciles. A child named after the build stays
    /// in it, stamped instead ([`Slot::named`]): one store, not a hash
    /// removal, for each child the walk finds in place.
    index: HashMap<u64, NodeId, BuildHasherDefault<KeyHasher>>,
    /// Index builds so far.
    builds: u64,
    /// The last index build's stamp, 1 to `u32::MAX` once one ran: past
    /// the last, every slot's stamp is cleared and it starts again at 1.
    stamp: u32,
    #[cfg(feature = "mutants")]
    mutant: Option<ReconcileMutant>,
}

impl Keyed {
    /// `node`'s key, if a reconcile mounted it: a node mounted otherwise
    /// in a slot a reconcile's child left has none.
    fn key(&self, node: NodeId) -> Option<u64> {
        self.slots
            .get(node.index() as usize)
            .filter(|slot| slot.owner == node.generation())
            .map(|slot| slot.key)
    }

    fn set(&mut self, node: NodeId, key: u64) {
        let index = node.index() as usize;
        if self.slots.len() <= index {
            self.slots.resize(index + 1, Slot::default());
        }
        self.slots[index] = Slot {
            key,
            owner: node.generation(),
            named: 0,
        };
    }

    /// A new index build: the next stamp.
    fn next_build(&mut self) {
        self.builds += 1;
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for slot in &mut self.slots {
                slot.named = 0;
            }
            self.stamp = 1;
        }
    }

    /// `node` is named, during the reconcile whose index is built.
    fn name(&mut self, node: NodeId) {
        if let Some(slot) = self.slots.get_mut(node.index() as usize) {
            slot.named = self.stamp;
        }
    }

    /// Whether the index may give `node` out: it is still the child the
    /// index was built over, and was not named since.
    fn unnamed(&self, node: NodeId) -> bool {
        self.slots
            .get(node.index() as usize)
            .is_some_and(|slot| slot.owner == node.generation() && slot.named != self.stamp)
    }

    /// `equal`, and the lanes `mask` re-runs, with a planted bug.
    #[cfg(feature = "mutants")]
    const fn planted(&self, equal: bool, mask: u8) -> (bool, u8) {
        match self.mutant {
            None => (equal, mask),
            Some(ReconcileMutant::EqualityIgnored) => (false, mask),
            Some(ReconcileMutant::EqualityInverted) => (!equal, mask),
            Some(ReconcileMutant::MaskDrops(lane)) => (equal, mask & !(1 << lane)),
        }
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted(&self, equal: bool, mask: u8) -> (bool, u8) {
        (equal, mask)
    }
}

impl Phases {
    /// Index builds so far: the keyed reconciles that looked a key up
    /// (the bars' count; see `reconcile`).
    #[doc(hidden)]
    pub const fn index_builds(&self) -> u64 {
        self.tree.keyed.builds
    }

    /// Plant `mutant` on the reconcile (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_reconcile(&mut self, mutant: ReconcileMutant) {
        self.tree.keyed.mutant = Some(mutant);
    }
}

impl BuildCx<'_> {
    /// Reconcile the node's children: `name` names them in order through
    /// [`Kids::child`]; the children it does not name are unmounted when it
    /// returns. The reconcile owns every child of the node: one mounted
    /// otherwise ([`Self::mount`]) is never kept, so is unmounted. See the
    /// module (`reconcile`) for what each child costs.
    pub fn children<R>(&mut self, name: impl FnOnce(&mut Kids<'_, '_>) -> R) -> R {
        self.children_with(|_| {}, name)
    }

    /// [`Self::children`], reporting each node it unmounts to `removed`,
    /// children before their parent: the old child of a key whose body or
    /// props type changed, and the subtrees of the children not named.
    pub fn children_with<R>(
        &mut self,
        removed: impl FnMut(Unmounted),
        name: impl FnOnce(&mut Kids<'_, '_>) -> R,
    ) -> R {
        self.children_of(self.node, removed, name)
    }

    /// [`Self::children_with`] for `parent`'s children: for a Build that
    /// keeps another node's children, as the structure verbs
    /// ([`Self::mount`]) do for any node. A `parent` that is not mounted
    /// has no child to keep, and every [`Kids::child`] is refused.
    ///
    /// When `parent` is neither the building node nor below it, a child
    /// may have built this frame already. A rebind that re-runs its Build
    /// then defers that Build to the next frame, counted, and stops a
    /// debug build unless `Config::strict_phase_writes` is off (F-153).
    ///
    /// # Panics
    ///
    /// When `name` names the building node itself, a child of `parent`:
    /// its body is out of the tree while it builds, so it cannot be kept.
    pub fn children_of<R>(
        &mut self,
        parent: NodeId,
        mut removed: impl FnMut(Unmounted),
        name: impl FnOnce(&mut Kids<'_, '_>) -> R,
    ) -> R {
        let mut kids = Kids {
            cx: self,
            parent,
            prev: None,
            indexed: false,
            removed: &mut removed,
        };
        let named = name(&mut kids);
        kids.finish();
        named
    }
}

/// A reconcile of a node's children ([`BuildCx::children`]).
pub struct Kids<'k, 'a> {
    cx: &'k mut BuildCx<'a>,
    parent: NodeId,
    /// The last child named: the unnamed old children follow it.
    prev: Option<NodeId>,
    /// The scratch index holds the unnamed children.
    indexed: bool,
    removed: &'k mut dyn FnMut(Unmounted),
}

impl Kids<'_, '_> {
    /// Name the next child: `key`'s, bound to `props`, made by `make` if
    /// the node has no child of that key with a `B` bound to a `P`. A
    /// new child is a plain node (kind 0, no flags, reserve or rows); see
    /// [`Self::child_with`].
    ///
    /// # Errors
    ///
    /// As [`crate::node::NodeTable::mount`], when it mounts.
    pub fn child<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        props: P,
        make: impl FnOnce() -> B,
    ) -> Result<NodeId, NodeError> {
        self.child_with(key, MountSpec::new(NodeKind::new(0)), props, make)
    }

    /// [`Self::child`], mounting a new child with `spec`. A child that is
    /// kept keeps its spec: change it through the node's `BuildCx`.
    ///
    /// # Errors
    ///
    /// As [`crate::node::NodeTable::mount`], when it mounts.
    ///
    /// # Panics
    ///
    /// When `key` names the building node ([`BuildCx::children_of`]).
    pub fn child_with<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        spec: MountSpec,
        props: P,
        make: impl FnOnce() -> B,
    ) -> Result<NodeId, NodeError> {
        let props = match self.take(key) {
            Some(node) if node == self.cx.node => panic!(
                "a Build cannot name its own node ({node:?}, key {key}) in a reconcile: its body \
                 is out of the tree while it builds (BuildCx::children_of)"
            ),
            Some(node) => match self.rebind::<B, P>(node, props) {
                Ok(()) => {
                    self.prev = Some(node);
                    return Ok(node);
                }
                Err(props) => {
                    self.unmount(node);
                    props
                }
            },
            None => props,
        };
        let (parent, at) = (self.parent, self.after());
        let tree = &mut *self.cx.tree;
        let bound = Bound {
            body: make(),
            props,
            mask: Cell::new(0),
        };
        let node = tree.mount(Some(parent), at, spec, Box::new(bound))?;
        tree.keyed.set(node, key);
        self.prev = Some(node);
        Ok(node)
    }

    /// Where the next child goes: after the last one named.
    fn after(&self) -> At {
        self.prev.map_or(At::Start, At::After)
    }

    /// The first unnamed old child.
    fn cursor(&self) -> Option<NodeId> {
        let table = &self.cx.tree.table;
        match self.prev {
            None => table.children(self.parent)?.first(),
            Some(prev) => table.node(prev)?.next_sibling(),
        }
    }

    /// The unnamed old child keyed `key`, now right after the last one
    /// named; `None` when there is none.
    fn take(&mut self, key: u64) -> Option<NodeId> {
        let at = self.cursor()?;
        let tree = &mut *self.cx.tree;
        if tree.keyed.key(at) == Some(key) {
            self.claim(at);
            return Some(at);
        }
        let next = tree.table.node(at).and_then(NodeRef::next_sibling);
        if let Some(next) = next
            && tree.keyed.key(next) == Some(key)
        {
            // `at` was removed, or comes later: it goes behind the
            // unnamed ones.
            tree.move_to(at, At::End)
                .expect("a child moves among its siblings");
            self.claim(next);
            return Some(next);
        }
        if !self.indexed {
            self.index(at);
        }
        let keyed = &mut self.cx.tree.keyed;
        let found = keyed
            .index
            .remove(&key)
            .filter(|&node| keyed.unnamed(node))?;
        let after = self.after();
        self.cx
            .tree
            .move_to(found, after)
            .expect("a child moves among its siblings");
        Some(found)
    }

    /// Index the unnamed children, from `first` on.
    fn index(&mut self, first: NodeId) {
        let Tree { table, keyed, .. } = &mut *self.cx.tree;
        keyed.index.clear();
        keyed.next_build();
        let mut next = Some(first);
        while let Some(node) = next {
            if let Some(key) = keyed.key(node) {
                keyed.index.insert(key, node);
            }
            next = table.node(node).and_then(NodeRef::next_sibling);
        }
        self.indexed = true;
    }

    /// `node` is named: stamped, so the index no longer gives it out.
    fn claim(&mut self, node: NodeId) {
        if self.indexed {
            self.cx.tree.keyed.name(node);
        }
    }

    /// Bind `node` to `props`: equal, a skip; unequal, its masked lanes
    /// dirty. `Err(props)` when it is not a `B` bound to a `P`.
    fn rebind<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        node: NodeId,
        props: P,
    ) -> Result<(), P> {
        let tree = &mut *self.cx.tree;
        let body: Option<&mut dyn Any> = tree.bodies[node.index() as usize]
            .as_deref_mut()
            .map(|body| body as &mut dyn Any);
        let Some(bound) = body.and_then(|body| body.downcast_mut::<Bound<B, P>>()) else {
            return Err(props);
        };
        self.cx.visits.compare();
        let (equal, mask) = tree.keyed.planted(bound.props == props, bound.mask.get());
        if equal {
            self.cx.visits.skip();
            return Ok(());
        }
        bound.props = props;
        tree.dirty_all(node, LaneBits::from_bits(mask));
        Ok(())
    }

    fn unmount(&mut self, node: NodeId) {
        let BuildCx {
            tree,
            edges,
            visits,
            gone,
            ..
        } = &mut *self.cx;
        tree.unmount(edges, visits, gone, node, &mut *self.removed)
            .expect("a mounted child unmounts");
    }

    /// Unmount the children the call did not name, and empty the index.
    fn finish(&mut self) {
        while let Some(node) = self.cursor() {
            self.unmount(node);
        }
        if self.indexed {
            self.cx.tree.keyed.index.clear();
        }
    }
}

/// A reconcile's child: its body, the props it is bound to, and the lanes
/// whose last run read them. Each lane clears its own bit as it starts and
/// [`Rd::props`] sets it, so the mask is exact for each lane's last run.
pub(crate) struct Bound<B, P> {
    body: B,
    props: P,
    mask: Cell<u8>,
}

impl<B, P> Bound<B, P> {
    /// Lane `L` starts: its bit leaves the mask until it reads the props.
    fn enter<L: Lane>(&self) {
        self.mask.set(self.mask.get() & !(1 << L::BIT));
    }
}

impl<B: Body, P: PartialEq + Send + 'static> Body for Bound<B, P> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self.enter::<lane::Build>();
        let Self { body, props, mask } = self;
        body.build(&rd.with_props(props, mask), cx);
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.enter::<lane::Measure>();
        self.body
            .measure(&rd.with_props(&self.props, &self.mask), cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        self.enter::<lane::Place>();
        let Self { body, props, mask } = self;
        body.place(&rd.with_props(props, mask), cx);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.enter::<lane::Paint>();
        let Self { body, props, mask } = self;
        body.paint(&rd.with_props(props, mask), cx);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.enter::<lane::Props>();
        let Self { body, props, mask } = self;
        body.props(&rd.with_props(props, mask), cx);
    }

    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, cx: &mut SemanticsCx) {
        self.enter::<lane::Semantics>();
        let Self { body, props, mask } = self;
        body.semantics(&rd.with_props(props, mask), cx);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        self.body.event(cx, event)
    }

    fn cursor(&self, size: Size, local: Point) -> Option<CursorIcon> {
        self.body.cursor(size, local)
    }

    fn bound_body(&self, _: seal::Hidden) -> Option<&dyn Any> {
        Some(&self.body)
    }

    fn bound_body_mut(&mut self, _: seal::Hidden) -> Option<&mut dyn Any> {
        Some(&mut self.body)
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
