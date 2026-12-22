//! The window's pop-ups: the table of the pop-ups its nodes declared ([`Kids::portal`](super::Kids::portal)),
//! the sweep at the end of an owner's Build, the placement in the frame a
//! pop-up opens and the anchor pass after Props, the dismissals the core
//! finds, and the focus a pop-up takes and gives back.
//!
//! **The table** lives in the window's cold [`Overlay`](super::overlay)
//! box, made at the first pop-up: at most [`MAX_POPUPS`] entries in open
//! order (owners before the pop-ups declared in them), with the counts the
//! frame's gates read, so a window with none open tests one count.
//!
//! **Sweep.** An owner's Build names its pop-ups with the table's pass
//! number; when it ends, a pop-up of that owner not named in it closes,
//! with no event (its owner stopped naming it, so it knows), and a latched
//! one is let go. The owner's unmount closes its pop-ups as its
//! unmount's walk ends ([`NodeFlags::POPUP_OWNER`]); an anchor's unmount
//! dismisses the pop-ups anchored to it ([`NodeFlags::POPUP_ANCHOR`]).
//!
//! **Placement.** A pop-up opened, or re-declared with other placement
//! rules, is placed at the Place→Paint boundary, after layout, so its
//! first Paint and Props know the side it took; a re-declared one starts
//! afresh, with no sticky side. After Props the anchor pass places again
//! each open pop-up whose anchor, panel or window changed (a scroll in
//! that frame's Props included), keeping the side it took while it fits:
//! one row write (the root's placement row, row 0) and the root's child
//! offset, which hits, the hover re-test and a pop-up anchored inside it
//! follow in the same frame. A FULL frame writes every placement row, which
//! only the core writes. The pass runs only while a pop-up is open and
//! something moved: an offset epoch, a move, a resize, a hide or a new
//! viewport.
//!
//! **Dismissal.** A reason found inside a frame (an anchor gone or moved,
//! a new viewport) marks the pop-up: its root turns [`NodeFlags::INERT`]
//! at once, its placement row hides it in that frame, and the window wants
//! a frame, whose dispatch delivers [`Event::Dismiss`] to the root and
//! closes it. A reason a handler causes (its unmount of an anchor) is
//! delivered after that input, before the next. The pop-up stays latched
//! until a Build of its owner skips it once.
//!
//! **Enter.** A pop-up with an enter ([`PopupSpec::enter`]) is drawn from
//! the enter's far end at its opening placement, a frame period in, on its
//! placement row: one row write a frame while it moves, the bare resting
//! row at its end, and nothing at rest. Its hits and child offset are at
//! the resting place throughout.
//!
//! **Exit.** A pop-up with an exit ([`PopupSpec::exit`]) closes by playing
//! it: its root stays mounted, inert and frozen where it was placed, gives
//! up the input it held ([`Phases::retire_root`]), and its placement row
//! moves on the frame clock from the pose it showed (an enter cut short
//! included) until a frame draws it hidden; the next dispatch or re-test
//! unmounts it. The pop-ups declared in its content close with it. With no
//! exit, motion off, nothing drawn, or the window covered, its exit is over
//! as it closes: it is hidden, and unmounts after that input, or at the
//! re-test after that frame. The focus moves out of the root before it
//! unmounts. A remount, an unmount by hand and its owner's unmount are no
//! closes: the root goes at once.
//!
//! Covering the window, or turning motion off, ends every enter and exit
//! at once; a row that then does not show its end is owed, and written in
//! the first frame the window shows. An unsampled frame draws each at its
//! end.
//!
//! **Input rules.** A rule an input breaks (a press outside, a fresh key,
//! the window losing key) is tested at that input, before it is delivered,
//! against the open pop-ups' rules together (one load); the pop-ups it
//! closes hear [`Event::Dismiss`] at once, and the input goes on. The focus
//! leaving a pop-up, and [`super::EventCx::dismiss`], mark it, delivered
//! after the input. Containment is logical ([`Tree::logically_in`]).
//!
//! **Focus.** A pop-up's opening placement keeps the focus as its return
//! target and asks for the focus into its content when its
//! [`Focus`] says so; its close gives the focus back when the focus was in
//! it ([`Phases::restore_focus`]).
//!
//! **Calls.** The table also keeps the nodes that asked for one
//! [`Event::Deadline`] at a dispatch ([`super::BuildCx::hear_next`],
//! [`super::Lease::hear_after_modal`]). One that waits for no modal pop-up
//! to be open sets no gate bit while one is, so it costs no frame and no
//! wake; the recount every opening and closing runs sets the bit once it
//! is due. A due call is delivered by the same out-of-line step as the
//! owed dismissals, and asks for that dispatch as they do.

use std::time::Instant;

use kui_records::{FrameDelta, RowIndex, RowKind, RowLocal};
use kui_types::{Align, Point, Rect, Size};

use super::dispatch::has;
use super::overlay::{MAX_HEARD, Planted};
use super::{Body, MEASURE, PROPS, Phases, Tree, dirty};
use crate::anim::{Curve, FIRST_FRAME_LEAD};
use crate::input::{BlurCause, Event, Stamp};
use crate::node::{MountSpec, NodeError, NodeFlags, NodeId, NodeRef, NodeTable};
use crate::overlay::{
    Anchor, Dismiss, Edge, Focus, Hits, MAX_POPUPS, Motion, Place, Placed, PopupSpec, PopupStats,
    Reason, Side, Tier, place,
};
use crate::slots::At;

/// Where a pop-up is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Life {
    /// Mounted and shown.
    Open,
    /// Dismissed inside a frame for its reason: its root is inert, and
    /// [`Event::Dismiss`] waits for the next dispatch.
    Owed(Reason),
    /// Dismissed, its root gone: closed while its owner still names it.
    Latched,
    /// Dismissed, its root still mounted: inert, its input given up, its
    /// exit ([`PopupSpec::exit`]) playing or over. Closed while its owner
    /// still names it, and latched as the root unmounts.
    Closing,
    /// The same, let go by its owner (swept, or a closing one a Build
    /// skipped): no naming finds it, so its key opens afresh beside it;
    /// its entry goes with its root.
    Exiting,
}

impl Life {
    /// Whether it is closed and its root not unmounted yet
    /// ([`Life::Closing`] or [`Life::Exiting`]).
    const fn fading(self) -> bool {
        matches!(self, Self::Closing | Self::Exiting)
    }
}

/// How a pop-up's placement row draws it: its opacity, its scale about
/// its pivot ([`Tree::write_pose`]), and how far nearer its anchor it
/// sits, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    opacity: f32,
    scale: f32,
    slide: f32,
}

impl Pose {
    /// At its place, whole.
    const REST: Self = Self {
        opacity: 1.0,
        scale: 1.0,
        slide: 0.0,
    };

    /// An enter's far end, where it starts: its fade's opacity 0, its
    /// scale and slide.
    const fn away(motion: Motion) -> Self {
        Self {
            opacity: if motion.fade { 0.0 } else { 1.0 },
            scale: motion.scale,
            slide: motion.slide,
        }
    }

    /// `u` of the way from `self` to `to`; `to` itself at 1 or more, so a
    /// motion ends on its exact end (a whole scale draws text sharp).
    fn toward(self, to: Self, u: f32) -> Self {
        if u >= 1.0 {
            return to;
        }
        let lerp = |a: f32, b: f32| a + (b - a) * u;
        Self {
            opacity: lerp(self.opacity, to.opacity),
            scale: lerp(self.scale, to.scale),
            slide: lerp(self.slide, to.slide),
        }
    }

    /// What a row shows of it: the opacity in 255ths, the scale's shrink in
    /// 8192ths, the slide in 64ths of a point (each in its bounds, so no
    /// cast meets a negative). A row is written when this changes.
    fn shown(self) -> [u16; 3] {
        [
            (self.opacity * 255.0).round() as u16,
            ((1.0 - self.scale) * 8192.0).round() as u16,
            (self.slide * 64.0).round() as u16,
        ]
    }
}

/// A pop-up's motion on the frame clock: its enter while it is open, its
/// exit while it fades.
#[derive(Debug, Clone, Copy)]
struct Move {
    /// One frame period before the first sampled frame that drew it, so
    /// that frame shows it a period in (the one-shots' rule,
    /// [`FIRST_FRAME_LEAD`]).
    start: Option<Instant>,
    from: Pose,
    to: Pose,
    /// Its length and easing, as the motion mode plays it.
    ms: u16,
    curve: Curve,
    /// It is over: a frame drew its end, or there was none to play. An
    /// exit's pop-up unmounts at the next dispatch or re-test.
    done: bool,
    /// Its root gave up the input it held ([`Phases::retire_root`]): at
    /// its close in a dispatch, else at the next dispatch's start (a
    /// sweep runs in Build, where no event may be delivered). An exit's.
    retired: bool,
}

impl Move {
    /// At rest: no motion.
    const REST: Self = Self {
        start: None,
        from: Pose::REST,
        to: Pose::REST,
        ms: 0,
        curve: Curve::EaseOut,
        done: true,
        retired: false,
    };

    /// `motion` played from `from` to `to`.
    const fn new(motion: Motion, from: Pose, to: Pose) -> Self {
        Self {
            start: None,
            from,
            to,
            ms: motion.ms,
            curve: motion.curve,
            done: false,
            retired: false,
        }
    }
}

/// One pop-up of the table.
#[derive(Debug, Clone, Copy)]
struct Popup {
    /// Its root, until it goes: mounted as long as it stands here. Every
    /// unmount goes through [`Tree::unmount`], which takes it out
    /// ([`Tree::forget_popup`]), unless its entry went first.
    root: Option<NodeId>,
    /// The node whose Build declared it.
    owner: NodeId,
    /// The node it was declared in: the owner, or a node of another
    /// pop-up's content that the owner's Build reconciled. Its root counts
    /// as inside this node ([`Tree::logically_in`]).
    host: NodeId,
    /// Its key among its owner's pop-ups.
    key: u64,
    spec: PopupSpec,
    /// Its tier, raised to its owner's pop-up's.
    tier: Tier,
    life: Life,
    /// The sweep pass its owner's Build last named it in.
    seen: u32,
    /// Opened, or re-declared with other placement rules, since its last
    /// placement: its next one is the opening one, with no sticky side.
    fresh: bool,
    /// Re-declared with only its anchor rect moved on the same node: the
    /// placement `fresh` owes keeps its side while it fits (F-838).
    keep_side: bool,
    /// Its opening asked the focus into it: with no live focus at its
    /// close, it gives the focus back.
    took: bool,
    /// Modal, and asked to close ([`Phases::ask_modal`]) since the frame
    /// [`Popups::ask_frame`] names: it takes no answer until the next.
    cancel_asked: bool,
    /// Its enter while it comes in, its exit while it fades; at rest
    /// otherwise.
    motion: Move,
    /// What its placement row shows: changed only where the row is written.
    drawn: Pose,
    /// Where it was placed last, once placed.
    placed: Option<Placed>,
    /// Owed, and its placement row written to hide it.
    hid: bool,
    /// Its motion ended where no frame was built (a cover, motion turned
    /// off), or it closed with none to play, and its row does not show that
    /// end: owed to the next frame.
    owes_end: bool,
    /// The anchor rect and the panel size its last placement used.
    anchor: Rect,
    panel: Size,
    /// The focus when it opened, which its close gives back
    /// ([`Phases::restore_focus`]).
    ret: Option<NodeId>,
}

// Copied by value per open pop-up by the anchor pass: a field that grows it
// is a cost there. At most: an `Instant`'s size is the platform's.
const _: () = assert!(size_of::<Popup>() <= 336);

/// [`Popups::gates`]: an entry owes its opening placement.
///
/// The bits are in this order so that each set the dispatch and the frame
/// test at once is one run of bits (one immediate on AArch64): the settle's
/// (call, owed, fading, faded), the motion's (fading to snapped) and the
/// occlusion's (fading to host moved).
const GATE_FRESH: u16 = 1;
/// An entry is open.
const GATE_OPEN: u16 = 1 << 1;
/// A node's call is due at the next dispatch ([`Popups::heard`]): one asked
/// by a Build, or one that waited for no modal pop-up to be open, once
/// none is. Set by [`Popups::recount`] alone, so it follows the table.
const GATE_HEAR: u16 = 1 << 2;
/// An entry owes its dismissal.
const GATE_OWED: u16 = 1 << 3;
/// An entry fades, and no frame has drawn its end yet.
const GATE_FADING: u16 = 1 << 4;
/// An entry's fade was drawn to its end, or it closed with none to play:
/// it unmounts at the next dispatch or re-test.
const GATE_FADED: u16 = 1 << 5;
/// An open entry's enter is not drawn to its end yet.
const GATE_ENTERING: u16 = 1 << 6;
/// An entry's motion ended unseen, or it closed with no exit to play, and
/// its end row is owed to the next frame: set once the window shows.
const GATE_SNAPPED: u16 = 1 << 7;
/// An open entry was named in another node than before while a Build
/// reads the focused child: the readers' answers are compared at the
/// re-test after the frame ([`Tree::focus_moved`]). [`Popups::recount`]
/// keeps it; only a compare clears it. The two tests of all the bits (the
/// occlusion's and the anchor pass's) see it and find nothing for it.
const GATE_HOST_MOVED: u16 = 1 << 8;

