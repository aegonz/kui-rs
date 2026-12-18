//! The pop-up layer's side of the lease: what a pop-up's host does from
//! outside a handler, and the state a node owns.
//!
//! A node's deadline, armed here for a node the caller names, as a handler
//! arms its own with
//! [`EventCx::arm_deadline`](super::EventCx::arm_deadline) (a toast host
//! arms its toast's expiry when it shows it). The table, its firing order
//! and its clearing live with the input (`dispatch.rs`, "Deadlines").
//!
//! **Hooks for the controls a window shows once** (a tooltip host, a toast
//! host): the room a pop-up may use ([`Lease::popup_room`]), the user's
//! last press and wheel and the window's last blur
//! ([`Lease::last_input`]), a window's one value of a type
//! ([`Lease::window_state`]), and a call at a dispatch with no input, at
//! the next one ([`super::BuildCx::hear_next`]) or once no modal pop-up is
//! open ([`Lease::hear_after_modal`]). Their data lives in the cold box
//! below, so a window that never uses them pays nothing but the input
//! fold's one bit and a pointer test on a wheel and on a blur.
//!
//! **Owned state** (the "remember" hook): a node mounted with
//! [`MountSpec::init`](crate::node::MountSpec::init) runs its body's
//! [`Body::init`] once, at its first Build and before it, where
//! [`InitCx::state`] makes the states it owns. The Build loop reads the
//! owed byte on the entry line it already writes before each Build, so a
//! node without it pays one load. The core keeps the ids by node
//! ([`super::owners::Owners`]); at the unmount of a node with
//! [`NodeFlags::OWNS_STATE`] it removes those states as
//! [`Lease::remove_state`] does (their inboxes, memos and edges go with
//! them): after the frame's layout passes for an unmount by a Build's
//! reconcile, which cannot free them where it unmounts (the reader holds
//! the states while a body builds), and at once for a lease's. A node
//! unmounted while its body runs (its own handler or lane unmounts it)
//! keeps its states until the body is done.

use std::any::{Any, TypeId};
use std::time::Instant;

use kui_types::Rect;

use super::memo::Memos;
use super::owners::Owners;
use super::state::{ErasedStateId, Freed, Owned, State, StateCx, StateId, States};
use super::{Body, EventCx, Lease, Phases, Rd, Tree, lane};
use crate::input::Step;
use crate::node::{NodeFlags, NodeId, NodeTable};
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

/// The nodes that may wait for a call at once ([`super::BuildCx::hear_next`],
/// [`Lease::hear_after_modal`]): a window's few hosts (its toasts, its
/// tooltip) need one each.
pub const MAX_HEARD: usize = 8;

