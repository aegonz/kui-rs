//! The keyed reconcile: a Build names its children by key and props, and
//! an equal child is skipped whole (design rule 4), unless the same Build
//! names its children too (**Nesting**).
//!
//! [`BuildCx::children`] runs a closure whose [`Kids::child`] calls name the
//! node's children in order, each by a key and its props (`P: PartialEq`):
//! - a key the node had, with the same body and props types, keeps its
//!   child. Equal props are a skip: nothing at the child runs, nor below
//!   it unless this Build names its children too (**Nesting**).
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
//! **Nesting.** A reconcile can name its last child's children in turn
//! ([`Kids::nest`]), to any depth, so one Build names a subtree in one
//! depth-first pass (a declarative builder). The skip is then narrower: a
//! nested child's children are named by the Build that names it, so they
//! are compared every time that Build runs, equal or not. Only a child
//! that names its own children in its own Build (a component) skips its
//! subtree when its props are equal.
//!
//! **The walk.** The old children not yet named stay in sibling order
//! after the last one named, so the next is at a cursor. A key there, or
//! at the sibling after it, is found without a lookup: the second case is
//! a removal, and the skipped child goes behind the unnamed ones. Any other
//! key (a move, or a new one) is looked up in a scratch index the window
//! keeps for each nesting depth, built once per reconcile over the unnamed
//! children and keeping its capacity, so a warm reconcile allocates
//! nothing. A new key at the cursor therefore builds it: an insert, or a
//! swap of neighbours, costs O(the unnamed children) once.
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

use kui_types::ImeSnapshotLocal;

use super::cx::{BuildCx, Rd};
use super::edges::Edges;
use super::lane::{self, Lane};
use super::popups::Naming;
use super::seat::seated_mut;
use super::state::{State, StateId};
use super::{
    Body, CursorCx, EventCx, InitCx, MeasureCx, PaintCx, Phases, PlaceCx, PropsCx, SemanticsCx,
    TextInputCx, Tree, seal,
};
use crate::input::{CursorIcon, Event, Handled};
use crate::layout::{BoxProps, Hints, ParentData, Size};
use crate::node::{
    LaneBits, MountSpec, NodeError, NodeFlags, NodeId, NodeKind, NodeRef, NodeTable, RecordReserve,
    Unmounted,
};
use crate::slots::At;
use crate::visits::Visits;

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
    /// Every reconcile names its children with the window's last stamp,
    /// not its own: a nested reconcile's index build un-names the children
    /// the reconcile around it named (the stamp the nesting replaced).
    SharedStamp,
}

/// Props that are never equal.
///
/// A child bound with them re-runs its props lanes at every reconcile of
/// its parent. For a payload that cannot be compared, which should be
/// rare: the repository's gates count every use against a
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
    /// The stamp of the index build after which it was named
    /// ([`Kids::stamp`]; 0: none).
    named: u32,
}

/// A scratch index: the unnamed children of one reconcile, by key.
type Index = HashMap<u64, NodeId, BuildHasherDefault<KeyHasher>>;

/// The window's keys and scratch indexes.
#[derive(Default)]
pub(crate) struct Keyed {
    /// By slot: the reconcile's child there, its key and when it was named.
    slots: Vec<Slot>,
    /// By nesting depth ([`Kids::nest`]): during a reconcile at that depth
    /// that looked a key up, each unnamed child, by key. Empty between
    /// reconciles; each keeps its capacity. A child named after the build
    /// stays in it, stamped instead ([`Slot::named`]): one store, not a
    /// hash removal, for each child the walk finds in place.
    pool: Vec<Index>,
    /// Index builds so far.
    builds: u64,
    /// The last stamp an index build took. Each build takes the next, so
    /// the reconciles live at once, one a depth, hold distinct stamps; a
    /// stamp marks only its own reconcile's children, which no other live
    /// one shares (they are another node's). Past half the range when an
    /// outermost reconcile starts, every slot's stamp is cleared and it
    /// starts again at 0, so it never wraps while one is live.
    stamp: u32,
    #[cfg(feature = "mutants")]
    mutant: Option<ReconcileMutant>,
}