/// An unmount's walk met a [`NodeFlags::POPUP_OWNER`].
const ORPHANED: u8 = 1;
/// An unmount's walk met a [`NodeFlags::POPUP_ANCHOR`].
const ANCHOR_GONE: u8 = 1 << 1;

/// The frames in a row a node may ask for a call before a debug build
/// stops: a Build that asks in every frame keeps the window from ever
/// idling.
#[cfg(debug_assertions)]
const MAX_ASKS_IN_A_ROW: u8 = 8;

/// A node that asked for one [`Event::Deadline`] at a dispatch.
#[derive(Debug, Clone, Copy)]
struct Heard {
    node: NodeId,
    /// It waits until no modal pop-up is open
    /// ([`super::Lease::hear_after_modal`]); else it is due at the next
    /// dispatch ([`super::BuildCx::hear_next`]).
    after_modal: bool,
}

impl Heard {
    /// Whether it is heard at the next dispatch, `modal` telling whether a
    /// modal pop-up is open.
    const fn due(self, modal: bool) -> bool {
        !self.after_modal || !modal
    }
}

/// How many levels a [`TabPlace`] keeps: its node and ancestors up to
/// this many. A place whose every level went counts from nothing.
const PLACE_LEVELS: usize = 8;

/// Where a node was, for Tab to count from once it may be gone
/// ([`Tree::keep_tab_place`]): the node, then its ancestors, the nearest
/// first, each with the sibling that followed it when the place was
/// taken. The nearest level still mounted is the place: the node itself
/// while it is mounted (Tab counts from it as if it held the focus), else
/// the gap the level below it left, before that level's next sibling
/// ([`Phases::kept_tab_from`]). Taken when a pop-up takes the focus, as a
/// reconcile moves the children it unmounts to the end of their parent's
/// list first: their place is gone by their unmount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TabPlace {
    /// `(node, next sibling)`, the node first; `None` past its root.
    pub(super) levels: [Option<(NodeId, Option<NodeId>)>; PLACE_LEVELS],
}

impl TabPlace {
    /// `node`'s place now.
    pub(super) fn of(table: &crate::node::NodeTable, node: NodeId) -> Self {
        let mut levels = [None; PLACE_LEVELS];
        for (level, up) in levels.iter_mut().zip(table.ancestors(node)) {
            let next = table.node(up).and_then(crate::node::NodeRef::next_sibling);
            *level = Some((up, next));
        }
        Self { levels }
    }
}

/// The window's pop-up table (in its [`super::overlay::Overlay`]).
#[derive(Debug, Default)]
pub(super) struct Popups {
    /// In open order; room for [`MAX_POPUPS`] reserved at the first, so it
    /// never grows.
    list: Vec<Popup>,
    /// The sweep's pass: an owner's Build names its pop-ups with it, and
    /// the sweep at its end moves it on.
    pass: u32,
    /// Counts of the entries open, owing their opening placement, and
    /// owing their dismissal: the gates.
    open: u8,
    fresh: u8,
    owed: u8,
    /// Closed entries not yet unmounted ([`Life::Closing`],
    /// [`Life::Exiting`]).
    closing: u8,
    /// The counts above as bits ([`GATE_OPEN`] and the rest), with a
    /// fade's progress and a call due: the frame and dispatch paths' one
    /// load.
    gates: u16,
    /// The input rules of the open entries, together: the input gates.
    rules: Dismiss,
    /// A blocking pop-up opened since the last wheel, which ends the
    /// wheel sequence in progress ([`Phases::wheel_noted`]).
    fling: bool,
    /// [`ORPHANED`] and [`ANCHOR_GONE`], set by an unmount's walk and
    /// settled as it ends.
    gone: u8,
    /// The offset epoch the anchor pass last saw.
    seen_epoch: u64,
    /// The viewport and scale the anchor pass last placed at.
    view: Option<(Size, f32)>,
    latched_names: u32,
    refused: u32,
    /// The window's frame number when the asks its entries' `cancel_asked`
    /// hold were made: they hold for every dispatch until the next frame
    /// begins, which moves the number on ([`Phases::ask_modal`]).
    ask_frame: Option<u32>,
    /// The nodes that asked for a call, in ask order, one entry a node;
    /// room for [`MAX_HEARD`] reserved at the first, so it never grows.
    heard: Vec<Heard>,
    /// Where Tab counts from while the focus is nowhere after a close
    /// that gave it to no node ([`Tree::keep_tab_place`]); dropped when
    /// the focus moves to a node or the app clears it.
    tab_from: Option<TabPlace>,
    /// The places of the return targets of the pop-ups that took the
    /// focus, by their roots, for their closes ([`Tree::take_place`]):
    /// beside the entries, which the anchor pass copies and which stay
    /// small. Pruned of roots gone at each push, so it holds at most one a
    /// pop-up; room for [`MAX_POPUPS`] reserved at the first.
    places: Vec<(NodeId, TabPlace)>,
    /// Each node that asked lately, with the last frame it asked in and
    /// how many frames in a row it has asked: a debug build's check.
    #[cfg(debug_assertions)]
    asks: Vec<(NodeId, u32, u8)>,
    /// The planted bug, mirrored from the input's for the table's own code.
    #[cfg(feature = "mutants")]
    pub(super) mutant: Option<Planted>,
}

impl Popups {
    /// `owner`'s pop-up `key`; never an [`Life::Exiting`] one, which its
    /// owner let go.
    fn find(&self, owner: NodeId, key: u64) -> Option<usize> {
        self.list.iter().position(|popup| {
            popup.owner == owner && popup.key == key && popup.life != Life::Exiting
        })
    }

    pub(super) fn by_root(&self, root: NodeId) -> Option<usize> {
        self.list.iter().position(|popup| popup.root == Some(root))
    }

    /// The counts again, after a change: at most [`MAX_POPUPS`] entries,
    /// and only at an open, a close, a dismissal or a motion's end.
    fn recount(&mut self) {
        let (mut open, mut fresh, mut owed, mut closing) = (0, 0, 0, 0);
        let mut gates = 0;
        let mut rules = Dismiss::NONE;
        for popup in &self.list {
            match popup.life {
                Life::Open => {
                    open += 1;
                    fresh += u8::from(popup.fresh);
                    rules = rules.with(popup.spec.dismiss);
                    if !popup.motion.done {
                        gates |= GATE_ENTERING;
                    }
                    if popup.owes_end {
                        gates |= GATE_SNAPPED;
                    }
                }
                Life::Owed(_) => owed += 1,
                Life::Closing | Life::Exiting => {
                    closing += 1;
                    gates |= if popup.motion.done {
                        GATE_FADED
                    } else {
                        GATE_FADING
                    };
                    if popup.owes_end {
                        gates |= GATE_SNAPPED;
                    }
                }
                Life::Latched => {}
            }
        }
        for (count, bit) in [(open, GATE_OPEN), (fresh, GATE_FRESH), (owed, GATE_OWED)] {
            if count > 0 {
                gates |= bit;
            }
        }
        if !self.heard.is_empty() {
            let modal = self.modal_open();
            if self.heard.iter().any(|heard| heard.due(modal)) {
                gates |= GATE_HEAR;
            }
        }
        (self.open, self.fresh, self.owed, self.closing) = (open, fresh, owed, closing);
        // A host move waits for its compare whatever the counts are now.
        (self.gates, self.rules) = (gates | (self.gates & GATE_HOST_MOVED), rules);
    }

    /// Whether a modal pop-up's root (a sheet's or an alert's) is mounted:
    /// open, owed its dismissal or fading out. A call after the modals
    /// waits for the last to go, so that a host that asks while it sees
    /// one is not called while it still sees one. Pop-ups only: a `MODAL`
    /// root mounted outside them, which [`super::EventCx::modal`] counts
    /// too, is none here.
    fn modal_open(&self) -> bool {
        self.list
            .iter()
            .any(|popup| popup.spec.modal && popup.root.is_some())
    }

    /// `node` asks for a call, `after_modal` or at the next dispatch, in
    /// frame `frame` (the debug build's check). A node already waiting
    /// keeps one entry, the sooner of its asks. False, asking nothing,
    /// when [`MAX_HEARD`] other nodes wait.
    fn hear(&mut self, node: NodeId, after_modal: bool, frame: u32) -> bool {
        #[cfg(debug_assertions)]
        self.note_ask(node, frame);
        #[cfg(not(debug_assertions))]
        let _ = frame;
        if let Some(heard) = self.heard.iter_mut().find(|heard| heard.node == node) {
            heard.after_modal &= after_modal;
        } else {
            let room = self.heard.len() < MAX_HEARD;
            debug_assert!(
                room,
                "{node:?} asked for a call while {MAX_HEARD} other nodes wait for theirs: refused"
            );
            if !room {
                return false;
            }
            self.heard.reserve_exact(MAX_HEARD - self.heard.len());
            self.heard.push(Heard { node, after_modal });
        }
        self.recount();
        true
    }

    /// A debug build's check that no node asks for a call in more than
    /// [`MAX_ASKS_IN_A_ROW`] frames in a row: each ask would owe the next
    /// dispatch, whose frame builds it to ask again, so the window would
    /// never idle. The runs of nodes that skipped a frame are dropped.
    #[cfg(debug_assertions)]
    fn note_ask(&mut self, node: NodeId, frame: u32) {
        self.asks
            .retain(|&(_, last, _)| last == frame || last.wrapping_add(1) == frame);
        let run = match self.asks.iter_mut().find(|(asker, ..)| *asker == node) {
            Some((_, last, run)) => {
                if *last != frame {
                    *last = frame;
                    *run = run.saturating_add(1);
                }
                *run
            }
            None => {
                self.asks.push((node, frame, 1));
                1
            }
        };
        assert!(
            run <= MAX_ASKS_IN_A_ROW,
            "{node:?} asked for a call in more than {MAX_ASKS_IN_A_ROW} frames in a row: its \
             window never idles. Ask from a Build that runs only when what it shows changes"
        );
    }

    /// Whether an open or owed pop-up is anchored to `node`. A fading one
    /// is drawn where it was and follows nothing, so its anchor's unmount
    /// need not walk to it.
    fn anchors(&self, node: NodeId) -> bool {
        self.list.iter().any(|popup| {
            matches!(popup.life, Life::Open | Life::Owed(_))
                && popup.spec.anchor.anchor_node() == Some(node)
        })
    }

    /// The first exiting entry's root, in open order, when the table is
    /// full. A closing one is never taken: it is the latch of a pop-up its
    /// owner still names, which would open again, so a table full of
    /// those refuses a new one, as a table full of latched ones does.
    fn evictable(&self) -> Option<NodeId> {
        if self.list.len() < MAX_POPUPS {
            return None;
        }
        self.list
            .iter()
            .find(|popup| popup.life == Life::Exiting)
            .and_then(|popup| popup.root)
    }

    #[cfg(feature = "mutants")]
    fn planted(&self, mutant: Planted) -> bool {
        self.mutant == Some(mutant)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn planted(&self, _mutant: Planted) -> bool {
        false
    }
}

/// What [`Kids::portal`](super::Kids::portal) does with a key it names.
pub(super) enum Naming {
    /// A new pop-up: mount it.
    New,
    /// Its open pop-up, rooted at the node: bind it.
    Kept(NodeId),
    /// Its pop-up was declared with another tier or hit rule, or modal
    /// changed: its entry is gone and its old root must unmount before a
    /// new one mounts.
    Remount(NodeId),
    /// Dismissed and not yet skipped by a Build of its owner: it stays
    /// closed (the latch).
    Closed,
}

impl Tree {
    fn popups(&self) -> Option<&Popups> {
        self.overlay.as_deref().map(|overlay| &overlay.popups)
    }

    /// The oldest fading pop-up's root, when the table is full: it ends at
    /// once to make room ([`Kids::portal`](super::Kids::portal)), so a
    /// quick reopen is never refused for fades.
    pub(super) fn evictable_popup(&self) -> Option<NodeId> {
        self.popups().and_then(Popups::evictable)
    }

    fn popups_mut(&mut self) -> Option<&mut Popups> {
        self.overlay
            .as_deref_mut()
            .map(|overlay| &mut overlay.popups)
    }

    /// The frame numbers wrapped: no modal ask may name a frame to come.
    pub(super) fn popups_wrapped(&mut self) {
        if let Some(popups) = self.popups_mut() {
            popups.ask_frame = None;
        }
    }

    /// The focus readers' compare ran: a host move no longer waits for it
    /// ([`GATE_HOST_MOVED`]).
    #[inline]
    pub(super) fn host_moves_compared(&mut self) {
        if let Some(popups) = self.popups_mut() {
            popups.gates &= !GATE_HOST_MOVED;
        }
    }

