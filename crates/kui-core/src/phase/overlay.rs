//! The pop-up layer's side of the lease: what a pop-up's host does from
//! outside a handler, and the state a node owns.
//!
//! A node's deadline, armed here for a node the caller names, as a handler
//! arms its own with
//! [`EventCx::arm_deadline`](super::EventCx::arm_deadline) (a toast host
//! arms its toast's expiry when it shows it). The table, its firing order
//! and its clearing live with the input (`dispatch.rs`, "Deadlines").
//!
//! **Owned state** (the "remember" hook): a node mounted with
//! [`MountSpec::init`](crate::node::MountSpec::init) runs its body's
//! [`Body::init`] once, at its first Build and before it, where
//! [`InitCx::state`] makes the states it owns. The Build loop reads the
//! owed byte on the entry line it already writes before each Build, so a
//! node without it pays one load. The body keeps the ids inline
//! ([`Owned`]) and reports them through [`Body::owned`]; at the unmount of
//! a node with [`NodeFlags::OWNS_STATE`] the core reads them before the
//! body drops and removes those states as [`Lease::remove_state`] does
//! (their inboxes, memos and edges go with them): after the frame's
//! layout passes for an unmount by a Build's reconcile, which cannot free
//! them where it unmounts (the reader holds the states while a body
//! builds), and at once for a lease's or a handler's.

use std::any::Any;
use std::time::Instant;

use super::lane::Lane;
use super::memo::Memos;
use super::state::{ErasedStateId, Freed, Owned, StateCx, StateId, States};
use super::{Body, EventCx, Lease, Phases, Rd, State, Tree};
use crate::input::Step;
use crate::node::{NodeFlags, NodeId};
use crate::overlay::Reason;

/// A planted pop-up layer bug (`mutants`), so the pop-up flows' tests can
/// show that their checks catch it. Never planted outside them.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PopupMutant {
    /// A node's deadline fires at the first dispatch after its arming,
    /// input or none, not at its own instant: a tooltip shows before its
    /// delay.
    DeadlineFiresAtNow,
    /// The states of an unmounted owner are never removed: they outlive
    /// the node.
    OwnedStateLeaks,
    /// A pop-up's root takes build depth 0, not its owner's plus one: its
    /// content builds before its owner, whose rebind then defers it.
    PortalBuildsFirst,
    /// An owner's Build never closes the pop-ups it stopped naming.
    PortalNotSwept,
    /// A dismissed pop-up's inert root still takes hits.
    ClosingTakesHits,
    /// The anchor pass skips a frame whose only change is a scroll (a new
    /// offset epoch): a pop-up lags its scrolled anchor.
    AnchorPassIgnoresEpoch,
    /// A FULL frame skips the placement rows of unmoved pop-ups, which no
    /// body's Props writes again.
    FullFrameDropsPlacement,
    /// A new pop-up's root goes last among the roots, whatever its tier.
    TierIgnored,
    /// A pop-up re-declared with other placement rules keeps the side the
    /// old rules chose.
    StickyOnRedeclare,
    /// The anchor pass marks the root's Measure when it places it.
    PlaceRemeasures,
    /// The anchor pass delivers a dismissal it finds itself, inside the
    /// frame, not at the next dispatch.
    DismissFiredInFrame,
    /// A pop-up owed a dismissal stays drawn until its dismissal unmounts
    /// it (its placement row is not hidden).
    OwedStaysDrawn,
    /// A placement writes the row at rest, dropping the pose a motion drew.
    PutDropsMotion,
}

#[cfg(feature = "mutants")]
pub(super) use PopupMutant as Planted;

/// The mutants' names, which compile to nothing without the feature.
#[cfg(not(feature = "mutants"))]
#[derive(Debug, Clone, Copy)]
pub(super) enum Planted {
    DeadlineFiresAtNow,
    OwnedStateLeaks,
    PortalBuildsFirst,
    PortalNotSwept,
    ClosingTakesHits,
    AnchorPassIgnoresEpoch,
    FullFrameDropsPlacement,
    TierIgnored,
    StickyOnRedeclare,
    PlaceRemeasures,
    DismissFiredInFrame,
    OwedStaysDrawn,
    PutDropsMotion,
}