/// The values a window keeps, one a type ([`Lease::set_window_state`]).
/// Framework services take some of them: kui-widgets' tooltip host and its
/// installed theme (`Themes`) each keep one.
pub const MAX_WINDOW_STATES: usize = 8;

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

    /// Answer the modal pop-up that holds `node` (an alert, answered by
    /// one of its buttons or by its root): it closes for `reason`, whatever
    /// the reason, as a press outside closes a menu: its root turns inert
    /// and hears [`crate::input::Event::Dismiss`] after this input, which
    /// its body hands to its owner. An opening is answered once: true for
    /// its first answer, false for any later one (a second Enter or press
    /// before it is gone), for one asked to close since the last frame
    /// ([`Self::ask_modal`]), and for a node in no open modal pop-up. It
    /// is the node's own pop-up, not the one in front: a press held on a
    /// lower alert's button and let go over a newer one answers the lower,
    /// and so does a press on it while the one above fades.
    /// Unlike Escape's [`EventCx::dismiss`], a modal pop-up's
    /// [`Reason::Cancel`] closes it here: its Cancel button was pressed.
    pub fn answer_modal(&mut self, node: NodeId, reason: Reason) -> bool {
        self.phases.answer_modal(node, reason)
    }

    /// Note that the modal pop-up holding `node` (a sheet, by Escape or its
    /// Cancel) was asked to close: it stays open, as its owner decides, but
    /// takes no answer until the next frame begins
    /// ([`Self::modal_takes_answer`], [`Self::answer_modal`]), so a confirm
    /// pressed after the cancel runs nothing before the owner's answer is
    /// built: in the same dispatch, and in any later one before that frame
    /// (a window dispatches what waits before an app event, and each input
    /// as it comes while it is covered). The ask marks the pop-up root's
    /// Props, so that frame comes even when the owner changes nothing; a
    /// window that runs no frame (a covered one) keeps the ask until it
    /// does. Wherever it came from (a key, a press, a deadline), it ends
    /// there, also when that frame's Builds run past their cap and leave
    /// the owner's answer to the next.
    /// Returns whether `node` is in an open modal pop-up.
    pub fn ask_modal(&mut self, node: NodeId) -> bool {
        self.phases.ask_modal(node)
    }

    /// Whether the modal pop-up holding `node` takes an answer now, as
    /// [`Self::answer_modal`] would: it is open, neither answered nor
    /// closing, and was not asked to close since the last frame
    /// ([`Self::ask_modal`]). False for a node in no modal pop-up. A
    /// sheet's confirm runs only then, so one closed earlier in the same
    /// input (a captor answered it, then passed the key on) runs none.
    #[must_use]
    pub fn modal_takes_answer(&self, node: NodeId) -> bool {
        self.phases.modal_takes_answer(node)
    }

    /// The part of the window a pop-up may use, in points from the
    /// window's origin: the rectangle every placement keeps a panel in. A
    /// control that sizes what it opens (a long menu over its button) fits
    /// it to this, so its fit and the core's placement agree; the
    /// placement also keeps each panel its spec's margin
    /// ([`crate::overlay::Place::margin`]) inside it. It follows the
    /// viewport at once: after a resize, before that resize's frame.
    #[must_use]
    pub fn popup_room(&self) -> Rect {
        self.phases.popup_room()
    }

    /// The window's one value of type `T` ([`Self::set_window_state`]),
    /// found by type: how a node finds a service another node keeps for
    /// the whole window (a tooltip finds its window's tooltip host).
    /// `None` when none was set.
    #[must_use]
    pub fn window_state<T: Send + 'static>(&self) -> Option<&T> {
        self.phases.tree.window_value()
    }

    /// The window's value of type `T`, to change.
    #[must_use]
    pub fn window_state_mut<T: Send + 'static>(&mut self) -> Option<&mut T> {
        self.phases.tree.window_value_mut()
    }

    /// Keep `value` as the window's one value of type `T`, handing back
    /// the one it replaces. The value is the window's, not a node's: it
    /// stays until taken ([`Self::take_window_state`]). A host's Build sets
    /// it ([`super::BuildCx::set_window_state`]). At most
    /// [`MAX_WINDOW_STATES`] types a window: a new type past them is
    /// refused and handed back (`Err`), and a debug build stops there. The
    /// first value of a type allocates its box; the window's list is made
    /// once, at its first.
    ///
    /// # Errors
    ///
    /// `value` itself, when the window keeps [`MAX_WINDOW_STATES`] other
    /// types.
    pub fn set_window_state<T: Send + 'static>(&mut self, value: T) -> Result<Option<T>, T> {
        self.phases.tree.set_window_value(value)
    }

    /// Remove the window's value of type `T`, and return it.
    pub fn take_window_state<T: Send + 'static>(&mut self) -> Option<T> {
        self.phases.tree.take_window_value()
    }

    /// Ask for one [`Event::Deadline`](crate::input::Event::Deadline) to
    /// `node` at the first dispatch after the last modal pop-up (a sheet or
    /// an alert) has gone, its fade out included, stamped with that
    /// dispatch's clock sample: for a node whose clock must not run under
    /// one (a toast's life). It waits with no frame and no wake; the going
    /// of the last one, nested ones included, owes it, heard at the next
    /// settle of a dispatch as [`super::BuildCx::hear_next`]'s call is. An
    /// ask of either kind while `node` waits keeps one call, the sooner.
    ///
    /// False, keeping nothing, when no modal pop-up's root is mounted (act
    /// now; a [`NodeFlags::MODAL`] root mounted outside the pop-ups, which
    /// [`EventCx::modal`] counts too, is not waited for), when `node` is not
    /// mounted, or when [`MAX_HEARD`] other nodes wait (a debug build stops
    /// there). So a call never asks for itself.
    #[must_use = "false keeps nothing: act now"]
    pub fn hear_after_modal(&mut self, node: NodeId) -> bool {
        let tree = &self.phases.tree;
        if !tree.table.contains(node) || !tree.modal_popup_mounted() {
            return false;
        }
        let frame = self.phases.number;
        self.phases.tree.hear(node, true, frame)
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
    /// The states its nodes own.
    pub(super) owners: Owners,
    /// What its focus scopes and Tab orders keep ([`super::scope`]).
    pub(super) scopes: super::scope::Scopes,
    /// A reveal asked and not yet walked, and a key's focus waiting for its
    /// first layout to be revealed (F-925).
    pub(super) reveal: super::dispatch::Reveals,
    /// The children it put to sleep or woke ([`super::sleep`]).
    pub(super) pages: super::sleep::Pages,
    /// The clock sample of the dispatch that last delivered a press (a
    /// key's, a menu's command) ([`Lease::last_input`]): kept here, not
    /// inline, so the window's hot state keeps its size.
    pub(super) pressed: Option<Instant>,
    /// The same for a wheel, written as the wheel is handled.
    pub(super) wheeled: Option<Instant>,
    /// The same for the window losing key ([`crate::Input::Blur`]), written
    /// as the blur is handled.
    pub(super) blurred: Option<Instant>,
    /// The window's values, one a type ([`Lease::window_state`]).
    pub(super) values: Vec<(TypeId, Box<dyn Any + Send>)>,
    /// The window's key homes: the nodes a key goes to first while nothing
    /// has the focus ([`Lease::set_key_home`], F-932).
    pub(super) key_homes: KeyHomes,
    /// The hovered nodes that unmounted, to hear `Leave`.
    pub(super) left_hovered: LeftHovered,
}