    /// Whether a modal pop-up's root is mounted ([`Popups::modal_open`]):
    /// what a call after the modals waits for, read by its ask too.
    pub(super) fn modal_popup_mounted(&self) -> bool {
        self.popups().is_some_and(Popups::modal_open)
    }

    /// `node` asks for one [`Event::Deadline`] at a dispatch: at the next
    /// one, or `after_modal`, at the first with no modal pop-up open. Asked
    /// in frame `frame`, for a debug build's check. Makes the cold box at
    /// the first ask, in a window with no pop-up too. A full list first
    /// drops the nodes that left. False when it is full.
    #[cold]
    #[inline(never)]
    pub(super) fn hear(&mut self, node: NodeId, after_modal: bool, frame: u32) -> bool {
        let Self { overlay, table, .. } = self;
        let popups = &mut overlay.get_or_insert_with(Box::default).popups;
        if popups.heard.len() >= MAX_HEARD {
            popups.heard.retain(|heard| table.contains(heard.node));
        }
        popups.hear(node, after_modal, frame)
    }

    /// A dispatch brought the user's input: a node that asks for a call in
    /// every frame the user drives (a drag that feeds a toast) is not one
    /// whose window never idles, so a debug build's runs start again.
    #[cfg(debug_assertions)]
    pub(super) fn forget_asks(&mut self) {
        if let Some(overlay) = self.overlay.as_deref_mut() {
            overlay.popups.asks.clear();
        }
    }

    /// `owner`'s pop-up `key`, named by its Build with `spec` in `host`'s
    /// children (see [`Self::mount_popup`]).
    pub(super) fn name_popup(
        &mut self,
        (owner, host): (NodeId, NodeId),
        key: u64,
        spec: PopupSpec,
    ) -> Naming {
        let Some(overlay) = self.overlay.as_deref_mut() else {
            return Naming::New;
        };
        let popups = &mut overlay.popups;
        let Some(i) = popups.find(owner, key) else {
            return Naming::New;
        };
        let pass = popups.pass;
        // Its host may be another pop-up's content, mounted again since: at
        // another tier, which raises this one's, or after it at the same
        // tier, which put that root above this one (the list is in mount
        // order, and a mount ends its tier's run).
        let host_at = self
            .table
            .ancestors(host)
            .last()
            .and_then(|root| popups.by_root(root));
        let raised = host_at.map_or(spec.tier, |j| popups.list[j].tier.max(spec.tier));
        let under = host_at.is_some_and(|j| j > i && popups.list[j].tier == popups.list[i].tier);
        let popup = &mut popups.list[i];
        // Each owner's Build ends in its sweep, which moves the pass on: an
        // entry seen in this pass was named, or mounted, in this Build.
        debug_assert!(
            popup.seen != pass,
            "{owner:?}'s Build named its pop-up {key} twice: the second reconcile would unmount \
             what the first named"
        );
        popup.seen = pass;
        let Some(root) = popup.root.filter(|_| popup.life == Life::Open) else {
            popups.latched_names = popups.latched_names.saturating_add(1);
            return Naming::Closed;
        };
        let old = popup.spec;
        if !self.table.contains(root) {
            // Never expected: an unmount of a pop-up's root drops its
            // entry ([`Tree::unmount`]). Opened again.
            popups.list.remove(i);
            popups.recount();
            self.sync_anchor(old.anchor);
            return Naming::New;
        }
        // A submenu whose menu was mounted again mounts again too, when it
        // would sit under that menu otherwise: at the tier the menu raises
        // it to now, after the menu in that tier's run.
        if old.tier != spec.tier
            || popup.tier != raised
            || under
            || old.hits != spec.hits
            || old.modal != spec.modal
            || old.focus != spec.focus
        {
            popups.list.remove(i);
            popups.recount();
            self.sync_anchor(old.anchor);
            return Naming::Remount(root);
        }
        // Named in another node than before (its declaring node remounted,
        // or the Build moved it): inside that one now ([`Self::logically_in`]),
        // which moves the answers of the focus's readers when it holds the
        // focus (compared at the re-test after the frame).
        if popup.host != host {
            popup.host = host;
            if self.reads_focus {
                popups.gates |= GATE_HOST_MOVED;
            }
        }
        if old.place != spec.place || old.anchor != spec.anchor {
            popup.spec = spec;
            // The side it took was chosen by the old rules: placed afresh,
            // with no sticky side ([`place`]'s `last`). Only a rect moved
            // on the same node (a cell's editor, a caret's list) keeps it
            // while it fits: a small move must not flip it (F-838).
            popup.fresh = true;
            popup.keep_side = old.place == spec.place
                && old.anchor.anchor_node().is_some()
                && old.anchor.anchor_node() == spec.anchor.anchor_node();
            popups.recount();
            self.sync_anchor(old.anchor);
            self.sync_anchor(spec.anchor);
        } else {
            popup.spec = spec;
            if old.dismiss != spec.dismiss {
                popups.recount();
            }
        }
        Naming::Kept(root)
    }

    /// Drop the entry of the pop-up rooted at `root`: its root is about to
    /// unmount for a new one (its body or props type changed), or was
    /// unmounted by hand ([`Tree::unmount`]), which closes it with no
    /// event; its owner's next naming opens it again. One dismissed already
    /// (a handler of its close unmounts it) stays closed while its owner
    /// names it, as after its exit.
    pub(super) fn forget_popup(&mut self, root: NodeId) {
        let Some(popups) = self.popups_mut() else {
            return;
        };
        let Some(i) = popups.by_root(root) else {
            return;
        };
        let anchor = popups.list[i].spec.anchor;
        if popups.list[i].life == Life::Closing {
            let popup = &mut popups.list[i];
            (popup.life, popup.root) = (Life::Latched, None);
        } else {
            popups.list.remove(i);
        }
        popups.recount();
        self.sync_anchor(anchor);
    }

    /// Mount `owner`'s new pop-up `key`: its root, with `body`, at build
    /// depth owner + 1, at the end of its tier's run of roots. `host` is
    /// the node whose children the declaring reconcile names: the owner, a
    /// node below it, or another pop-up's root (a pop-up declared in the
    /// content of one the same Build named).
    pub(super) fn mount_popup(
        &mut self,
        (owner, host): (NodeId, NodeId),
        key: u64,
        spec: PopupSpec,
        mount: MountSpec,
        body: Box<dyn Body>,
    ) -> Result<NodeId, NodeError> {
        let Some(owner_depth) = self.table.node(owner).map(NodeRef::depth) else {
            return Err(self.refuse(body, NodeError::Stale));
        };
        let popups = &mut self.overlay.get_or_insert_with(Box::default).popups;
        if popups.list.len() >= MAX_POPUPS {
            popups.refused = popups.refused.saturating_add(1);
            debug_assert!(
                false,
                "{owner:?} declared a pop-up past the window's {MAX_POPUPS}: refused"
            );
            return Err(self.refuse(body, NodeError::PopupsFull));
        }
        popups.list.reserve_exact(MAX_POPUPS - popups.list.len());
        let depth = if popups.planted(Planted::PortalBuildsFirst) {
            0
        } else if let Some(depth) = owner_depth.checked_add(1) {
            depth
        } else {
            return Err(self.refuse(body, NodeError::DepthOverflow));
        };
        // Declared inside another pop-up's tree, at least that one's tier.
        let tier = self
            .table
            .ancestors(host)
            .last()
            .and_then(|root| popups.by_root(root))
            .map_or(spec.tier, |i| popups.list[i].tier.max(spec.tier));
        let at = if popups.planted(Planted::TierIgnored) {
            At::End
        } else {
            insert_at(&self.table, popups, tier)
        };
        let pass = popups.pass;
        let mut flags = mount.flags | NodeFlags::OVERLAY;
        if spec.hits == Hits::Block || spec.modal {
            flags |= NodeFlags::POINTER;
        }
        if spec.focus == Focus::Into {
            // It takes the focus when its content cannot, and is no Tab
            // stop.
            flags |= NodeFlags::FOCUSABLE | NodeFlags::IN_SCOPE;
        }
        if spec.modal {
            flags |= NodeFlags::MODAL | NodeFlags::KEYS;
        }
        // One row, the placement row: its content hangs from it, so its
        // motion moves the content.
        let spec_root = MountSpec {
            flags,
            rows: 1,
            child_row: Some(0),
            ..mount
        };
        let root = self.mount_popup_root(depth, at, spec_root, body)?;
        let popups = self.popups_mut().expect("made above");
        popups.list.push(Popup {
            root: Some(root),
            owner,
            host,
            key,
            spec,
            tier,
            life: Life::Open,
            seen: pass,
            fresh: true,
            keep_side: false,
            took: false,
            cancel_asked: false,
            motion: Move::REST,
            drawn: Pose::REST,
            placed: None,
            hid: false,
            owes_end: false,
            anchor: Rect::from_xywh(0.0, 0.0, 0.0, 0.0),
            panel: Size::ZERO,
            ret: None,
        });
        popups.fling |= spec.hits == Hits::Block || spec.modal;
        let new = popups.list.len() - 1;
        popups.recount();
        if spec.modal {
            // A sheet closes the menus and popovers under it, as AppKit's
            // does: each open one declared a Float (a dropdown in an older
            // sheet too, whose tier was raised), but not one the new sheet
            // is declared in (a popover asking to confirm), which stays
            // under it, behind its scrim. Nothing is inside the sheet yet.
            for i in 0..new {
                let float = self.popups().and_then(|popups| {
                    let popup = &popups.list[i];
                    (popup.life == Life::Open && popup.spec.tier == Tier::Float)
                        .then_some(popup.root)
                        .flatten()
                });
                if float.is_some_and(|float| !self.logically_in(host, float)) {
                    self.owe_popup(i, Reason::ModalOpened);
                }
            }
        }
        self.table
            .set_core_flags(owner, NodeFlags::POPUP_OWNER, true);
        self.sync_anchor(spec.anchor);
        Ok(root)
    }

    /// The node that declared the pop-up `root` is the root of, or `None`
    /// when `root` roots no pop-up.
    pub(super) fn popup_host(&self, root: NodeId) -> Option<NodeId> {
        self.popups()
            .and_then(|popups| popups.by_root(root).map(|i| popups.list[i].host))
    }

    /// Whether `node` lies in `root`'s tree, logically: a pop-up's root
    /// counts as inside the node it was declared in (its host: the owner,
    /// or a node of another pop-up's content; not its anchor), so a node
    /// in a submenu is inside its menu, and one in a combo box's list
    /// inside the field when the field (or a node in it) declares the list;
    /// a list declared by a node around the field is outside it. So a
    /// pop-up anchored in a pop-up is declared inside it. O(depth), plus
    /// one table lookup per pop-up root passed.
    pub(super) fn logically_in(&self, node: NodeId, root: NodeId) -> bool {
        let mut at = node;
        // A host is never inside the pop-up declared in it, so each hop
        // leaves a pop-up root behind; the bound only keeps the walk finite.
        for _ in 0..=MAX_POPUPS {
            let mut top = at;
            for up in self.table.ancestors(at) {
                if up == root {
                    return true;
                }
                top = up;
            }
            let Some(host) = self.popup_host(top) else {
                return false;
            };
            at = host;
        }
        false
    }

    /// Give `anchor`'s node [`NodeFlags::POPUP_ANCHOR`] while a pop-up not
    /// yet gone is anchored to it, and take it away once none is.
    fn sync_anchor(&mut self, anchor: Anchor) {
        let Some(node) = anchor.anchor_node() else {
            return;
        };
        let on = self.popups().is_some_and(|popups| popups.anchors(node));
        self.table.set_core_flags(node, NodeFlags::POPUP_ANCHOR, on);
    }

    /// Mark pop-up `i` dismissed for `reason`: its root turns inert, the
    /// frame hides it ([`Phases::hide_owed`]), and [`Event::Dismiss`] waits
    /// for the dispatch.
    fn owe_popup(&mut self, i: usize, reason: Reason) {
        let Some(popups) = self.popups_mut() else {
            return;
        };
        let popup = &mut popups.list[i];
        if popup.life != Life::Open {
            return;
        }
        popup.life = Life::Owed(reason);
        let root = popup.root;
        popups.recount();
        let Some(root) = root else {
            return;
        };
        self.table.set_core_flags(root, NodeFlags::INERT, true);
        // The pop-ups declared in its content go with it, for its reason
        // (a submenu anchored to the window too), so a `ModalOpened`
        // cascade gives nothing back either.
        for j in 0..self.popups().map_or(0, |popups| popups.list.len()) {
            if self.hosted_open(j, root) {
                self.owe_popup(j, reason);
            }
        }
    }