impl Lease<'_> {
    /// Ask for [`Event::Deadline`](crate::input::Event::Deadline) at `at`
    /// for `node`, as its own handler would
    /// ([`EventCx::arm_deadline`](super::EventCx::arm_deadline)):
    /// replacing its earlier ask, `None` cancelling. False when `node` is
    /// not mounted, or when all eight deadlines are held by mounted nodes
    /// (counted, [`Phases::deadlines_full`](super::Phases::deadlines_full));
    /// a cancel is never refused.
    #[must_use = "a refused deadline never fires: act now or ask again"]
    pub fn arm_deadline(&mut self, node: NodeId, at: Option<Instant>) -> bool {
        self.phases.arm_node_deadline(node, at)
    }

    /// The window's covers and shows, counted
    /// ([`Phases::covered_epoch`](super::Phases::covered_epoch)).
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.phases.covered_epoch()
    }

    /// Ask for the focus to step through the Tab order from `from`, in
    /// `from`'s root, as Tab does there (a menu's Tab closes the menu and
    /// steps on from its anchor). It lands with the input, as a key's
    /// focus: visible. False when no node takes it.
    pub fn focus_step(&mut self, from: NodeId, step: Step) -> bool {
        self.phases.ask_step(from, step)
    }
}

impl EventCx<'_> {
    /// Close the innermost pop-up holding this node for `reason`: a menu
    /// item chosen ([`Reason::Chosen`]), Escape in a pop-up's root body
    /// ([`Reason::Cancel`]). It closes as a press outside it does: its root
    /// turns inert and hears [`crate::input::Event::Dismiss`] after this
    /// input, then unmounts. A modal pop-up's cancel is a request its body
    /// hands on to its owner, which closes nothing here. False when no
    /// open pop-up holds the node.
    pub fn dismiss(&mut self, reason: Reason) -> bool {
        let node = self.node();
        self.lease().phases.dismiss_holding(node, reason)
    }

    /// Hand the pointer's capture from this node, its captor, to `to` (a
    /// pop-up button's press, dragged into the list it opened): `to` gets
    /// the moves and the up from the end of this event, and this node a
    /// [`crate::input::Event::Cancel`], as when another node captures.
    /// False when this node holds no capture or `to` is not mounted.
    pub fn pass_capture(&mut self, to: NodeId) -> bool {
        let node = self.node();
        self.lease().phases.pass_capture_from(node, to)
    }
}

/// The window's cold side: its pop-ups, its owned states and the
/// readers of its focus. Made at its first use and kept, so a window that
/// never uses it pays one pointer.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    /// The pop-ups its nodes declared ([`super::Kids::portal`]).
    pub(super) popups: super::popups::Popups,
    /// The Builds that read the focused child, with their answers
    /// ([`super::BuildCx::focused_child`]).
    pub(super) focus: super::focus_read::FocusReads,
    /// The states of nodes unmounted and not yet removed
    /// ([`Phases::free_owned`]). Its room is reserved at each init for
    /// every owned state alive ([`Self::live`]), so no unmount, of any
    /// size, grows it.
    owned_gone: Vec<ErasedStateId>,
    /// The owned states made and not yet removed through
    /// [`Self::owned_gone`] (an app's own removal of one leaves it
    /// counted: room to spare, never too little).
    live: usize,
}

/// What a node's [`Body::init`] gets: where it makes the states it owns.
pub struct InitCx<'a> {
    node: NodeId,
    states: &'a mut States,
    memos: &'a mut Memos,
    /// A reconcile's child's props (`Bound`).
    props: Option<&'a dyn Any>,
    /// The states made so far at this init, in order.
    made: &'a mut Owned,
}

impl<'a> InitCx<'a> {
    /// The node whose init this is.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }

    /// The node's props when a reconcile named it with a `P`, untracked:
    /// an init runs once, so a later change of them makes no new state.
    /// `None` for a node a reconcile did not make, or other props.
    #[must_use]
    pub fn props<P: 'static>(&self) -> Option<&'a P> {
        self.props?.downcast_ref()
    }