/// `node`'s key in `slots`, if a reconcile mounted it: a node mounted
/// otherwise in a slot a reconcile's child left has none.
fn key_in(slots: &[Slot], node: NodeId) -> Option<u64> {
    slots
        .get(node.index() as usize)
        .filter(|slot| slot.owner == node.generation())
        .map(|slot| slot.key)
}

impl Keyed {
    pub(super) fn key(&self, node: NodeId) -> Option<u64> {
        key_in(&self.slots, node)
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

    /// An outermost reconcile starts: none is live, so the stamps may
    /// start again.
    fn begin(&mut self) {
        if self.stamp > u32::MAX / 2 {
            for slot in &mut self.slots {
                slot.named = 0;
            }
            self.stamp = 0;
        }
    }

    /// Build the index at `depth` over the unnamed children, `first` and
    /// its next siblings; returns its stamp. The half of the range left
    /// after [`Self::begin`] outlasts one outermost reconcile: each
    /// reconcile builds one index at most and nests once at most in each
    /// child it names, all of them mounted at its end, so it and the ones
    /// nested in it build at most 1 + [`NodeTable::MAX_NODES`].
    fn index(&mut self, table: &NodeTable, depth: usize, first: NodeId) -> u32 {
        self.builds += 1;
        self.stamp = self.stamp.wrapping_add(1);
        debug_assert_ne!(self.stamp, 0, "the stamps wrapped in one reconcile");
        if self.pool.len() <= depth {
            self.pool.resize_with(depth + 1, Index::default);
        }
        let index = &mut self.pool[depth];
        index.clear();
        let mut next = Some(first);
        while let Some(node) = next {
            if let Some(key) = key_in(&self.slots, node) {
                index.insert(key, node);
            }
            next = table.node(node).and_then(NodeRef::next_sibling);
        }
        self.stamp
    }

    /// `node` is named by the reconcile whose index build took `stamp`.
    fn name(&mut self, node: NodeId, stamp: u32) {
        let stamp = self.planted_stamp(stamp);
        if let Some(slot) = self.slots.get_mut(node.index() as usize) {
            slot.named = stamp;
        }
    }

    /// Whether the index whose build took `stamp` may give `node` out: it
    /// is still the child the index was built over, and was not named
    /// since.
    fn unnamed(&self, node: NodeId, stamp: u32) -> bool {
        let stamp = self.planted_stamp(stamp);
        self.slots
            .get(node.index() as usize)
            .is_some_and(|slot| slot.owner == node.generation() && slot.named != stamp)
    }

    /// A reconcile's `stamp`, with a planted bug.
    #[cfg(feature = "mutants")]
    fn planted_stamp(&self, stamp: u32) -> u32 {
        if self.mutant == Some(ReconcileMutant::SharedStamp) {
            self.stamp
        } else {
            stamp
        }
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_stamp(&self, stamp: u32) -> u32 {
        stamp
    }

    /// `equal`, and the lanes `mask` re-runs, with a planted bug.
    #[cfg(feature = "mutants")]
    const fn planted(&self, equal: bool, mask: u8) -> (bool, u8) {
        match self.mutant {
            None => (equal, mask),
            Some(ReconcileMutant::EqualityIgnored) => (false, mask),
            Some(ReconcileMutant::EqualityInverted) => (!equal, mask),
            Some(ReconcileMutant::MaskDrops(lane)) => (equal, mask & !(1 << lane)),
            Some(ReconcileMutant::SharedStamp) => (equal, mask),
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
    pub fn children<R>(&mut self, name: impl FnOnce(&mut Kids<'_>) -> R) -> R {
        let mut kids = self.kids();
        let named = name(&mut kids);
        kids.finish();
        named
    }

    /// [`Self::children`] as a value, for a builder that keeps it: the
    /// reconcile of the node's children, which ends when it is dropped,
    /// unmounting the children it did not name (not reported; see
    /// [`Self::children_with`]).
    #[must_use = "a reconcile dropped at once names no child, so unmounts them all"]
    pub fn kids(&mut self) -> Kids<'_> {
        let node = self.node;
        self.reconcile(node, None)
    }

    /// [`Self::children`], reporting each node it unmounts to `removed`,
    /// children before their parent: the old child of a key whose body or
    /// props type changed, and the subtrees of the children not named.
    pub fn children_with<R>(
        &mut self,
        removed: impl FnMut(Unmounted),
        name: impl FnOnce(&mut Kids<'_>) -> R,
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
        name: impl FnOnce(&mut Kids<'_>) -> R,
    ) -> R {
        let mut kids = self.reconcile(parent, Some(&mut removed));
        let named = name(&mut kids);
        kids.finish();
        named
    }

    /// An outermost reconcile of `parent`'s children.
    fn reconcile<'k>(
        &'k mut self,
        parent: NodeId,
        removed: Option<&'k mut dyn FnMut(Unmounted)>,
    ) -> Kids<'k> {
        self.tree.keyed.begin();
        Kids {
            tree: &mut *self.tree,
            edges: &mut *self.edges,
            visits: &mut *self.visits,
            gone: &mut *self.gone,
            text: self.text.as_deref_mut(),
            building: self.node,
            parent,
            prev: None,
            nested: false,
            stamp: 0,
            depth: 0,
            removed,
        }
    }
}

/// How a reconcile named a child ([`Kids::child_named`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Named {
    /// A new child, mounted with the spec given: no child of its key had
    /// its body and props types.
    Mounted,
    /// The old child, bound to equal props: a skip.
    Kept,
    /// The old child, bound to unequal props: the lanes whose last run
    /// read them run.
    Rebound,
}

/// A reconcile of a node's children ([`BuildCx::children`]). It ends
/// when it is dropped, unmounting the children it did not name; a panic
/// that unwinds past it ends it without that.
pub struct Kids<'k> {
    tree: &'k mut Tree,
    edges: &'k mut Edges,
    visits: &'k mut Visits,
    gone: &'k mut Vec<NodeId>,
    text: Option<&'k mut super::text::WindowText>,
    /// The node whose Build runs: its body is out of the tree.
    building: NodeId,
    parent: NodeId,
    /// The last child named: the unnamed old children follow it.
    prev: Option<NodeId>,
    /// A reconcile was nested in `prev` ([`Self::nest`]).
    nested: bool,
    /// The stamp its index build took, which marks the children it named
    /// since (0: no index built).
    stamp: u32,
    /// The reconciles it is nested in: its index's depth.
    depth: usize,
    removed: Option<&'k mut dyn FnMut(Unmounted)>,
}

impl Kids<'_> {
    /// Name the next child: `key`'s, bound to `props`, made by `make` if
    /// the node has no child of that key with a `B` bound to a `P`. A
    /// new child is a plain node (kind 0, no flags, reserve, rows or
    /// segment). With no segment it is never painted: a child that draws
    /// declares one through [`Self::child_with`] and
    /// [`crate::node::MountSpec::segment`].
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
        let mut named = Named::Kept;
        self.name(
            key,
            || MountSpec::new(NodeKind::new(0)),
            props,
            make,
            &mut named,
        )
    }