    /// Whether pop-up `j` is open and declared in `root`'s tree (its host
    /// lies logically in it). One only anchored there, declared elsewhere,
    /// stays open while `root` fades, and is dismissed
    /// ([`Reason::AnchorGone`]) to its owner when `root` unmounts.
    fn hosted_open(&self, j: usize, root: NodeId) -> bool {
        self.popups().is_some_and(|popups| {
            let popup = &popups.list[j];
            popup.life == Life::Open
                && popup.root != Some(root)
                && self.logically_in(popup.host, root)
        })
    }

    /// Whether `node` lies in a fading pop-up's root ([`Life::fading`]):
    /// no focus stays or lands there and no portal declared there opens.
    /// One count when no pop-up fades; the walks otherwise. Every open
    /// pop-up hosted in a fading root closes with it, so its own root is
    /// enough; not one owed its dismissal, which [`Phases::settle_exits`]
    /// looks for as the root goes.
    pub(super) fn in_fading_root(&self, node: NodeId) -> bool {
        self.popups().is_some_and(|popups| {
            popups.closing > 0 && {
                let top = self.table.ancestors(node).last().unwrap_or(node);
                popups
                    .list
                    .iter()
                    .any(|popup| popup.life.fading() && popup.root == Some(top))
            }
        })
    }

    /// An unmount's walk met a gone node with `flags` among
    /// [`NodeFlags::POPUP_OWNER`] and [`NodeFlags::POPUP_ANCHOR`]: settled
    /// as the walk ends ([`Self::settle_popups`]).
    #[cold]
    #[inline(never)]
    pub(super) fn note_gone_popups(
        overlay: &mut Option<Box<super::overlay::Overlay>>,
        flags: NodeFlags,
    ) {
        let Some(overlay) = overlay.as_deref_mut() else {
            return;
        };
        if flags.contains(NodeFlags::POPUP_OWNER) {
            overlay.popups.gone |= ORPHANED;
        }
        if flags.contains(NodeFlags::POPUP_ANCHOR) {
            overlay.popups.gone |= ANCHOR_GONE;
        }
    }

    /// Whether an unmount's walk left pop-ups to settle.
    #[inline]
    pub(super) fn owes_popup_settle(&self) -> bool {
        self.popups().is_some_and(|popups| popups.gone != 0)
    }

    /// Save `place` for the pop-up rooted at `root`, pruning gone roots.
    #[cold]
    #[inline(never)]
    fn save_place(&mut self, root: NodeId, place: TabPlace) {
        let table = &self.table;
        let Some(popups) = self
            .overlay
            .as_deref_mut()
            .map(|overlay| &mut overlay.popups)
        else {
            return;
        };
        if popups.places.capacity() == 0 {
            popups.places.reserve_exact(MAX_POPUPS);
        }
        popups
            .places
            .retain(|&(of, _)| table.contains(of) && of != root);
        popups.places.push((root, place));
    }

    /// The place the pop-up rooted at `root` kept when it took the focus,
    /// without removing it.
    fn saved_place(&self, root: NodeId) -> Option<TabPlace> {
        let places = &self.popups()?.places;
        places.iter().find(|&&(of, _)| of == root).map(|&(_, p)| p)
    }

    /// The pop-up rooted at `root` took the focus from `at`, its return
    /// target (or its anchor, with none): `at`'s place, kept for its close
    /// ([`Self::take_place`]).
    #[cold]
    #[inline(never)]
    fn keep_place(&mut self, root: NodeId, at: NodeId) {
        let place = TabPlace::of(&self.table, at);
        self.save_place(root, place);
    }

    /// A pop-up's close gives the focus to no node: neither its return
    /// target `ret` nor its `anchor` can take it (disabled, hidden or
    /// gone). Tab keeps its place, as `AppKit`'s does: the next Tab or
    /// Shift-Tab with the focus still nowhere counts from `place`, the
    /// return target's place taken when the pop-up took the focus (the
    /// target itself while it is mounted, as if it held the focus, else
    /// where it was); with none (a pop-up that took no focus, and the
    /// focus went in later), from `ret`, else `anchor`, while mounted and
    /// not fading. The focus itself stays nowhere: no control the user did
    /// not pick gets it. A place Tab cannot start from then (one under a
    /// modal root, or in a pop-up) is passed over at that Tab
    /// ([`Phases::kept_tab_from`]); with none, Tab starts at the first
    /// stop. A close with no live, non-fading place keeps one an earlier
    /// close kept (a submenu's, closing with its menu, after the menu's).
    #[cold]
    #[inline(never)]
    pub(super) fn keep_tab_place(
        &mut self,
        ret: Option<NodeId>,
        anchor: Option<NodeId>,
        place: Option<TabPlace>,
    ) {
        let live_node = |node: &NodeId| self.table.contains(*node) && !self.in_fading_root(*node);
        let live_place = |place: &TabPlace| {
            place
                .levels
                .iter()
                .flatten()
                .any(|&(node, _)| live_node(&node))
        };
        let place = place.filter(live_place).or_else(|| {
            let at = ret.filter(live_node).or_else(|| anchor.filter(live_node))?;
            Some(TabPlace::of(&self.table, at))
        });
        if let Some(place) = place
            && let Some(popups) = self.popups_mut()
        {
            popups.tab_from = Some(place);
        }
    }

    /// The place the pop-up rooted at `root` kept when it took the focus
    /// ([`Self::keep_place`]): once.
    pub(super) fn take_place(&mut self, root: NodeId) -> Option<TabPlace> {
        let places = &mut self.popups_mut()?.places;
        let i = places.iter().position(|&(of, _)| of == root)?;
        Some(places.swap_remove(i).1)
    }

    /// The place a close kept for Tab ([`Self::keep_tab_place`]), as kept.
    pub(super) fn tab_from(&self) -> Option<TabPlace> {
        self.popups()?.tab_from
    }

    /// The focus moved to a node, or the app cleared it: Tab's kept place
    /// goes.
    #[inline]
    pub(super) fn drop_tab_place(&mut self) {
        if let Some(popups) = self.popups_mut()
            && popups.tab_from.is_some()
        {
            popups.tab_from = None;
        }
    }

    /// The end of an unmount whose walk met an owner or an anchor: the
    /// pop-ups of an owner that left close at once, with no event (their
    /// owner is gone), and their own pop-ups with them; an open pop-up whose
    /// anchor left is dismissed ([`Reason::AnchorGone`]).
    #[cold]
    #[inline(never)]
    pub(super) fn settle_popups(
        &mut self,
        edges: &mut super::edges::Edges,
        visits: &mut crate::visits::Visits,
        gone: &mut Vec<NodeId>,
        mut text: Option<&mut super::text::WindowText>,
    ) {
        loop {
            let Some(popups) = self.popups_mut() else {
                return;
            };
            let flags = std::mem::take(&mut popups.gone);
            if flags == 0 {
                return;
            }
            if flags & ANCHOR_GONE != 0 {
                for i in 0..self.popups().map_or(0, |popups| popups.list.len()) {
                    let anchor = self.popups().and_then(|popups| {
                        let popup = &popups.list[i];
                        (popup.life == Life::Open)
                            .then_some(popup.spec.anchor.anchor_node())
                            .flatten()
                    });
                    if anchor.is_some_and(|node| !self.table.contains(node)) {
                        self.owe_popup(i, Reason::AnchorGone);
                    }
                }
            }
            if flags & ORPHANED != 0 {
                loop {
                    let table = &self.table;
                    let Some(popups) = self.overlay.as_deref_mut().map(|o| &mut o.popups) else {
                        return;
                    };
                    let Some(i) = popups
                        .list
                        .iter()
                        .position(|popup| !table.contains(popup.owner))
                    else {
                        break;
                    };
                    let popup = popups.list.remove(i);
                    popups.recount();
                    if let Some(root) = popup.root.filter(|&root| self.table.contains(root)) {
                        // The focus in it goes nowhere: Tab keeps the place
                        // it came from.
                        let inside = match self.focus.filter(|&node| self.table.contains(node)) {
                            Some(node) => self.logically_in(node, root),
                            None => popup.took,
                        };
                        if inside {
                            let place = self.take_place(root);
                            let anchor = popup.spec.anchor.anchor_node();
                            self.keep_tab_place(popup.ret, anchor, place);
                        }
                        // The pop-ups declared inside it are orphaned by
                        // its walk, and settled by that unmount.
                        let _ =
                            self.unmount(edges, visits, gone, text.as_deref_mut(), root, |_| {});
                    }
                    self.sync_anchor(popup.spec.anchor);
                }
            }
        }
    }

    /// Place pop-up `i` by `rules` against `anchor`, from `last`'s side
    /// (`None` at its opening): its placement row into `delta` and its
    /// root's child offset.
    fn put(
        &mut self,
        i: usize,
        (anchor, rules): (Rect, Place),
        panel: Size,
        last: Option<Side>,
        (view, scale): (Size, f32),
        delta: &mut FrameDelta,
    ) {
        let Some(root) = self.popups().and_then(|popups| popups.list[i].root) else {
            return;
        };
        let (at, side) = place(anchor, panel, room(view), scale, rules, last);
        let anchor_mid = if side.is_vertical() {
            anchor.origin.x + anchor.size.width * 0.5 - at.x
        } else {
            anchor.origin.y + anchor.size.height * 0.5 - at.y
        };
        let offset = &mut self.child_offsets[root.index() as usize];
        if *offset != [at.x, at.y] {
            *offset = [at.x, at.y];
            self.offset_epoch += 1;
            self.wakes.note_scroll(root, self.offset_epoch);
        }
        let drops = self
            .popups()
            .is_some_and(|popups| popups.planted(Planted::PutDropsMotion));
        let Some(popups) = self.popups_mut() else {
            return;
        };
        let popup = &mut popups.list[i];
        popup.placed = Some(Placed {
            at,
            side,
            anchor_mid,
        });
        popup.anchor = anchor;
        popup.panel = panel;
        // Placed while it moves, it keeps the pose its row shows.
        let (root, placed) = (popup.root, popup.placed);
        let pose = if drops { Pose::REST } else { popup.drawn };
        self.write_pose((root, placed, panel), pose, delta);
    }

    /// Write a pop-up's placement row, from its root, placement and panel
    /// size: its panel at its place, in `pose`, slid toward its anchor and
    /// scaled about its pivot (the anchor's middle on the panel's near
    /// edge; its centre with no side). At scale 1 it is the bare
    /// translation. The row's one writer, so a placement made while it
    /// moves keeps the motion's pose. Whether it has the row.
    fn write_pose(
        &self,
        (root, placed, panel): (Option<NodeId>, Option<Placed>, Size),
        pose: Pose,
        delta: &mut FrameDelta,
    ) -> bool {
        let Some(node) = root.and_then(|root| self.table.node(root)) else {
            return false;
        };
        let Some(row) = node.rows().get(0) else {
            return false;
        };
        let parent = node
            .origin_row()
            .and_then(|origin| RowIndex::new(origin.index()).ok());
        let Some(placed) = placed else {
            // Never placed (its anchor gone at the opening): hidden where
            // it is.
            let mut local = RowLocal::new(parent, RowKind::Affine);
            local.opacity = pose.opacity;
            delta.write_row(row, local);
            return true;
        };
        let (width, height) = (panel.width.max(0.0), panel.height.max(0.0));
        // The anchor's middle along the near edge; a middle that is not a
        // number (a rect that is not), the panel's.
        let along = |extent: f32| {
            if placed.anchor_mid.is_finite() {
                placed.anchor_mid.clamp(0.0, extent)
            } else {
                extent * 0.5
            }
        };
        let s = pose.slide;
        let (slid, pivot) = match placed.side {
            Side::Below => (Point::new(0.0, -s), Point::new(along(width), 0.0)),
            Side::Above => (Point::new(0.0, s), Point::new(along(width), height)),
            Side::Right => (Point::new(-s, 0.0), Point::new(0.0, along(height))),
            Side::Left => (Point::new(s, 0.0), Point::new(width, along(height))),
            Side::Over { .. } => (Point::ZERO, Point::new(width * 0.5, height * 0.5)),
        };
        let (x, y) = (placed.at.x + slid.x, placed.at.y + slid.y);
        let k = pose.scale;
        #[allow(clippy::float_cmp, reason = "the rest pose's scale is 1 exactly")]
        let mut local = if k == 1.0 {
            RowLocal::new(parent, RowKind::Affine).with_translation(x, y)
        } else {
            RowLocal::new(parent, RowKind::Affine).with_affine([
                [k, 0.0],
                [0.0, k],
                [x + pivot.x * (1.0 - k), y + pivot.y * (1.0 - k)],
            ])
        };
        local.opacity = pose.opacity;
        delta.write_row(row, local);
        true
    }

    /// Whether the table holds an entry: the Build loop's gate for the
    /// sweep. One count in a window with the overlay box.
    #[inline]
    pub(super) fn declares_popups(&self) -> bool {
        self.popups().is_some_and(|popups| !popups.list.is_empty())
    }

    /// The size of the root's panel, its first child (none: zero).
    fn panel_of(&self, root: NodeId) -> Size {
        self.table
            .children(root)
            .and_then(|kids| kids.first())
            .map_or(Size::ZERO, |panel| {
                let [_, _, width, height] = self.rects[panel.index() as usize];
                Size::new(width, height)
            })
    }