/// How many key homes a window keeps ([`Lease::set_key_home`]): naming a
/// fifth frees the places of the unmounted ones, and drops the oldest only
/// when all four are still mounted.
pub const MAX_KEY_HOMES: usize = 4;

/// The key homes named, oldest first and the newest last, with no gap.
/// An unmounted one keeps its place, its id stale: a key passes over it
/// (the table no longer names it), and a naming that needs its place frees
/// it, so an unmount pays nothing for key homes. Inline: naming one never
/// allocates beyond the cold side itself.
#[derive(Debug, Default)]
pub(super) struct KeyHomes([Option<NodeId>; MAX_KEY_HOMES]);

impl KeyHomes {
    /// Whether none is named: one load.
    pub(super) const fn is_empty(&self) -> bool {
        self.0[0].is_none()
    }

    /// The newest named, mounted or not.
    fn newest(&self) -> Option<NodeId> {
        self.0.iter().rev().find_map(|&id| id)
    }

    /// Name `node` the newest, moving it there if it was named already.
    /// With four named, the ones `table` no longer mounts go first, in
    /// place, and the oldest goes only when all four are mounted. Out of
    /// line and cold: a build that names the newest again does not come
    /// here ([`Tree::name_key_home`]). Two main scrolls built in turn do,
    /// at each build, with no purge: a node named already leaves first, so
    /// the four are never all taken.
    #[cold]
    #[inline(never)]
    fn name(&mut self, node: NodeId, table: &NodeTable) {
        self.leave(node);
        if self.0[MAX_KEY_HOMES - 1].is_some() {
            self.retain(|id| table.contains(id));
        }
        let ids = &mut self.0;
        if ids[MAX_KEY_HOMES - 1].is_some() {
            ids.rotate_left(1);
            ids[MAX_KEY_HOMES - 1] = None;
        }
        if let Some(slot) = ids.iter_mut().find(|id| id.is_none()) {
            *slot = Some(node);
        }
    }

    /// Drop `node`, if it is named: up to four compares when it is not.
    fn leave(&mut self, node: NodeId) {
        if self.0.contains(&Some(node)) {
            self.retain(|id| id != node);
        }
    }

    /// Keep the ones `keep` takes, in their order.
    fn retain(&mut self, mut keep: impl FnMut(NodeId) -> bool) {
        let ids = std::mem::replace(&mut self.0, [None; MAX_KEY_HOMES]);
        let kept = ids.into_iter().flatten().filter(|&id| keep(id));
        for (slot, id) in self.0.iter_mut().zip(kept) {
            *slot = Some(id);
        }
    }

    /// The ones named, the newest first.
    pub(super) fn newest_first(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.0.iter().rev().flatten().copied()
    }
}

/// Room made for the hovered nodes that unmount between two checks, at the
/// first: a hover chain is a path, and its gone part rarely passes
/// a few nodes. Past it the list grows.
const LEFT_HOVERED_ROOM: usize = 16;

/// Hovered nodes that unmounted, deepest first, with their bodies (`None`
/// while the body runs: [`Tree::drop_gone`] brings it): each hears `Leave`
/// at the next check ([`NodeFlags::HOVERED`]).
#[derive(Default)]
pub(super) struct LeftHovered(pub(super) Vec<(NodeId, Option<Box<dyn Body>>)>);