    /// A new state, made by `make` as [`Lease::insert_state`] makes one,
    /// and owned by the node: it is freed at the node's unmount (its
    /// `Drop` runs in that frame). The body keeps the ids
    /// ([`Self::owned`]) and reports them through [`Body::owned`]. `None`,
    /// making nothing, past [`super::MAX_OWNED`] states at one init (a
    /// debug build stops there).
    pub fn state<S: Send + 'static>(
        &mut self,
        make: impl FnOnce(&mut StateCx<'_, S>) -> S,
    ) -> Option<StateId<S>> {
        let room = self.made.len() < super::MAX_OWNED;
        debug_assert!(
            room,
            "{:?} made more than {} states at its init",
            self.node,
            super::MAX_OWNED
        );
        if !room {
            return None;
        }
        let id = self.states.insert(self.memos, make);
        self.made.push(id);
        Some(id)
    }

    /// The states this init made so far, in order: what the body keeps
    /// and reports through [`Body::owned`] once it is done.
    #[must_use]
    pub fn owned(&self) -> Owned {
        *self.made
    }

    /// Whether this init made a state of type `S` already.
    #[must_use]
    pub fn made<S: Send + 'static>(&self) -> bool {
        self.made.find::<S>(self.states).is_some()
    }

    /// This context for a shorter borrow, to hand on (a wrapper's): what
    /// it makes counts as this init's.
    pub fn reborrow(&mut self) -> InitCx<'_> {
        InitCx {
            node: self.node,
            states: &mut *self.states,
            memos: &mut *self.memos,
            props: self.props,
            made: &mut *self.made,
        }
    }

    /// Run `init` with `props` as the node's props (a reconcile's child).
    pub(crate) fn with_props<R>(
        &mut self,
        props: &dyn Any,
        init: impl FnOnce(&mut InitCx<'_>) -> R,
    ) -> R {
        let mut inner = self.reborrow();
        inner.props = Some(props);
        init(&mut inner)
    }
}

impl<L: Lane> Rd<'_, L> {
    /// The first state of type `S` among `owned`, the states a node made
    /// at its init ([`Body::owned`]); records no edge of its own, as
    /// [`Self::state`] records none. `None` when it made none (or it was
    /// removed).
    #[must_use]
    pub fn owned<S: State>(&self, owned: &Owned) -> Option<StateId<S>> {
        owned.find(self.states())
    }
}

impl Phases {
    /// The states in the window, an app's and the ones nodes own: a leak
    /// check's count.
    #[must_use]
    pub fn state_count(&self) -> usize {
        self.states.len()
    }

    /// The owed init of `node` (slot `index`), at its first Build: its
    /// body is taken out, no reader is alive. Out of line, so the Build
    /// loop keeps one load and a branch for every other node.
    #[cold]
    #[inline(never)]
    pub(super) fn init_node(&mut self, node: NodeId, index: usize) {
        let Some(mut body) = self.tree.bodies[index].take() else {
            return;
        };
        self.tree.entries[index].init_owed = false;
        let mut made = Owned::NONE;
        body.init(&mut InitCx {
            node,
            states: &mut self.states,
            memos: &mut self.memos,
            props: None,
            made: &mut made,
        });
        debug_assert_eq!(
            body.owned(),
            made,
            "{node:?}: Body::owned must report exactly the states its init made, or one \
             outlives the node and another is freed under its owner"
        );
        if !made.is_empty() {
            self.tree.table.set_owns_state(node);
            // Sized for the new sources here, as `Lease::insert_state`
            // sizes them, so the frame that first reads one grows none.
            self.edges
                .reserve(self.states.sources_end(), self.memos.slots_end());
            // Room for every owned state alive to leave at once, taken in
            // this mount's frame, so no unmount grows the queue.
            let overlay = self.tree.overlay.get_or_insert_with(Box::default);
            overlay.live += made.len();
            let more = overlay.live.saturating_sub(overlay.owned_gone.len());
            overlay.owned_gone.reserve(more);
        }
        self.tree.bodies[index] = Some(body);
    }

    /// Remove the queued states of the owners that left
    /// ([`Tree::owe_frees`]), each as [`Lease::remove_state`] removes one,
    /// where no reader is alive: at the end of a frame's layout passes (a
    /// Build's unmounts), after [`Lease::unmount`], and after a handler
    /// that unmounted its own node ([`Self::drop_gone_now`]).
    #[cold]
    #[inline(never)]
    pub(super) fn free_owned(&mut self) {
        let leaks = self.popup_planted(Planted::OwnedStateLeaks);
        let Some(overlay) = self.tree.overlay.as_deref_mut() else {
            return;
        };
        let mut gone = std::mem::take(&mut overlay.owned_gone);
        overlay.live = overlay.live.saturating_sub(gone.len());
        if !leaks {
            for &id in &gone {
                self.drop_state(id);
            }
        }
        gone.clear();
        if let Some(overlay) = self.tree.overlay.as_deref_mut() {
            overlay.owned_gone = gone;
        }
    }