    /// The anchor rect a pop-up is placed against, and its rules: `None`
    /// when its anchor node is gone, hidden or clipped out of view.
    fn target(&self, spec: PopupSpec, panel: Size, view: Size) -> Option<(Rect, Place)> {
        match spec.anchor {
            Anchor::Window(edge) => Some(window_target(edge, view, panel, spec.place)),
            Anchor::Node { node, rect } => self.anchor_rect(node, rect).map(|at| (at, spec.place)),
        }
    }

    /// `node`'s rect, or `rect` in its units, in the window: its layout
    /// rect plus its strict ancestors' rects and child offsets, as hits
    /// sum them. `None` when it is not mounted or not laid out (a parent's
    /// run did not measure it), or when its visible part, cut by its own
    /// rect (for a `rect` in it) and every ancestor's, is empty, as a hit
    /// is cut. A zero-size rect (a click point) is visible on its edges.
    fn anchor_rect(&self, node: NodeId, rect: Option<[f32; 4]>) -> Option<Rect> {
        if !self.table.contains(node) {
            return None;
        }
        let index = node.index() as usize;
        self.entries[index].committed?;
        let [_, _, width, height] = self.rects[index];
        let [x, y, w, h] = rect.unwrap_or([0.0, 0.0, width, height]);
        let mut full = [x, y, x + w, y + h];
        let mut seen = full;
        clip(&mut seen, width, height);
        let mut at = node;
        loop {
            let [dx, dy, ..] = self.rects[at.index() as usize];
            shift(&mut full, dx, dy);
            shift(&mut seen, dx, dy);
            let Some(parent) = self.table.node(at).and_then(NodeRef::parent) else {
                break;
            };
            let [ox, oy] = self.child_offsets[parent.index() as usize];
            shift(&mut full, ox, oy);
            shift(&mut seen, ox, oy);
            let [_, _, pw, ph] = self.rects[parent.index() as usize];
            clip(&mut seen, pw, ph);
            at = parent;
        }
        let open = |lo: f32, hi: f32, point: bool| if point { lo <= hi } else { lo < hi };
        (open(seen[0], seen[2], w <= 0.0) && open(seen[1], seen[3], h <= 0.0))
            .then(|| Rect::from_xywh(full[0], full[1], full[2] - full[0], full[3] - full[1]))
    }
}

/// The part of a `view`-sized window a pop-up may use, from the window's
/// origin: the bounds every placement keeps a panel in, and what
/// [`super::Lease::popup_room`] answers. The whole window for now. One
/// function, so a change (a title bar taken off) reaches both.
fn room(view: Size) -> Rect {
    Rect::from_xywh(0.0, 0.0, view.width, view.height)
}

/// `edges` (`[x0, y0, x1, y1]`) moved by `(dx, dy)`.
fn shift(edges: &mut [f32; 4], dx: f32, dy: f32) {
    edges[0] += dx;
    edges[1] += dy;
    edges[2] += dx;
    edges[3] += dy;
}

/// `edges` (`[x0, y0, x1, y1]`) cut by the box `0..width`, `0..height`.
fn clip(edges: &mut [f32; 4], width: f32, height: f32) {
    edges[0] = edges[0].max(0.0);
    edges[1] = edges[1].max(0.0);
    edges[2] = edges[2].min(width);
    edges[3] = edges[3].min(height);
}

/// A window anchor as a point at `edge` of a `view`-sized window, with
/// the side, alignment and flip its edge gives `rules`.
fn window_target(edge: Edge, view: Size, panel: Size, rules: Place) -> (Rect, Place) {
    let (w, h) = (view.width, view.height);
    let (x, y, side, align) = match edge {
        Edge::Top => (w * 0.5, 0.0, Side::Below, Align::Center),
        Edge::Bottom => (w * 0.5, h, Side::Above, Align::Center),
        Edge::Left => (0.0, h * 0.5, Side::Right, Align::Center),
        Edge::Right => (w, h * 0.5, Side::Left, Align::Center),
        Edge::TopLeft => (0.0, 0.0, Side::Below, Align::Min),
        Edge::TopRight => (w, 0.0, Side::Below, Align::Max),
        Edge::BottomLeft => (0.0, h, Side::Above, Align::Min),
        Edge::BottomRight => (w, h, Side::Above, Align::Max),
        Edge::Center => (
            w * 0.5,
            h * 0.5,
            Side::Over {
                row_y: panel.height * 0.5,
            },
            Align::Center,
        ),
    };
    (
        Rect::from_xywh(x, y, 0.0, 0.0),
        Place {
            side,
            align,
            flip: false,
            shift: true,
            ..rules
        },
    )
}

/// Where a new root of `tier` goes among the roots: before the first root
/// of an open pop-up of a higher tier, else last. Root order is the band's
/// draw order and, reversed, the overlay roots' hit order.
fn insert_at(table: &NodeTable, popups: &Popups, tier: Tier) -> At {
    table
        .roots()
        .iter()
        .find(|&root| {
            popups
                .by_root(root)
                .is_some_and(|i| popups.list[i].tier > tier)
        })
        .map_or(At::End, At::Before)
}

impl Phases {
    /// The window's pop-ups, counted.
    #[must_use]
    pub fn popups(&self) -> PopupStats {
        let Some(popups) = self.tree.popups() else {
            return PopupStats::default();
        };
        PopupStats {
            open: popups.open,
            owed: popups.owed,
            latched: popups
                .list
                .iter()
                .filter(|popup| popup.life == Life::Latched)
                .count() as u8,
            closing: popups.closing,
            latched_names: popups.latched_names,
            refused: popups.refused,
        }
    }

    /// Where the pop-up rooted at `root` was placed last: `None` before its
    /// first placement, and for a node that roots no open pop-up. A fading
    /// one keeps the place it fades at.
    #[must_use]
    pub fn popup_placed(&self, root: NodeId) -> Option<Placed> {
        let popups = self.tree.popups()?;
        let popup = &popups.list[popups.by_root(root)?];
        (popup.life == Life::Open || popup.life.fading())
            .then_some(popup.placed)
            .flatten()
    }

    /// The part of the window a pop-up may use ([`room`]), at the viewport
    /// now: a resize counts at once, before its frame.
    pub(super) fn popup_room(&self) -> Rect {
        room(self.viewport())
    }

    /// The pop-up table's gate bits ([`GATE_OPEN`] and the rest): one
    /// load, 0 in a window with no table.
    #[inline]
    pub(super) fn popup_gates(&self) -> u16 {
        self.tree.popups().map_or(0, |popups| popups.gates)
    }

    /// Whether a pop-up waits for its opening placement.
    #[inline]
    pub(super) fn popups_fresh(&self) -> bool {
        self.popup_gates() & GATE_FRESH != 0
    }

    /// Whether a pop-up is open: the anchor pass's gate.
    #[inline]
    pub(super) fn popups_open(&self) -> bool {
        self.popup_gates() & GATE_OPEN != 0
    }

    /// Whether a dismissal waits for the next dispatch.
    #[inline]
    pub(super) fn popups_owed(&self) -> bool {
        self.popup_gates() & GATE_OWED != 0
    }

    /// Whether a frame is owed for the table: a dismissal or a call to
    /// deliver (its dispatch runs before that frame), an enter or a fade
    /// not yet drawn to its end, or an end row owed since a cover. An
    /// unsampled frame ends every motion, so a loop of them never keeps
    /// asking.
    #[inline]
    pub(super) fn popups_want_frame(&self) -> bool {
        self.popup_gates() & (GATE_OWED | GATE_FADING | GATE_ENTERING | GATE_SNAPPED | GATE_HEAR)
            != 0
    }

    /// Whether a pop-up enters or fades, is over with its exit and waits to
    /// unmount, or owes its end row: the motion pass's gate.
    #[inline]
    pub(super) fn popups_moving(&self) -> bool {
        self.popup_gates() & (GATE_ENTERING | GATE_FADING | GATE_FADED | GATE_SNAPPED) != 0
    }

    /// Whether a pop-up fades out, or is over with its exit and waits to
    /// unmount: the exits' gate ([`Self::settle_exits`]).
    #[inline]
    pub(super) fn popups_closing(&self) -> bool {
        self.popup_gates() & (GATE_FADING | GATE_FADED) != 0
    }

    /// Whether the re-test owes the table work ([`Self::rehover`]'s cold
    /// half): a fade to settle, or a host move to compare. Enters and owed
    /// end rows are in the mask only to keep it one run of bits, a single
    /// test; the cold half finds nothing for them.
    #[inline]
    pub(super) fn popups_rehover(&self) -> bool {
        self.popup_gates()
            & (GATE_FADING | GATE_FADED | GATE_ENTERING | GATE_SNAPPED | GATE_HOST_MOVED)
            != 0
    }

    /// Whether a pop-up was named in another node since the focus readers'
    /// last compare ([`GATE_HOST_MOVED`]).
    #[inline]
    pub(super) fn popup_host_moved(&self) -> bool {
        self.popup_gates() & GATE_HOST_MOVED != 0
    }

    /// Whether a dismissal is owed, a pop-up fades or a call is due: the
    /// dispatch's gate ([`Self::popups_owed`], [`Self::popups_closing`],
    /// [`Self::popups_hear`]), one load and one test.
    #[inline]
    pub(super) fn popups_settle(&self) -> bool {
        self.popup_gates() & (GATE_OWED | GATE_FADING | GATE_FADED | GATE_HEAR) != 0
    }

    /// Whether a node's call is due ([`Self::deliver_heard`]).
    #[inline]
    pub(super) fn popups_hear(&self) -> bool {
        self.popup_gates() & GATE_HEAR != 0
    }

    /// The calls due, in ask order: each node that asked for the next
    /// dispatch, and each that waited for no modal pop-up to be open once
    /// none is, hears one [`Event::Deadline`] at `now` ([`crate::input::Pass::Direct`]),
    /// as a deadline it armed for `now` would, but also while the window
    /// is covered, when deadlines wait (a host that must not run its
    /// clock unseen reads that itself). A node that left hears
    /// nothing. The entries go before the first is heard, so a handler's
    /// new ask is a new entry, heard at the next delivery: a call never
    /// asks for itself. A focus a handler asked for is the caller's to
    /// take.
    #[cold]
    #[inline(never)]
    pub(super) fn deliver_heard(&mut self, now: Instant) {
        let Some(popups) = self.tree.popups_mut() else {
            return;
        };
        let modal = popups.modal_open();
        let mut due = [None; MAX_HEARD];
        let mut len = 0;
        popups.heard.retain(|&heard| {
            let now_due = heard.due(modal);
            if now_due {
                due[len] = Some(heard.node);
                len += 1;
            }
            !now_due
        });
        popups.recount();
        for node in due.into_iter().flatten() {
            if self.tree.table.contains(node) {
                self.deliver_held(
                    node,
                    &Event::Deadline { at: now },
                    None,
                    Stamp::at(now),
                    now,
                );
            }
        }
        // A hovered node a call's handler unmounted hears its `Leave` now,
        // before the focus it asked moves.
        self.leave_gone_owed(Stamp::at(now), now);
    }

    /// After `owner`'s Build, in a window whose table holds an entry: when
    /// it declares pop-ups, the ones its Build did not name close (the
    /// sweep). One flag test for a node that declares none.
    #[inline]
    pub(super) fn after_owner_build(&mut self, owner: NodeId) {
        if self
            .tree
            .table
            .node(owner)
            .is_some_and(|node| node.flags().contains(NodeFlags::POPUP_OWNER))
        {
            self.sweep_popups(owner);
        }
    }

    /// The sweep of `owner`'s pop-ups at its Build's end: an open or owed
    /// one it did not name closes, with no event (its owner closed it), as
    /// [`Life::Exiting`] ([`Self::start_exit`]); a latched or closing one it
    /// did not name is let go, so its next naming opens it afresh.
    #[cold]
    #[inline(never)]
    fn sweep_popups(&mut self, owner: NodeId) {
        let skips = self.popup_planted(Planted::PortalNotSwept);
        let Some(popups) = self.tree.popups_mut() else {
            return;
        };
        let pass = popups.pass;
        popups.pass = pass.wrapping_add(1);
        if skips {
            return;
        }
        loop {
            let Some(popups) = self.tree.popups_mut() else {
                return;
            };
            let Some(i) = popups.list.iter().position(|popup| {
                popup.owner == owner && popup.seen != pass && popup.life != Life::Exiting
            }) else {
                break;
            };
            let popup = popups.list[i];
            if popup.life == Life::Closing {
                popups.list[i].life = Life::Exiting;
                continue;
            }
            if popup.life == Life::Latched {
                popups.list.remove(i);
                popups.recount();
                self.tree.sync_anchor(popup.spec.anchor);
                continue;
            }
            // One swapped for a sheet in one Build gives nothing back: the
            // sheet's opening finds its return target ([`Self::open_focus`]).
            if popup.life != Life::Owed(Reason::ModalOpened)
                && let Some(root) = popup.root
            {
                let anchor = popup.spec.anchor.anchor_node();
                self.restore_focus(root, popup.ret, anchor, popup.took);
            }
            self.start_exit(i, Life::Exiting, false);
        }
        let declares = self
            .tree
            .popups()
            .is_some_and(|popups| popups.list.iter().any(|popup| popup.owner == owner));
        if !declares {
            self.tree
                .table
                .set_core_flags(owner, NodeFlags::POPUP_OWNER, false);
        }
    }