    /// [`Self::child`], mounting a new child with `spec`. A child that is
    /// kept keeps its spec: change its flags and reserve through
    /// [`Self::set_flags`] and [`Self::set_reserve`].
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
        let mut named = Named::Kept;
        self.name(key, move || spec, props, make, &mut named)
    }

    /// [`Self::child_with`], also giving the child `data` for this
    /// reconcile's parent's layout, and saying how the child was named:
    /// mounted with `spec`, kept with equal props, or rebound to unequal
    /// ones. A builder whose children's flags and reserve follow their
    /// props applies them only on a rebind: a mount took them from its
    /// spec, and an equal child's are as they were.
    ///
    /// The data follows [`Self::set_parent_data`]'s rule (data that
    /// differs runs the parent's Measure and Place; equal data runs
    /// nothing), whether the child was mounted, kept or rebound. It is
    /// written here, where the child is in hand, so a builder's child pays
    /// no second lookup of its node for it (F-369).
    ///
    /// # Errors
    ///
    /// As [`crate::node::NodeTable::mount`], when it mounts; the data is
    /// not written then.
    ///
    /// # Panics
    ///
    /// When `key` names the building node ([`BuildCx::children_of`]).
    pub fn child_named<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        spec: MountSpec,
        props: P,
        data: ParentData,
        make: impl FnOnce() -> B,
    ) -> Result<(NodeId, Named), NodeError> {
        let mut named = Named::Kept;
        let node = self.name(key, move || spec, props, make, &mut named)?;
        self.tree.give_data(node, Some(self.parent), data);
        Ok((node, named))
    }

    /// [`Self::child_named`], taking full [`Hints`] (`data` and optional
    /// [`BoxProps`]). When `!hints.has_box` and the child has no stored box,
    /// the box check is a single byte and index test.
    ///
    /// # Errors
    ///
    /// As [`crate::node::NodeTable::mount`], when it mounts.
    ///
    /// # Panics
    ///
    /// When `key` names the building node ([`BuildCx::children_of`]).
    pub fn child_named_hints<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        spec: MountSpec,
        props: P,
        hints: Hints,
        make: impl FnOnce() -> B,
    ) -> Result<(NodeId, Named), NodeError> {
        let mut named = Named::Kept;
        let node = self.name(key, move || spec, props, make, &mut named)?;
        self.tree.give_data(node, Some(self.parent), hints.data);
        self.tree
            .give_box(node, Some(self.parent), hints.has_box, hints.boxp);
        Ok((node, named))
    }

    /// Name a child for [`Self::child`], [`Self::child_with`] and
    /// [`Self::child_named`], writing how into `named` (left as it is for
    /// an equal child). The spec is made only on a mount: a kept child, a
    /// reconcile's usual case, makes none (a [`MountSpec`] is 32 bytes,
    /// past what a call passes in registers).
    ///
    /// Always inlined into all three, and `named` is an out-parameter, so
    /// [`Self::child`] and [`Self::child_with`], whose `named` is a local
    /// they drop, keep the return types they had before `Named` existed,
    /// and measure the same on `core/reconcile_10k_equal` (+0.01 %, inside
    /// the spread). There, a field storing the `Named` cost each child
    /// about 2 instructions (+1.45 %), and returning it in the `Result`
    /// about 3 (+2.2 %; its spare values likely carry the `Result`'s tag,
    /// so it is never dead).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn name<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        spec: impl FnOnce() -> MountSpec,
        props: P,
        make: impl FnOnce() -> B,
        named: &mut Named,
    ) -> Result<NodeId, NodeError> {
        let props = match self.take(key) {
            Some(node) if node == self.building => panic!(
                "a Build cannot name its own node ({node:?}, key {key}) in a reconcile: its body \
                 is out of the tree while it builds (BuildCx::children_of)"
            ),
            Some(node) => match self.rebind::<B, P>(node, props, named) {
                Ok(()) => {
                    self.prev = Some(node);
                    self.nested = false;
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
        let tree = &mut *self.tree;
        let bound = Bound {
            body: make(),
            props,
            mask: Cell::new(0),
        };
        let bound = tree.seat(bound);
        let node = tree.mount(Some(parent), at, spec(), bound)?;
        tree.keyed.set(node, key);
        self.prev = Some(node);
        self.nested = false;
        *named = Named::Mounted;
        Ok(node)
    }

    /// Where the next child goes: after the last one named.
    fn after(&self) -> At {
        self.prev.map_or(At::Start, At::After)
    }

    /// Name `node` (it should be a child named in this pass) the window's
    /// newest key home when `on`, or drop it when not
    /// ([`super::Lease::set_key_home`], F-932): a main scroll names its
    /// frame each time it builds, and a scroll that is not main drops its
    /// own. On, the first naming in a window may make its cold side (one
    /// allocation, once); off it never does, and costs a load and up to
    /// [`super::MAX_KEY_HOMES`] compares.
    pub fn set_key_home(&mut self, node: NodeId, on: bool) {
        self.tree.name_key_home(node, on);
    }

    /// The reconcile of `child`'s children, nested in this one: its calls
    /// name them as [`Self::child`] names this node's, and it ends when it
    /// is dropped, unmounting the children it did not name (reported as
    /// this reconcile's are). Those children belong to it: `child`'s own
    /// Build must not reconcile them too, or each reconcile unmounts what
    /// the other named.
    ///
    /// # Panics
    ///
    /// When `child` is not the child this reconcile named last, or a
    /// reconcile was nested in it already (a second would unmount what the
    /// first named): so two reconciles are never over one node's children
    /// in one Build, at once or in turn, and a
    /// nested child is below this reconcile's parent, so a Build a rebind
    /// marks runs as [`BuildCx::children_of`] says for that parent's
    /// children (in this pass, below the building node).
    #[must_use = "a reconcile dropped at once names no child, so unmounts them all"]
    pub fn nest(&mut self, child: NodeId) -> Kids<'_> {
        assert!(
            self.prev == Some(child) && !self.nested,
            "a reconcile nests only in the child it named last, once ({child:?}; last {:?}, \
             nested: {})",
            self.prev,
            self.nested
        );
        self.nested = true;
        Kids {
            tree: &mut *self.tree,
            edges: &mut *self.edges,
            visits: &mut *self.visits,
            gone: &mut *self.gone,
            text: self.text.as_deref_mut(),
            building: self.building,
            parent: child,
            prev: None,
            nested: false,
            stamp: 0,
            depth: self.depth + 1,
            removed: self
                .removed
                .as_mut()
                .map(|removed| &mut **removed as &mut dyn FnMut(Unmounted)),
        }
    }

    /// Name a pop-up of the building node, its owner ([`crate::overlay`]):
    /// a table root of its own in the overlay band, kept by `key` among
    /// the owner's pop-ups (not among this reconcile's children, whose
    /// cursor it leaves as it is), bound to `props` as [`Self::child`]
    /// binds a child, with a body made by `make` at its mount. Returns the
    /// root and the reconcile of its content, which ends when it is
    /// dropped, as [`Self::nest`]'s does; `None` while the pop-up is
    /// dismissed and a Build of its owner has not skipped it once since
    /// (the latch: it stays closed, and its content is not named).
    ///
    /// The root is mounted with `mount` and the core's own: the overlay
    /// band, [`NodeFlags::POINTER`] for [`crate::overlay::Hits::Block`],
    /// [`NodeFlags::MODAL`] and [`NodeFlags::KEYS`] for a modal one, and one
    /// row, its descendants hanging from it: the placement, which the core
    /// writes, with the pop-up's enter and exit
    /// ([`crate::overlay::Motion`]) drawn on it. The root's body writes none
    /// of its rows. Its build depth is its owner's
    /// plus one, so its content builds after its owner in a frame. The
    /// panel is its first child: the root's body measures it (at most the
    /// window less the margins) and places it at its origin; the core
    /// places the root's content beside the anchor. A pop-up named again
    /// with other placement rules or another anchor is placed afresh; with
    /// another tier (its own, or the one a pop-up it is declared in raises
    /// it to), hit rule or modal flag it mounts a new root, as it does when
    /// the pop-up it is declared in mounted a new root after it on its
    /// tier, so it never sits under that one.
    ///
    /// The building node's Build must name its pop-ups each time it runs,
    /// each once: one it does not name closes when the Build ends, its root
    /// inert, playing its [`crate::overlay::PopupSpec::exit`]; with none to
    /// play it is hidden in that frame and unmounts at the re-test after it
    /// (naming one twice stops a debug build). Its content may build once
    /// more in that frame, with the state that closed it. The content of a
    /// closing pop-up declares none. A pop-up named from the content of another
    /// takes at least that one's tier. The root's own
    /// Build must not reconcile its children, or each reconcile unmounts
    /// what the other named. Its anchor must not be inside its own content:
    /// placing the root moves such an anchor, and the pass never settles.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::mount`], when it mounts; [`NodeError::PopupsFull`]
    /// past [`crate::overlay::MAX_POPUPS`] open (a debug build stops).
    #[must_use = "a reconcile dropped at once names no child, so unmounts the pop-up's content"]
    pub fn portal<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        key: u64,
        spec: crate::overlay::PopupSpec,
        mount: MountSpec,
        props: P,
        make: impl FnOnce() -> B,
    ) -> Result<Option<(NodeId, Kids<'_>)>, NodeError> {
        let (owner, host) = (self.building, self.parent);
        // Content of a fading pop-up declares nothing: it is not rebuilt
        // for its exit, and a write that rebuilds it opens no submenu.
        if self.tree.in_fading_root(host) {
            return Ok(None);
        }
        let props = match self.tree.name_popup((owner, host), key, spec) {
            Naming::Closed => return Ok(None),
            Naming::Kept(root) => match self.rebind::<B, P>(root, props, &mut Named::Kept) {
                Ok(()) => return Ok(Some((root, self.portal_kids(root)))),
                Err(props) => {
                    self.tree.forget_popup(root);
                    self.unmount_quiet(root);
                    props
                }
            },
            Naming::Remount(old) => {
                self.unmount_quiet(old);
                props
            }
            Naming::New => props,
        };
        // A full table makes room by ending its oldest fade at once, so a
        // quick reopen is never refused for fades.
        if let Some(old) = self.tree.evictable_popup() {
            self.tree.forget_popup(old);
            self.unmount_quiet(old);
        }
        let bound = Bound {
            body: make(),
            props,
            mask: Cell::new(0),
        };
        let bound = self.tree.seat(bound);
        let root = self
            .tree
            .mount_popup((owner, host), key, spec, mount, bound)?;
        Ok(Some((root, self.portal_kids(root))))
    }

    /// The node whose children this reconcile names: the node a pop-up
    /// named here ([`Self::portal`]) is declared in.
    #[must_use]
    pub const fn parent(&self) -> NodeId {
        self.parent
    }

    pub(super) const fn tree_mut(&mut self) -> &mut Tree {
        self.tree
    }

    /// The first state of type `S` the building node made at its init
    /// ([`Body::init`]): the same in every reconcile nested in its Build.
    /// Records no edge, as [`Rd::state`] records none. `None` when it made
    /// none (or it was removed). Before a reconcile, or in a Build that runs
    /// none, ask [`BuildCx::owned`]: a reconcile dropped with no child named
    /// unmounts them all.
    #[must_use]
    pub fn owned<S: State>(&self, rd: &Rd<'_, lane::Build>) -> Option<StateId<S>> {
        self.tree.owned(self.building, rd)
    }

    /// The reconcile of a pop-up root's content, at the next index depth.
    fn portal_kids(&mut self, root: NodeId) -> Kids<'_> {
        Kids {
            tree: &mut *self.tree,
            edges: &mut *self.edges,
            visits: &mut *self.visits,
            gone: &mut *self.gone,
            text: self.text.as_deref_mut(),
            building: self.building,
            parent: root,
            prev: None,
            nested: false,
            stamp: 0,
            depth: self.depth + 1,
            removed: self
                .removed
                .as_mut()
                .map(|removed| &mut **removed as &mut dyn FnMut(Unmounted)),
        }
    }

    /// Unmount a pop-up's old root, reported to no one: it is not a child
    /// of this reconcile's parent.
    fn unmount_quiet(&mut self, root: NodeId) {
        self.tree
            .unmount(
                self.edges,
                self.visits,
                self.gone,
                self.text.as_deref_mut(),
                root,
                |_| {},
            )
            .expect("a mounted pop-up root unmounts");
    }

    /// The flags fixed at mount ([`NodeFlags::AT_MOUNT`]) a child named
    /// here with `spec` takes. A rebind keeps the ones its node was
    /// mounted with, so a builder checks that new props still give them.
    #[must_use]
    pub fn fixed_at_mount(&self, spec: MountSpec) -> NodeFlags {
        self.tree.table.fixed_flags(self.parent, spec)
    }

    /// Replace `node`'s flags, as [`BuildCx::set_flags`] does: for a child
    /// just named whose flags follow its props.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_flags`].
    pub fn set_flags(&mut self, node: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        self.tree.set_flags(node, flags)
    }

    /// Give `node` `data` for its parent's layout, as
    /// [`BuildCx::set_parent_data`] does: a change runs the parent's
    /// Measure and Place this frame. Returns the old data.
    ///
    /// # Errors
    ///
    /// [`NodeError::Stale`] when `node` is not mounted.
    pub fn set_parent_data(
        &mut self,
        node: NodeId,
        data: ParentData,
    ) -> Result<ParentData, NodeError> {
        self.tree.set_parent_data(node, data)
    }

    /// Give `node` node-level [`BoxProps`], as [`BuildCx::set_box_props`] does.
    ///
    /// # Errors
    ///
    /// [`NodeError::Stale`] when `node` is not mounted.
    pub fn set_box_props(&mut self, node: NodeId, boxp: BoxProps) -> Result<BoxProps, NodeError> {
        self.tree.set_box_props(node, boxp)
    }

    /// Replace `node`'s record reserve, as [`BuildCx::set_reserve`] does.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_reserve`].
    pub fn set_reserve(
        &mut self,
        node: NodeId,
        reserve: RecordReserve,
    ) -> Result<RecordReserve, NodeError> {
        self.tree.set_reserve(node, reserve)
    }

    /// The first unnamed old child.
    fn cursor(&self) -> Option<NodeId> {
        let table = &self.tree.table;
        match self.prev {
            None => table.children(self.parent)?.first(),
            Some(prev) => table.node(prev)?.next_sibling(),
        }
    }

    /// The unnamed old child keyed `key`, now right after the last one
    /// named; `None` when there is none.
    fn take(&mut self, key: u64) -> Option<NodeId> {
        let at = self.cursor()?;
        let tree = &mut *self.tree;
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
            tree.move_to(at, At::End, self.visits)
                .expect("a child moves among its siblings");
            self.claim(next);
            return Some(next);
        }
        if self.stamp == 0 {
            let Tree { table, keyed, .. } = &mut *self.tree;
            self.stamp = keyed.index(table, self.depth, at);
        }
        let (stamp, keyed) = (self.stamp, &mut self.tree.keyed);
        let found = keyed.pool[self.depth]
            .remove(&key)
            .filter(|&node| keyed.unnamed(node, stamp))?;
        let after = self.after();
        self.tree
            .move_to(found, after, self.visits)
            .expect("a child moves among its siblings");
        Some(found)
    }

    /// `node` is named: stamped, so the index no longer gives it out.
    fn claim(&mut self, node: NodeId) {
        if self.stamp != 0 {
            self.tree.keyed.name(node, self.stamp);
        }
    }

    /// Bind `node` to `props`: equal, a skip (`named` left as it is,
    /// [`Named::Kept`]); unequal, its masked lanes dirty (`named` set to
    /// [`Named::Rebound`]). `Err(props)` when it is not a `B` bound to a
    /// `P`.
    ///
    /// Always inlined, into `name` and `portal`: in `name` it runs once per
    /// named child per re-run, and a call costs each child about 23
    /// instructions (`core/reconcile_10k_equal`, +16 % when the cursor
    /// lookup tipped it out of line).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn rebind<B: Body, P: PartialEq + Send + 'static>(
        &mut self,
        node: NodeId,
        props: P,
        named: &mut Named,
    ) -> Result<(), P> {
        let tree = &mut *self.tree;
        let body = tree.bodies[node.index() as usize].as_deref_mut();
        let Some(bound) = body.and_then(seated_mut::<Bound<B, P>>) else {
            return Err(props);
        };
        self.visits.compare();
        let (equal, mask) = tree.keyed.planted(bound.props == props, bound.mask.get());
        if equal {
            self.visits.skip();
            return Ok(());
        }
        bound.props = props;
        tree.dirty_all(node, LaneBits::from_bits(mask));
        // Once one rebind set the flag, the rest of the frame's skip the
        // lookup.
        if !tree.cursor_rebound {
            note_cursor_rebind(tree, node);
        }
        *named = Named::Rebound;
        Ok(())
    }

    fn unmount(&mut self, node: NodeId) {
        let removed = &mut self.removed;
        let report = |gone: Unmounted| {
            if let Some(removed) = removed {
                removed(gone);
            }
        };
        self.tree
            .unmount(
                self.edges,
                self.visits,
                self.gone,
                self.text.as_deref_mut(),
                node,
                report,
            )
            .expect("a mounted child unmounts");
    }
}