    /// Remove the state `id`, whatever its type, as
    /// [`Lease::remove_state`] does: its inboxes first (scanned only for a
    /// state given one), then its memos (with their edges) and its
    /// sources' edges. Returns whether it existed.
    pub(super) fn drop_state(&mut self, id: ErasedStateId) -> bool {
        if self.states.owns_inbox(id.key()) {
            self.inboxes.remove(id.key());
        }
        let Self {
            states,
            memos,
            edges,
            tree,
            visits,
            ..
        } = self;
        states.remove_key(id.key(), |freed| match freed {
            Freed::Memo(memo) => {
                edges.remove_memo(&tree.table, memo, visits);
                memos.remove(memo);
            }
            Freed::Source(src) => {
                edges.free_source(&tree.table, src, visits, |reader| {
                    memos.drop_dead_inputs(reader);
                });
            }
        })
    }

    /// [`Tree::drop_gone`] at a dispatch, where no reader is alive: the
    /// states the body owned go at once.
    #[cold]
    #[inline(never)]
    pub(super) fn drop_gone_now(&mut self, body: Box<dyn Body>) {
        self.tree.drop_gone(body);
        if self.owes_frees() {
            self.free_owned();
        }
    }

    /// Whether states of unmounted nodes wait for their removal.
    #[inline]
    pub(super) fn owes_frees(&self) -> bool {
        self.tree
            .overlay
            .as_deref()
            .is_some_and(|overlay| !overlay.owned_gone.is_empty())
    }
}

#[cfg(all(test, not(loom)))]
impl Phases {
    /// How many owned states can leave before the queue grows.
    pub(super) fn free_room(&self) -> usize {
        self.tree
            .overlay
            .as_deref()
            .map_or(0, |overlay| overlay.owned_gone.capacity())
    }
}

impl Tree {
    /// Queue `owned`, the states of a node that left, for their removal at
    /// the next free point ([`Phases::free_owned`]).
    #[cold]
    #[inline(never)]
    pub(super) fn owe_frees(overlay: &mut Option<Box<Overlay>>, owned: Owned) {
        overlay
            .get_or_insert_with(Box::default)
            .owned_gone
            .extend(owned.iter());
    }

    /// A node that left while its body was out of the tree (its own lane
    /// or handler unmounted it): drop the body, its owned states queued.
    /// The node's flags are gone with it, so the body is asked. Out of line
    /// and cold: inlined, the free let the compiler start every pass, an
    /// empty one included, with the allocator's set-up (in the timing
    /// tool's counting allocator, two thread-local lookups a pass).
    #[cold]
    #[inline(never)]
    pub(super) fn drop_gone(&mut self, body: Box<dyn Body>) {
        let owned = body.owned();
        if !owned.is_empty() {
            Self::owe_frees(&mut self.overlay, owned);
        }
        drop(body);
    }

    /// At an unmount's walk, the core-set flags it acts on, one test a gone
    /// node ([`NodeFlags::GONE_HOOKS`]): a node with
    /// [`NodeFlags::OWNS_STATE`] whose body is in the tree has its states
    /// queued before the body drops; a pop-up's owner or anchor is noted,
    /// for the walk's end ([`Tree::settle_popups`]).
    #[inline]
    pub(super) fn gone_hooks(
        overlay: &mut Option<Box<Overlay>>,
        bodies: &[Option<Box<dyn Body>>],
        flags: NodeFlags,
        index: usize,
    ) {
        if !flags.intersects(NodeFlags::GONE_HOOKS) {
            return;
        }
        if flags.contains(NodeFlags::OWNS_STATE)
            && let Some(Some(body)) = bodies.get(index)
        {
            Self::owe_frees(overlay, body.owned());
        }
        if flags.intersects(NodeFlags::POPUP_OWNER | NodeFlags::POPUP_ANCHOR) {
            Self::note_gone_popups(overlay, flags);
        }
    }
}