    /// The Place→Paint boundary: each pop-up opened or re-declared with
    /// other rules is placed afresh, so its first Paint and Props know its
    /// side. Before the loops' and wakes' checks, which see its offset.
    /// Returns whether it wrote a row, which the frame shows (a re-declare
    /// may change nothing else).
    #[cold]
    #[inline(never)]
    pub(super) fn place_opened(&mut self, delta: &mut FrameDelta) -> bool {
        let (view, scale) = (self.viewport(), self.layout.scale);
        let Some(popups) = self.tree.popups_mut() else {
            return false;
        };
        popups.view.get_or_insert((view, scale));
        let len = popups.list.len();
        let mut wrote = false;
        for i in 0..len {
            let Some(popup) = self.tree.popups_mut().map(|popups| &mut popups.list[i]) else {
                return wrote;
            };
            if !std::mem::take(&mut popup.fresh) || popup.life != Life::Open {
                continue;
            }
            let (spec, root, last) = (popup.spec, popup.root, popup.placed.map(|p| p.side));
            let keeps = std::mem::take(&mut popup.keep_side);
            let opening = popup.placed.is_none();
            let Some(root) = root.filter(|&root| self.tree.table.contains(root)) else {
                continue;
            };
            let panel = self.tree.panel_of(root);
            let Some((anchor, rules)) = self.tree.target(spec, panel, view) else {
                self.tree.owe_popup(i, Reason::AnchorGone);
                continue;
            };
            // Its enter starts at its opening placement, drawn from its
            // far end by this frame's motion pass.
            let enter = spec.enter.under(self.tree.motion_mode());
            if opening && enter.moves() && !self.tree.is_occluded() {
                let from = Pose::away(enter);
                if let Some(popup) = self.tree.popups_mut().map(|popups| &mut popups.list[i]) {
                    popup.motion = Move::new(enter, from, Pose::REST);
                    popup.drawn = from;
                }
            }
            // Re-declared rules start afresh: the old side was theirs. A
            // rect moved on the same node keeps it while it fits (F-838).
            let last = (keeps
                || self
                    .tree
                    .popups()
                    .is_some_and(|popups| popups.planted(Planted::StickyOnRedeclare)))
            .then_some(last)
            .flatten();
            self.tree
                .put(i, (anchor, rules), panel, last, (view, scale), delta);
            wrote = true;
            if opening {
                self.open_focus(i, root, spec.focus);
            }
        }
        if let Some(popups) = self.tree.popups_mut() {
            popups.recount();
        }
        wrote
    }

    /// The anchor pass, after Props: each open pop-up whose anchor rect,
    /// panel size or window changed is placed again, keeping its side while
    /// it fits, in this frame; on a FULL frame every one writes its row.
    /// One whose anchor left is dismissed, and one with
    /// [`Dismiss::ANCHOR_MOVE`] whose anchor moved. Returns whether it
    /// wrote a row, which the frame shows.
    #[inline(never)]
    pub(super) fn follow_popups(&mut self, full: bool, delta: &mut FrameDelta) -> bool {
        let (view, scale) = (self.viewport(), self.layout.scale);
        let epoch = self.tree.offset_epoch;
        let ignores_epoch = self.popup_planted(Planted::AnchorPassIgnoresEpoch);
        let drops = self.popup_planted(Planted::FullFrameDropsPlacement);
        let remeasures = self.popup_planted(Planted::PlaceRemeasures);
        let fires = self.popup_planted(Planted::DismissFiredInFrame);
        let Some(popups) = self.tree.popups_mut() else {
            return false;
        };
        let new_view = popups.view != Some((view, scale));
        let scrolled = popups.seen_epoch != epoch && !ignores_epoch;
        if !(full
            || scrolled
            || new_view
            || !self.layout.moved.is_empty()
            || !self.layout.resized.is_empty()
            || self.layout.hides)
        {
            return false;
        }
        let mut wrote = false;
        let len = popups.list.len();
        for i in 0..len {
            let Some(popup) = self
                .tree
                .popups()
                .and_then(|popups| popups.list.get(i))
                .copied()
            else {
                break;
            };
            if popup.life != Life::Open {
                continue;
            }
            let Some(root) = popup.root.filter(|&root| self.tree.table.contains(root)) else {
                continue;
            };
            let panel = self.tree.panel_of(root);
            let Some((anchor, rules)) = self.tree.target(popup.spec, panel, view) else {
                self.tree.owe_popup(i, Reason::AnchorGone);
                continue;
            };
            let moved = anchor != popup.anchor;
            if !(moved || new_view || panel != popup.panel || popup.placed.is_none())
                && (!full || drops)
            {
                continue;
            }
            if moved && popup.placed.is_some() && popup.spec.dismiss.contains(Dismiss::ANCHOR_MOVE)
            {
                self.tree.owe_popup(i, Reason::AnchorMoved);
                continue;
            }
            let last = popup.placed.map(|placed| placed.side);
            self.tree
                .put(i, (anchor, rules), panel, last, (view, scale), delta);
            if remeasures {
                let Tree { table, work, .. } = &mut self.tree;
                dirty(table, work, root, MEASURE);
            }
            wrote = true;
        }
        let epoch = self.tree.offset_epoch;
        if let Some(popups) = self.tree.popups_mut() {
            popups.seen_epoch = epoch;
            popups.view = Some((view, scale));
        }
        if fires && self.popups_owed() {
            // The frame reads no clock: the paint clock's last sample.
            let at = self.tree.paint.scratch.time.sample;
            self.deliver_dismissals(Stamp::at(at), at);
        }
        wrote
    }

    /// Each pop-up owed a dismissal is hidden by its placement row
    /// (opacity 0) in the frame that owes it: gone from the picture a
    /// frame before its dismissal unmounts it, and never drawn unplaced (a
    /// pop-up whose anchor was gone at its opening). One that will fade
    /// ([`Self::move_popups`]) stays drawn until its fade starts. A FULL
    /// frame writes the row again. Returns whether it wrote one. The row hides the
    /// root's content, which hangs from it; the root's own records hang
    /// from its origin row, so a root's body draws its panel as content,
    /// never itself.
    #[cold]
    #[inline(never)]
    pub(super) fn hide_owed(&mut self, full: bool, delta: &mut FrameDelta) -> bool {
        let skips = self.popup_planted(Planted::OwedStaysDrawn);
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        let mut wrote = false;
        for i in 0..len {
            let Some(popup) = self.tree.popups().map(|popups| popups.list[i]) else {
                break;
            };
            // One that will fade stays drawn until its fade starts, at its
            // delivery ([`Self::move_popups`]); a FULL frame writes the pose
            // it holds.
            let fades = self.exit_of(&popup).is_some();
            if skips || !matches!(popup.life, Life::Owed(_)) || ((popup.hid || fades) && !full) {
                continue;
            }
            if popup.root.is_none() {
                continue;
            }
            // One that will play its exit holds the pose it was drawn in.
            let pose = if fades {
                popup.drawn
            } else {
                Pose {
                    opacity: 0.0,
                    ..popup.drawn
                }
            };
            if self
                .tree
                .write_pose((popup.root, popup.placed, popup.panel), pose, delta)
            {
                wrote = true;
                if let Some(popups) = self.tree.popups_mut() {
                    popups.list[i].hid = !fades;
                    popups.list[i].drawn = pose;
                }
            }
        }
        wrote
    }

    /// A new viewport: each open pop-up with [`Dismiss::RESIZE`] is
    /// dismissed; the rest are placed again by the next anchor pass.
    #[cold]
    #[inline(never)]
    pub(super) fn resize_popups(&mut self) {
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        for i in 0..len {
            let resizes = self.tree.popups().is_some_and(|popups| {
                let popup = &popups.list[i];
                popup.life == Life::Open && popup.spec.dismiss.contains(Dismiss::RESIZE)
            });
            if resizes {
                self.tree.owe_popup(i, Reason::Resize);
            }
        }
    }

    /// The dismissals found since the last delivery, in open order:
    /// [`Event::Dismiss`] to each root ([`crate::input::Pass::Direct`]).
    /// The pop-up then closes, latched, its root mounted and inert
    /// ([`Life::Closing`], [`Self::start_exit`]) until its exit is over: with
    /// none, until [`Self::settle_exits`] in this dispatch, which first moves
    /// the focus out of it.
    /// Then the hovered nodes that went hear their `Leave`. A focus
    /// its handler asked for is the caller's to take.
    #[cold]
    #[inline(never)]
    pub(super) fn deliver_dismissals(&mut self, stamp: Stamp, now: Instant) {
        while let Some(popups) = self.tree.popups_mut() {
            let Some((i, reason)) = popups.list.iter().enumerate().find_map(|(i, popup)| {
                if let Life::Owed(reason) = popup.life {
                    Some((i, reason))
                } else {
                    None
                }
            }) else {
                break;
            };
            let popup = popups.list[i];
            let anchor = popup.spec.anchor;
            let root = popup.root.filter(|&root| self.tree.table.contains(root));
            // A close by a modal's opening gives nothing back (its return
            // target is below that modal); asked before the event, so a
            // focus its handler asks for wins.
            if let Some(root) = root
                && reason != Reason::ModalOpened
            {
                self.restore_focus(root, popup.ret, anchor.anchor_node(), popup.took);
            }
            self.start_exit(i, Life::Closing, true);
            if let Some(root) = root {
                self.retire_root(root, stamp, now);
                // A handler of the retire's events may unmount it by hand.
                if self.tree.table.contains(root) {
                    self.deliver_held(root, &Event::Dismiss { reason }, None, stamp, now);
                }
            }
        }
        // A hovered node a dismissal's handler unmounted hears its `Leave`
        // now, before the focus it asked moves.
        self.leave_gone_owed(stamp, now);
    }

    /// The exit `popup` plays, closing now, from the pose its row shows:
    /// none with no exit under the motion mode, nothing drawn (never
    /// placed, hidden, or its row showing opacity 0), or the window
    /// covered. Its far end
    /// is never nearer rest than that pose (the smaller scale, the longer
    /// slide; a fade's opacity 0, else the pose's), and its length is the
    /// exit's times the largest share of the way left on a channel it
    /// moves; with none left it plays nothing.
    fn exit_of(&self, popup: &Popup) -> Option<Move> {
        let exit = popup.spec.exit.under(self.tree.motion_mode());
        let from = popup.drawn;
        if !exit.moves()
            || popup.placed.is_none()
            || popup.hid
            || from.shown()[0] == 0
            || self.tree.is_occluded()
        {
            return None;
        }
        let to = Pose {
            opacity: if exit.fade { 0.0 } else { from.opacity },
            scale: exit.scale.min(from.scale),
            slide: exit.slide.max(from.slide),
        };
        let mut share = 0.0_f32;
        if exit.fade {
            share = share.max(from.opacity);
        }
        if exit.scale < 1.0 {
            share = share.max((from.scale - exit.scale) / (1.0 - exit.scale));
        }
        if exit.slide > 0.0 {
            share = share.max((exit.slide - from.slide) / exit.slide);
        }
        let ms = (f32::from(exit.ms) * share.min(1.0)).ceil() as u16;
        (ms > 0).then(|| Move::new(Motion { ms, ..exit }, from, to))
    }

    /// Pop-up `i` closes, as `life` ([`Life::Closing`] or
    /// [`Life::Exiting`]): its root stays mounted and inert, and its exit
    /// plays from the pose its row shows (an enter cut short included) from
    /// the next sampled frame. With no exit to play it is over already: a
    /// frame built before the root unmounts draws it hidden. The nodes under
    /// the pointer are tested again (the page there hears `Enter` now, not
    /// at the unmount), and the pop-ups declared in its content close with
    /// it.
    ///
    /// Every close comes this way, so that a node in it with the focus hears
    /// [`Event::FocusLost`] while it is mounted ([`Self::settle_exits`]).
    /// The root unmounts with no event where no close can be told: with its
    /// owner, as another kind of pop-up is declared in its place, by hand.
    ///
    /// `retired`: its caller retires the root now ([`Self::retire_root`]),
    /// else the next dispatch or re-test does ([`Self::settle_exits`]).
    fn start_exit(&mut self, i: usize, life: Life, retired: bool) {
        let exit = self
            .tree
            .popups()
            .and_then(|popups| self.exit_of(&popups.list[i]));
        let Some(popups) = self.tree.popups_mut() else {
            return;
        };
        let popup = &mut popups.list[i];
        popup.life = life;
        popup.owes_end = exit.is_none();
        popup.motion = Move {
            retired,
            ..exit.unwrap_or(Move {
                from: popup.drawn,
                to: popup.drawn,
                ..Move::REST
            })
        };
        let (root, anchor) = (popup.root, popup.spec.anchor);
        popups.recount();
        self.tree.sync_anchor(anchor);
        let Some(root) = root else {
            return;
        };
        self.tree.table.set_core_flags(root, NodeFlags::INERT, true);
        self.tree.restructures += 1;
        self.hand_target_on(i, root);
        self.close_hosted(root);
    }