impl Kids<'_> {
    /// End the reconcile: unmount the children it did not name, and empty
    /// its index.
    fn end(&mut self) {
        while let Some(node) = self.cursor() {
            self.unmount(node);
        }
        if self.stamp != 0 {
            self.tree.keyed.pool[self.depth].clear();
        }
    }

    /// [`Self::end`], on a return the caller knows is no unwind.
    fn finish(mut self) {
        self.end();
        // It holds only borrows and copies: nothing is leaked.
        std::mem::forget(self);
    }
}

impl Drop for Kids<'_> {
    /// End the reconcile (unmount the children it did not name, empty its
    /// index), unless a panic unwinds (the Build stopped mid-way). A
    /// reconcile that named every old child and built no index has nothing
    /// to end, so it does not ask (a global atomic load).
    fn drop(&mut self) {
        if self.stamp == 0 && self.cursor().is_none() {
            return;
        }
        if std::thread::panicking() {
            return;
        }
        self.end();
    }
}

/// A reconcile's child: its body, the props it is bound to, and the lanes
/// whose last run read them. Each lane clears its own bit as it starts and
/// [`Rd::props`] sets it, so the mask is exact for each lane's last run.
/// Its handler reads them too ([`EventCx::props`]), untracked.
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

/// After an unequal rebind: when `node` has `CURSOR`, the next hover re-test
/// asks for the cursor again ([`Tree`]'s `cursor_rebound`). Out of line and
/// not generic, so the inlined `rebind` stays small.
#[inline(never)]
fn note_cursor_rebind(tree: &mut Tree, node: NodeId) {
    tree.cursor_rebound = tree
        .table
        .node(node)
        .is_some_and(|node| node.flags().contains(NodeFlags::CURSOR));
}

// As for a seat's ([`super::seat`]): no method of the trait is left out.
#[deny(clippy::missing_trait_methods)]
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
        if cx.is_recheck() {
            // A recheck changes nothing: the mask its reads set is dropped.
            let mask = Cell::new(self.mask.get() & !(1 << lane::Paint::BIT));
            let Self { body, props, .. } = self;
            body.paint(&rd.with_props(props, &mask), cx);
            return;
        }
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
        let Self { body, props, .. } = self;
        cx.with_props(&*props, |cx| body.event(cx, event))
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        self.body.cursor(&cx.with_props(&self.props))
    }

    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        self.body.text_input(&cx.with_props(&self.props))
    }

    fn init(&mut self, cx: &mut InitCx<'_>) {
        let Self { body, props, .. } = self;
        cx.with_props(&*props, |cx| body.init(cx));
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