impl std::fmt::Debug for LeftHovered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(node, _)| node))
            .finish()
    }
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
    /// The window's command bits, where its remembered values live (design
    /// 1.12 §3.8): a node claims and reads its own at its init.
    pub(super) remembered: &'a mut super::commands::CommandBits,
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
    /// `Drop` runs in that frame). The body keeps the id if it reads the
    /// state; its Build finds it by type too ([`super::BuildCx::owned`]).
    /// `None`, making nothing, past [`super::MAX_OWNED`] states at one init
    /// (a debug build stops there).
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
            remembered: &mut *self.remembered,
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
            remembered: &mut self.marks.commands,
        });
        if !made.is_empty() {
            self.tree.table.set_owns_state(node);
            // Sized for the new sources here, as `Lease::insert_state`
            // sizes them, so the frame that first reads one grows none.
            self.edges
                .reserve(self.states.sources_end(), self.memos.slots_end());
            let slots = self.tree.bodies.len();
            let overlay = self.tree.overlay.get_or_insert_with(Box::default);
            overlay.owners.insert(node, slots, made);
        }
        self.tree.bodies[index] = Some(body);
    }

    /// Remove the queued states of the owners that left
    /// ([`Owners::leave`]), each as [`Lease::remove_state`] removes one,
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
        let gone = overlay.owners.take_gone();
        if !leaks {
            for &id in &gone {
                self.drop_state(id);
            }
        }
        if let Some(overlay) = self.tree.overlay.as_deref_mut() {
            overlay.owners.removed(gone);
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
    /// states the node owned go at once.
    #[cold]
    #[inline(never)]
    pub(super) fn drop_gone_now(&mut self, node: NodeId, body: Box<dyn Body>) {
        self.tree.drop_gone(node, body);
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
            .is_some_and(|overlay| overlay.owners.owes_frees())
    }
}

#[cfg(all(test, not(loom)))]
impl Phases {
    /// How many owned states can leave before the queue grows.
    pub(super) fn free_room(&self) -> usize {
        self.tree
            .overlay
            .as_deref()
            .map_or(0, |overlay| overlay.owners.room())
    }
}

impl Tree {
    /// The window's value of type `T` ([`Lease::window_state`]).
    pub(super) fn window_value<T: Send + 'static>(&self) -> Option<&T> {
        let overlay = self.overlay.as_deref()?;
        let (_, value) = overlay
            .values
            .iter()
            .find(|(id, _)| *id == TypeId::of::<T>())?;
        (**value).downcast_ref()
    }

    pub(super) fn window_value_mut<T: Send + 'static>(&mut self) -> Option<&mut T> {
        let overlay = self.overlay.as_deref_mut()?;
        let (_, value) = overlay
            .values
            .iter_mut()
            .find(|(id, _)| *id == TypeId::of::<T>())?;
        (**value).downcast_mut()
    }

    /// [`Lease::set_window_state`]: makes the cold box at the first.
    #[cold]
    pub(super) fn set_window_value<T: Send + 'static>(&mut self, value: T) -> Result<Option<T>, T> {
        if let Some(old) = self.window_value_mut::<T>() {
            return Ok(Some(std::mem::replace(old, value)));
        }
        let values = &mut self.overlay.get_or_insert_with(Box::default).values;
        let room = values.len() < MAX_WINDOW_STATES;
        debug_assert!(
            room,
            "the window keeps {MAX_WINDOW_STATES} values, one a type: {} refused",
            std::any::type_name::<T>()
        );
        if !room {
            return Err(value);
        }
        values.reserve_exact(MAX_WINDOW_STATES - values.len());
        values.push((TypeId::of::<T>(), Box::new(value)));
        Ok(None)
    }

    pub(super) fn take_window_value<T: Send + 'static>(&mut self) -> Option<T> {
        let values = &mut self.overlay.as_deref_mut()?.values;
        let at = values.iter().position(|(id, _)| *id == TypeId::of::<T>())?;
        let (_, value) = values.swap_remove(at);
        value.downcast::<T>().ok().map(|value| *value)
    }
}

impl Tree {
    /// Name `node` the newest key home when `on`, if it is mounted; off,
    /// drop it if it is one ([`Lease::set_key_home`]). Off never makes the
    /// cold side. Naming the newest again, as a main scroll's every build
    /// does, is a load and up to four compares.
    pub(super) fn name_key_home(&mut self, node: NodeId, on: bool) {
        if on {
            if self.table.contains(node) {
                let overlay = self.overlay.get_or_insert_with(Box::default);
                if overlay.key_homes.newest() != Some(node) {
                    overlay.key_homes.name(node, &self.table);
                }
            }
        } else if let Some(overlay) = self.overlay.as_deref_mut() {
            overlay.key_homes.leave(node);
        }
    }