    /// Pop-up `i`, rooted at `root`, closes: another one that would give the
    /// focus back into it gives it back where this one does. An alert beside
    /// its sheet outlives the sheet, and the page has the focus after it.
    fn hand_target_on(&mut self, i: usize, root: NodeId) {
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        let ret = self.tree.popups().and_then(|popups| popups.list[i].ret);
        for j in (0..len).filter(|&j| j != i) {
            let into = self.tree.popups().and_then(|popups| popups.list[j].ret);
            if into.is_some_and(|node| self.tree.logically_in(node, root))
                && let Some(popups) = self.tree.popups_mut()
            {
                popups.list[j].ret = ret;
            }
        }
    }

    /// The open pop-ups declared in `root`'s tree, closing with it and
    /// with no event of their own (their declaring content goes), as
    /// [`Life::Exiting`].
    fn close_hosted(&mut self, root: NodeId) {
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        while let Some(j) = (0..len).find(|&j| self.tree.hosted_open(j, root)) {
            self.start_exit(j, Life::Exiting, false);
        }
    }

    /// At a dispatch's start and end and a re-test: each closing root not
    /// yet retired gives up its input ([`Self::retire_root`]). Then the focus
    /// moves where it was asked to, so that a node in one hears that it lost
    /// it. Then each whose exit is over unmounts, with no event: a closing
    /// one is latched, an exiting one's entry goes. An exit is over once a
    /// frame drew its end, at a cover ([`Self::end_motions`]), and from the
    /// start when there is none to play ([`Self::start_exit`]).
    #[cold]
    #[inline(never)]
    pub(super) fn settle_exits(&mut self, stamp: Stamp, now: Instant) {
        // Searched afresh each time: a handler of the cancel may change the
        // table.
        loop {
            let Some(popups) = self.tree.popups_mut() else {
                return;
            };
            let Some(i) = popups
                .list
                .iter()
                .position(|popup| popup.life.fading() && !popup.motion.retired)
            else {
                break;
            };
            popups.list[i].motion.retired = true;
            let root = popups.list[i].root;
            if let Some(root) = root.filter(|&root| self.tree.table.contains(root)) {
                self.retire_root(root, stamp, now);
            }
        }
        self.take_asked(stamp, now);
        loop {
            let Some(popups) = self.tree.popups_mut() else {
                return;
            };
            let Some(i) = popups
                .list
                .iter()
                .position(|popup| popup.life.fading() && popup.motion.done)
            else {
                return;
            };
            let popup = &mut popups.list[i];
            let root = popup.root.take();
            if popup.life == Life::Closing {
                popup.life = Life::Latched;
            } else {
                popups.list.remove(i);
            }
            popups.recount();
            let focused =
                |root| (self.focused()).is_some_and(|at| self.tree.logically_in(at, root));
            if root.is_some_and(focused) {
                // In a pop-up of its content that a modal's opening closes and
                // that has not heard it yet: it goes with this root.
                self.drop_focus(stamp, now);
            }
            if let Some(root) = root.filter(|&root| self.tree.table.contains(root)) {
                let _ = self.tree.unmount(
                    &mut self.edges,
                    &mut self.visits,
                    &mut self.gone,
                    self.text.as_deref_mut(),
                    root,
                    |_| {},
                );
                if self.owes_frees() {
                    self.free_owned();
                }
            }
        }
    }

    /// The motion pass, after the anchor pass: each pop-up that enters or
    /// exits takes this frame's pose on the frame clock, from its first
    /// sampled frame (drawn a frame period in). A pose that shows as its
    /// end is its end, so an eased tail that would draw nothing new ends
    /// there; an unsampled frame draws each at its end. An enter's end is
    /// its rest, written as the bare row; an exit's is drawn hidden, and
    /// marks it done: it unmounts at the next dispatch or re-test
    /// ([`Self::settle_exits`]). A row is written when what it shows
    /// changes, when it ends anywhere but its exact end, on a FULL frame,
    /// and for an end owed since a cover. Returns whether it wrote one.
    #[cold]
    #[inline(never)]
    pub(super) fn move_popups(&mut self, full: bool, delta: &mut FrameDelta) -> bool {
        let sampled = self.tree.is_sampled_frame();
        let now = self.tree.paint.scratch.time.sample;
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        let (mut wrote, mut changed) = (false, false);
        for i in 0..len {
            let Some(&Popup {
                life,
                root,
                placed,
                panel,
                mut motion,
                drawn,
                owes_end,
                ..
            }) = self.tree.popups().map(|popups| &popups.list[i])
            else {
                break;
            };
            let entering = life == Life::Open && !motion.done;
            let exiting = life.fading();
            let owed = owes_end && (life == Life::Open || exiting);
            if !(entering || exiting || owed) || (motion.done && !owed && !full) {
                continue;
            }
            let end = if exiting {
                Pose {
                    opacity: 0.0,
                    ..motion.to
                }
            } else {
                motion.to
            };
            let mut pose = if motion.done || !sampled {
                end
            } else {
                let start = *motion
                    .start
                    .get_or_insert_with(|| now.checked_sub(FIRST_FRAME_LEAD).unwrap_or(now));
                let ms = f32::from(motion.ms.clamp(1, Motion::MAX_MS));
                let t = now.saturating_duration_since(start).as_secs_f32() * 1000.0 / ms;
                if t >= 1.0 {
                    end
                } else {
                    // Held to the motion's two ends (an overshooting
                    // curve), a value that is not a number at its start.
                    let u = motion.curve.sample(t);
                    let u = if u.is_nan() { 0.0 } else { u.clamp(0.0, 1.0) };
                    motion.from.toward(motion.to, u)
                }
            };
            if pose.shown() == end.shown() {
                pose = end;
            }
            if pose == end && !motion.done {
                motion.done = true;
                changed = true;
            }
            let writes = full || pose.shown() != drawn.shown() || (pose == end && pose != drawn);
            if writes && self.tree.write_pose((root, placed, panel), pose, delta) {
                wrote = true;
                if let Some(popups) = self.tree.popups_mut() {
                    popups.list[i].drawn = pose;
                }
            }
            changed |= owed;
            if let Some(popups) = self.tree.popups_mut() {
                popups.list[i].owes_end = false;
                // An enter over is at rest.
                popups.list[i].motion = if life == Life::Open && motion.done {
                    Move::REST
                } else {
                    motion
                };
            }
        }
        if changed && let Some(popups) = self.tree.popups_mut() {
            popups.recount();
        }
        wrote
    }

    /// Every enter and exit ends at once, where no frame is built: the
    /// window turned covered, or motion off. Nothing is written here; the
    /// faded pop-ups unmount at the next dispatch or re-test
    /// ([`Self::settle_exits`]), and a row that does not show its end is
    /// owed to the first frame the window shows ([`Self::owe_end_rows`]).
    #[cold]
    #[inline(never)]
    pub(super) fn end_motions(&mut self) {
        let Some(popups) = self.tree.popups_mut() else {
            return;
        };
        for popup in &mut popups.list {
            // An end owed since an earlier cover is owed again at the
            // next uncovering, not while this one lasts.
            popup.owes_end = false;
            if popup.life.fading() {
                popup.motion.done = true;
            } else if popup.life == Life::Open && !popup.motion.done {
                // Its end is kept while its row does not show it.
                popup.motion = if popup.drawn == popup.motion.to {
                    Move::REST
                } else {
                    Move {
                        done: true,
                        ..popup.motion
                    }
                };
            }
        }
        popups.recount();
    }

    /// The window shows (again): each pop-up whose motion ended unseen
    /// and whose row does not show that motion's end owes the row, which
    /// the next frame's motion pass writes; the window asks for that frame.
    #[cold]
    #[inline(never)]
    pub(super) fn owe_end_rows(&mut self) {
        let Some(popups) = self.tree.popups_mut() else {
            return;
        };
        for popup in &mut popups.list {
            let end = match popup.life {
                Life::Open => popup.motion.to,
                Life::Closing | Life::Exiting => Pose {
                    opacity: 0.0,
                    ..popup.motion.to
                },
                _ => continue,
            };
            if popup.root.is_some() && popup.motion.done && popup.drawn != end {
                popup.owes_end = true;
            }
        }
        popups.recount();
    }

    /// The input rules of the open pop-ups, together: none in a window
    /// without a pop-up table. The input gates' one test.
    #[inline]
    pub(super) fn popup_rules(&self) -> Dismiss {
        self.tree
            .popups()
            .map_or(Dismiss::NONE, |popups| popups.rules)
    }

    /// A wheel came at `now`: its time for [`super::Lease::last_input`],
    /// written as it is handled so a later handler of its dispatch sees it,
    /// and whether a blocking pop-up opened since the last wheel, taking
    /// the fact. One pointer test in a window without a cold side; a store
    /// and a load in one with (the fact is written only when set).
    #[inline]
    pub(super) fn wheel_noted(&mut self, now: Instant) -> bool {
        self.tree.overlay.as_deref_mut().is_some_and(|overlay| {
            overlay.wheeled = Some(now);
            let popups = &mut overlay.popups;
            let fling = popups.fling;
            if fling {
                popups.fling = false;
            }
            fling
        })
    }

    /// Dismiss for `reason` each open pop-up with a rule of `rules` that
    /// `breaks` holds for.
    fn owe_where(
        &mut self,
        rules: Dismiss,
        reason: Reason,
        breaks: impl Fn(&Self, &Popup) -> bool,
    ) {
        let len = self.tree.popups().map_or(0, |popups| popups.list.len());
        for i in 0..len {
            let Some(popup) = self.tree.popups().map(|popups| popups.list[i]) else {
                return;
            };
            if popup.life == Life::Open
                && popup.spec.dismiss.intersects(rules)
                && breaks(self, &popup)
            {
                self.tree.owe_popup(i, reason);
            }
        }
    }

    /// A down at `at` on `target` (its hit, or the captor), before it is
    /// delivered: each open pop-up with [`Dismiss::OUTSIDE_PRESS`] it is
    /// outside of closes at once, and the down goes on. Inside is the
    /// pop-up's root, logically ([`Tree::logically_in`]: its own pop-ups
    /// too), and its anchor: the anchor node's tree, or only the anchor
    /// rect for a rect anchor, so a click on another cell of a table
    /// closes a cell's editor. A [`Tier::Tooltip`] pop-up's anchor is not
    /// inside: a press on the control a tooltip names closes it.
    #[cold]
    #[inline(never)]
    pub(super) fn press_gate(
        &mut self,
        at: Point,
        target: Option<NodeId>,
        stamp: Stamp,
        now: Instant,
    ) {
        self.owe_where(
            Dismiss::OUTSIDE_PRESS,
            Reason::OutsidePress,
            |phases, popup| !phases.press_inside(popup, at, target),
        );
        self.deliver_dismissals(stamp, now);
    }

    fn press_inside(&self, popup: &Popup, at: Point, target: Option<NodeId>) -> bool {
        let tree = &self.tree;
        let within = |node: NodeId| target.is_some_and(|target| tree.logically_in(target, node));
        if popup.root.is_some_and(within) {
            return true;
        }
        if popup.spec.tier == Tier::Tooltip {
            return false;
        }
        match popup.spec.anchor {
            Anchor::Node { node, rect: None } => within(node),
            Anchor::Node {
                node,
                rect: Some(rect),
            } => {
                within(node)
                    && tree
                        .anchor_rect(node, Some(rect))
                        .is_some_and(|rect| rect.contains(at))
            }
            Anchor::Window(_) => false,
        }
    }

    /// A fresh key press, before it is routed: each open pop-up with
    /// [`Dismiss::ANY_KEY`] closes at once (light dismiss), and the key goes
    /// on to the focus: the one given back when the focus was in a pop-up
    /// that closed, or the fallback of a focus that went with it.
    #[cold]
    #[inline(never)]
    pub(super) fn key_gate(&mut self, stamp: Stamp, now: Instant) {
        self.owe_where(Dismiss::ANY_KEY, Reason::Key, |_, _| true);
        self.deliver_dismissals(stamp, now);
        self.take_asked(stamp, now);
        self.check_live(stamp, now);
    }

    /// The window lost key, to `cause`: each open pop-up with
    /// [`Dismiss::DEACTIVATE`] closes at once, and one with
    /// [`Dismiss::KEY_ELSEWHERE`] when key went to another app or window.
    #[cold]
    #[inline(never)]
    pub(super) fn blur_gate(&mut self, cause: BlurCause, stamp: Stamp, now: Instant) {
        let rules = if cause == BlurCause::Elsewhere {
            Dismiss::DEACTIVATE.with(Dismiss::KEY_ELSEWHERE)
        } else {
            Dismiss::DEACTIVATE
        };
        self.owe_where(rules, Reason::Deactivate, |_, _| true);
        self.deliver_dismissals(stamp, now);
    }

    /// The focus moves from `from` to `to`: each open pop-up with
    /// [`Dismiss::FOCUS_OUT`] that held `from` and does not hold `to`
    /// (logically) is dismissed, heard after the input; the focus has
    /// already gone, so its close gives nothing back.
    #[cold]
    #[inline(never)]
    pub(super) fn focus_gate(&mut self, from: NodeId, to: NodeId) {
        self.owe_where(Dismiss::FOCUS_OUT, Reason::FocusOut, |phases, popup| {
            popup.root.is_some_and(|root| {
                phases.tree.logically_in(from, root) && !phases.tree.logically_in(to, root)
            })
        });
    }

    /// Dismiss the innermost open pop-up holding `node` for `reason`
    /// ([`super::EventCx::dismiss`]); a modal one's [`Reason::Cancel`] is
    /// a request its body hands on, and closes nothing. Returns whether
    /// one was dismissed.
    pub(super) fn dismiss_holding(&mut self, node: NodeId, reason: Reason) -> bool {
        let Some(top) = self.tree.table.ancestors(node).last() else {
            return false;
        };
        let Some(i) = self.tree.popups().and_then(|popups| popups.by_root(top)) else {
            return false;
        };
        let spec = self.tree.popups().map(|popups| popups.list[i].spec);
        if spec.is_some_and(|spec| spec.modal && reason == Reason::Cancel) {
            return false;
        }
        let open = self
            .tree
            .popups()
            .is_some_and(|popups| popups.list[i].life == Life::Open);
        if open {
            self.tree.owe_popup(i, reason);
        }
        open
    }

    /// The open modal pop-up holding `node`: its index in the table, and
    /// its root.
    fn open_modal_holding(&self, node: NodeId) -> Option<(usize, NodeId)> {
        let table = &self.tree.table;
        let root = table.ancestors(node).last()?;
        if !table
            .node(root)
            .is_some_and(|entry| entry.flags().contains(NodeFlags::MODAL))
        {
            return None;
        }
        let popups = self.tree.popups()?;
        let i = popups.by_root(root)?;
        (popups.list[i].life == Life::Open).then_some((i, root))
    }

    /// Whether the entry at `i` was asked to close since the last frame.
    fn asked(&self, i: usize) -> bool {
        let frame = Some(self.number);
        self.tree
            .popups()
            .is_some_and(|popups| popups.list[i].cancel_asked && popups.ask_frame == frame)
    }

    /// Answer the modal pop-up holding `node` ([`super::Lease::answer_modal`]):
    /// its root, when that is an open modal pop-up's not asked to close
    /// since the last frame, dismissed for `reason` whatever it is. Returns
    /// whether it was: false for one already answered, asked, closing or
    /// gone, and for a node in no modal pop-up.
    pub(super) fn answer_modal(&mut self, node: NodeId, reason: Reason) -> bool {
        let Some((i, _)) = self.open_modal_holding(node) else {
            return false;
        };
        if self.asked(i) {
            return false;
        }
        self.tree.owe_popup(i, reason);
        true
    }

    /// Note that the open modal pop-up holding `node` was asked to close
    /// ([`super::Lease::ask_modal`]): until the next frame begins it takes
    /// no answer. An ask after a later frame clears the table's older asks
    /// first. The ask also marks the pop-up root's Props, so that frame
    /// comes even when the owner changes nothing, and the ask never outlives
    /// it. Returns whether `node` is in an open modal pop-up.
    #[cold]
    pub(super) fn ask_modal(&mut self, node: NodeId) -> bool {
        let Some((i, root)) = self.open_modal_holding(node) else {
            return false;
        };
        let frame = Some(self.number);
        let Some(popups) = self.tree.popups_mut() else {
            return false;
        };
        if popups.ask_frame != frame {
            for popup in &mut popups.list {
                popup.cancel_asked = false;
            }
            popups.ask_frame = frame;
        }
        popups.list[i].cancel_asked = true;
        // A sleeping root's mark would be parked, asking no frame; no pop-up
        // root sleeps.
        debug_assert!(!Tree::asleep(&self.tree.table, root), "{root:?} sleeps");
        let tree = &mut self.tree;
        dirty(&mut tree.table, &mut tree.work, root, PROPS);
        true
    }

    /// Whether the modal pop-up holding `node` is open (`Life::Open`:
    /// neither answered nor closing) and was not asked to close since the
    /// last frame ([`super::Lease::modal_takes_answer`]).
    pub(super) fn modal_takes_answer(&self, node: NodeId) -> bool {
        self.open_modal_holding(node)
            .is_some_and(|(i, _)| !self.asked(i))
    }

    /// The close of the pop-up rooted at `root`, before it unmounts or
    /// fades: when the focus is inside it (logically) or on its way there,
    /// or nowhere (none, or a node gone) for a pop-up that `took` the focus
    /// (its opening asked it in: a tooltip, a toast or a list never gives a
    /// focus it did not take), the focus is asked back to `ret`, followed
    /// back past the pop-ups closing with it ([`Self::past_closing`]), else
    /// to `anchor`, the first that can take it ([`Self::takes_back`]).
    ///
    /// `anchor` takes it only where a click would have given it
    /// ([`NodeFlags::CLICK_FOCUS`]). A field has it then: who opens a date
    /// field's calendar with the mouse and picks a day goes on typing in
    /// the field. A button has not, or Space would press it again. A menu
    /// that only hangs on a field, and is not its own, gives it the focus
    /// too: both are declared by a view around the field, and nothing here
    /// tells the two apart. Tab goes on from the anchor in every case.
    ///
    /// The ask is the weakest
    /// ([`Self::ask_restore`]), over a waiting restore only when that one's
    /// target is in this pop-up or a fading one, and lands unless the
    /// focus moves first (a press that focused a field outside). A restore
    /// after a key shows the focus ring; after a click it does not.
    fn restore_focus(
        &mut self,
        root: NodeId,
        ret: Option<NodeId>,
        anchor: Option<NodeId>,
        took: bool,
    ) {
        let tree = &self.tree;
        // A restore that waits for a node in this pop-up is on its way there:
        // one closed before it in this frame gave the focus back into it.
        let waits = self.pending_restore();
        let into = waits.is_some_and(|node| tree.logically_in(node, root));
        let inside = into
            || match self.focused().filter(|&node| tree.table.contains(node)) {
                Some(node) => tree.logically_in(node, root),
                None => took,
            };
        if !inside {
            return;
        }
        // One in a pop-up owed its dismissal is followed back from there.
        let (ret, _) = self.past_closing(ret);
        let takes = |node: NodeId| self.takes_back(node, root);
        // Such a restore is stale, and so is one for a node in another
        // closing pop-up.
        let stale = into || waits.is_some_and(|node| tree.in_fading_root(node));
        let clicked = |node: NodeId| has(&tree.table, node, NodeFlags::CLICK_FOCUS);
        let target = ret
            .filter(|&node| takes(node))
            .or_else(|| anchor.filter(|&node| takes(node) && clicked(node)));
        // With the focus inside the pop-up or on its way into it, or nowhere
        // after the pop-up took it (the early return above leaves the rest),
        // save Tab's place and free the pop-up's slot: a restore that lands
        // in `take_asked` clears it via `set_focus(Some(to))`; one that fails
        // (hidden in Layout, invalidated in Dismiss) keeps it.
        let place = self.tree.take_place(root);
        self.tree.keep_tab_place(ret, anchor, place);
        if let Some(to) = target {
            self.ask_restore(to, stale);
        }
    }

    /// Whether `node` can take the focus from the pop-up rooted at `root` as
    /// that closes: `FOCUSABLE` (so mounted), laid out, outside `root` and
    /// every closing pop-up, and not under a modal root but `root`.
    fn takes_back(&self, node: NodeId, root: NodeId) -> bool {
        let tree = &self.tree;
        has(&tree.table, node, NodeFlags::FOCUSABLE)
            && tree.entries[node.index() as usize].committed.is_some()
            && !tree.logically_in(node, root)
            && !self.below_modal(node, Some(root))
            && !tree.in_fading_root(node)
    }

    /// The return target `ret` followed back past the pop-ups on their way
    /// out: one in such a pop-up gives way to that pop-up's own. With the
    /// last of those pop-ups' roots, and whether that one took the focus.
    fn past_closing(&self, mut ret: Option<NodeId>) -> (Option<NodeId>, Option<(NodeId, bool)>) {
        let mut last = None;
        for _ in 0..MAX_POPUPS {
            let tree = &self.tree;
            let closing = ret.and_then(|node| {
                tree.popups()?.list.iter().find_map(|popup| {
                    let root = popup.root.filter(|_| popup.life != Life::Open)?;
                    tree.logically_in(node, root).then_some((popup, root))
                })
            });
            let Some((popup, root)) = closing else {
                break;
            };
            last = Some((root, popup.took));
            ret = popup.ret;
        }
        (ret, last)
    }

    /// The node the focus is on its way to as pop-up `i`, rooted at `root`,
    /// opens, for `i` to give it back to: the first field of a sheet that
    /// opened in the same frame, or a node the app asked for before. `None`
    /// when no such ask waits, when that node could not take the focus back
    /// (the ask will be refused, or it lies in a pop-up that closes), or when
    /// the ask is into a pop-up beside `i` that `i` may close or outlive,
    /// where the focus never was: one neither modal nor holding `i`'s host.
    fn asked_before(&self, i: usize, root: NodeId) -> Option<NodeId> {
        let tree = &self.tree;
        let node = (self.pending_focus()).filter(|&node| self.takes_back(node, root))?;
        let popups = tree.popups()?;
        let host = popups.list[i].host;
        let top = tree.table.ancestors(node).last().unwrap_or(node);
        let held = popups
            .by_root(top)
            .is_none_or(|j| j != i && (popups.list[j].spec.modal || tree.logically_in(host, top)));
        held.then_some(node)
    }

    /// Pop-up `i`'s opening placement is written: it keeps the focus as
    /// its return target and, unless [`Focus::Keep`], asks for the focus
    /// into its content, laid out now: the node the content named, or its
    /// first Tab stop, or with none its root. The ask lands at the re-test
    /// after the frame, after a modal root's clear.
    ///
    /// The return target is where the focus is on its way to
    /// ([`Self::asked_before`]), else where a pop-up closed in this frame
    /// gives it back, else where it is; one in a pop-up on its way out (a
    /// menu a sheet's opening closed) gives way to that pop-up's own.
    fn open_focus(&mut self, i: usize, root: NodeId, focus: Focus) {
        let live = self
            .focused()
            .filter(|&node| self.tree.table.contains(node));
        // A close's restore that waits says where the focus goes from there.
        let restore = (self.pending_restore()).filter(|&node| self.tree.table.contains(node));
        let (ret, closing) = self.past_closing((self.asked_before(i, root)).or(restore).or(live));
        let closing_root = closing.map(|(root, _)| root);
        let closing_took = closing.is_some_and(|(_, took)| took);
        if let Some(popups) = self.tree.popups_mut() {
            popups.list[i].ret = ret;
        }
        if focus == Focus::Keep {
            return;
        }
        // Where the focus came from, for Tab once its close has no node to
        // give it back to. Carry over a closing pop-up's saved place when
        // its return target is already gone (either still in `places`, or
        // already moved to `tab_from` by `sweep_popups`), and never record
        // an unmounted node.
        let anchor = || {
            let popups = self.tree.popups()?;
            popups.list[i].spec.anchor.anchor_node()
        };
        let mounted = |node: &NodeId| self.tree.table.contains(*node);
        if let Some(at) = ret.filter(mounted) {
            self.tree.keep_place(root, at);
        } else if let Some(place) = closing_root
            .and_then(|prev| self.tree.saved_place(prev))
            .or_else(|| closing_took.then(|| self.tree.tab_from()).flatten())
        {
            self.tree.save_place(root, place);
        } else if let Some(at) = anchor().filter(mounted) {
            self.tree.keep_place(root, at);
        }
        let to = self
            .tree
            .initial_focus(root, self.scope_skip())
            .or_else(|| self.tab_walk(root, None, false))
            .unwrap_or(root);
        // While the last input that tells the modality was a key, the first
        // focus is a key's move, revealed in what scrolls around it (F-925);
        // otherwise a program's. A program can open it too: the modality,
        // not the opener, decides.
        if self.input.key_modality {
            self.ask_key_focus(to);
        } else {
            self.ask_focus(Some(to));
        }
        if let Some(popups) = self.tree.popups_mut() {
            popups.list[i].took = true;
        }
    }
}