    /// The key homes, when one is named (mounted or not).
    pub(super) fn key_homes(&self) -> Option<&KeyHomes> {
        let homes = &self.overlay.as_deref()?.key_homes;
        (!homes.is_empty()).then_some(homes)
    }

    /// `node` left while its body was out of the tree (its own lane or
    /// handler unmounted it): drop the body, the node's states queued. Out
    /// of line and cold: inlined, the free let the compiler start every
    /// pass, an empty one included, with the allocator's set-up (in the
    /// timing tool's counting allocator, two thread-local lookups a pass).
    #[cold]
    #[inline(never)]
    pub(super) fn drop_gone(&mut self, node: NodeId, body: Box<dyn Body>) {
        if let Some(overlay) = self.overlay.as_deref_mut() {
            overlay.owners.leave(node);
            // A hovered node whose own handler unmounted it: its body waits
            // for its `Leave`.
            if let Some(entry) = overlay
                .left_hovered
                .0
                .iter_mut()
                .find(|entry| entry.0 == node && entry.1.is_none())
            {
                entry.1 = Some(body);
                return;
            }
        }
        self.unseat(body);
    }

    /// A hovered node unmounted ([`NodeFlags::HOVERED`]): its body is kept
    /// for the `Leave` it hears at the next check
    /// (`Phases::leave_gone_owed`), instead of going back to the pool. A
    /// body that is running (its own handler unmounted it) comes at
    /// [`Self::drop_gone`]. The walk reports children before their parent,
    /// so the list is deepest first.
    #[cold]
    #[inline(never)]
    fn keep_hovered(
        overlay: &mut Option<Box<Overlay>>,
        bodies: &mut [Option<Box<dyn Body>>],
        node: NodeId,
    ) {
        let body = bodies.get_mut(node.index() as usize).and_then(Option::take);
        let left = &mut overlay.get_or_insert_with(Box::default).left_hovered.0;
        if left.capacity() == 0 {
            left.reserve(LEFT_HOVERED_ROOM);
        }
        left.push((node, body));
    }

    /// The first state of type `S` that `node`, which is mounted, made at
    /// its init.
    pub(super) fn owned<S: State>(
        &self,
        node: NodeId,
        rd: &Rd<'_, lane::Build>,
    ) -> Option<StateId<S>> {
        let overlay = self.overlay.as_deref()?;
        overlay.owners.get(node)?.find(rd.states())
    }

    /// The states of `node`, which left, wait for the next free point
    /// ([`Phases::free_owned`]).
    #[cold]
    #[inline(never)]
    fn owe_frees(overlay: &mut Option<Box<Overlay>>, node: NodeId) {
        if let Some(overlay) = overlay {
            overlay.owners.leave(node);
        }
    }

    /// At an unmount's walk, the core-set flags it acts on, one test a gone
    /// node ([`NodeFlags::GONE_HOOKS`]): a node with
    /// [`NodeFlags::OWNS_STATE`] has its states queued, unless its body is
    /// running ([`Tree::drop_gone`] queues them once it is done: a handler
    /// that unmounts its own node still reads them); a pop-up's owner or
    /// anchor is noted, for the walk's end ([`Tree::settle_popups`]); a
    /// hovered node's body is kept for its `Leave` ([`Self::keep_hovered`]).
    #[inline]
    pub(super) fn gone_hooks(
        overlay: &mut Option<Box<Overlay>>,
        bodies: &mut [Option<Box<dyn Body>>],
        flags: NodeFlags,
        node: NodeId,
    ) {
        if !flags.intersects(NodeFlags::GONE_HOOKS) {
            return;
        }
        if flags.contains(NodeFlags::OWNS_STATE)
            && matches!(bodies.get(node.index() as usize), Some(Some(_)))
        {
            Self::owe_frees(overlay, node);
        }
        if flags.intersects(NodeFlags::POPUP_OWNER | NodeFlags::POPUP_ANCHOR) {
            Self::note_gone_popups(overlay, flags);
        }
        // After the states' check, which reads whether the body is in.
        if flags.contains(NodeFlags::HOVERED) {
            Self::keep_hovered(overlay, bodies, node);
        }
    }
}
