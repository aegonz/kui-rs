//! Pop-ups drawn in the window, above its content: menus, pop-up lists,
//! popovers, tooltips, sheets and toasts (the pop-up foundation, 1.3).
//!
//! A view declares a pop-up from its Build as it names a child
//! ([`crate::phase::Kids::portal`]). The pop-up is not a layout child: it
//! is a table root of its own in the overlay band, owned by the declaring
//! node and kept by key among that node's pop-ups, so opening it measures
//! only the pop-up. Its root takes the owner's build depth plus one, so its
//! content builds after its owner in a frame. The core places its panel
//! beside its [`Anchor`] ([`place`]) after layout in the frame it opens,
//! and again after Props whenever the anchor, the panel or the window
//! moved, with one row write and the root's child offset (so hits follow
//! in the same frame). A Build of the owner that does not name it closes
//! it, and so does the owner's unmount.
//!
//! **Dismissal.** The core finds some reasons to close a pop-up itself
//! ([`Reason`]): its anchor gone, moved (for a pop-up with
//! [`Dismiss::ANCHOR_MOVE`]) or a new viewport (with [`Dismiss::RESIZE`]).
//! Found inside a frame, the root turns inert at once
//! ([`crate::node::NodeFlags::INERT`]: hit tests skip it), its placement
//! row hides it in that frame (or holds it, when it will play its exit),
//! and the window asks for a dispatch
//! ([`crate::phase::Phases::wants_frame`]), where
//! [`crate::input::Event::Dismiss`] goes to the root ([`crate::input::Pass::Direct`])
//! and the root plays its exit, then unmounts. The owner's state stays the one source of truth:
//! the root's body hands the reason on to the owner, whose next Build
//! stops naming the pop-up. Until a Build of the owner skips it once, the
//! pop-up stays closed even while the owner names it (the latch,
//! [`PopupStats::latched`]).
//!
//! The input rules ([`Dismiss`]) close a pop-up at the input that breaks
//! them, the same way, and so does
//! [`crate::phase::EventCx::dismiss`]: a press outside it, a key, the
//! focus leaving it, the window losing key. "Inside" is logical: a pop-up's
//! root counts as inside the node it was declared in (its owner, or a node
//! of another pop-up's content), so a press in a submenu is inside its
//! menu and a click in a combo box's list, declared by its field, does not
//! blur the field. A pop-up anchored in a pop-up is declared inside it, or
//! a press in it is outside that one.
//!
//! **Focus.** A pop-up with [`Focus::Into`] takes the focus at its opening
//! placement, once its content has a layout. Where the focus was, or was on
//! its way to, is its return target. When it closes with the focus inside
//! it, or nowhere after it took one, the focus goes to the first of these:
//! 1. the return target, or, when that is in a pop-up that closed too, that
//!    pop-up's own, if it can still take it (mounted, focusable, laid out,
//!    not under a newer modal root);
//! 2. the anchor, if a click focuses it
//!    ([`crate::node::NodeFlags::CLICK_FOCUS`]: a field, a table). A button
//!    is not given a focus it did not have, or Space would press it again;
//! 3. nowhere. Tab keeps its place, as `AppKit`'s does: the next Tab or
//!    Shift-Tab goes on from the return target as if it still held the
//!    focus, or, gone, from where it was, until the focus moves to a node
//!    or the app clears it.
//!
//! A focus the app asks for as it hears the dismissal wins over all three.
//! A pop-up that keeps the focus out ([`Focus::Keep`]) gives back nothing it
//! did not take. A modal pop-up keeps the focus: while one is up, nothing
//! below it can take it.
//!
//! **What its content hears as it closes,** with a fade and without:
//! [`crate::input::Event::Cancel`] for a press it holds, the root's
//! `Dismiss` (none when its owner stopped naming it), then
//! [`crate::input::Event::FocusLost`] at the node that has the focus; then
//! it unmounts. Closed by a sheet that opens, `FocusLost` comes first: the
//! sheet takes the focus after its first frame, and the `Dismiss` waits for
//! the next dispatch. None of this is heard where the root goes without a
//! close: with the node that declared it, unmounted by hand, to make room
//! in a full table, or named again with another tier, hit rule, focus or
//! modality.
//!
//! **Motion.** The core draws a pop-up's enter and exit ([`Motion`]) on
//! its placement row, on the frame clock: one row write a frame while it
//! moves, and nothing at rest. Its body draws no motion. (A body could
//! drive one itself, from a Paint wake and a Props pass each frame, with a
//! clock of its own; the core's row costs less, and it knows the side.)

mod place;
#[cfg(all(test, not(loom)))]
mod place_tests;

use kui_types::Point;

use crate::anim::{Curve, MotionMode};
use crate::node::NodeId;

pub use place::{Place, Side, place};

/// The most pop-ups a window holds at once, latched ones included (closed
/// while their owners still name them); one more is refused
/// ([`crate::node::NodeError::PopupsFull`]).
pub const MAX_POPUPS: usize = 16;

/// A pop-up's band in the stack, bottom to top.
///
/// A pop-up declared inside another takes the higher of its own tier and
/// that one's, so a submenu sits above its menu and a list opened in a
/// sheet above the sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Tier {
    /// Menus, pop-up lists, popovers, date pickers.
    Float = 1,
    /// The toasts.
    Notice = 2,
    /// Sheets and alerts.
    Modal = 3,
    /// A tooltip: above everything.
    Tooltip = 4,
}

/// Where the focus goes when a pop-up opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Focus {
    /// It stays where it is: a combo box's list (its field drives it), a
    /// tooltip, a toast.
    Keep,
    /// Into the pop-up, after its first layout: a menu, a popover, a sheet.
    /// To the node its content named
    /// ([`crate::phase::Kids::initial_focus`]), when that can take it, else
    /// to its first Tab stop. With none (an alert of buttons alone, Full
    /// Keyboard Access off) to its root, so that its keys still reach it,
    /// and its close still gives the focus back.
    Into,
}

/// Whether a pop-up takes the pointer everywhere in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Hits {
    /// Its root takes every hit outside its panel too
    /// ([`crate::node::NodeFlags::POINTER`]): an invisible scrim, so the
    /// page under a menu or a sheet gets no press, hover or wheel.
    Block,
    /// Only its panel takes hits; outside it, the page behaves as usual.
    Pass,
}

/// A window edge, corner or its centre: where a pop-up anchored to the
/// window sits ([`Anchor::Window`]), inside the margin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edge {
    /// The top edge's middle: a sheet.
    Top,
    /// The bottom edge's middle.
    Bottom,
    /// The left edge's middle.
    Left,
    /// The right edge's middle.
    Right,
    /// The top-left corner.
    TopLeft,
    /// The top-right corner: toasts.
    TopRight,
    /// The bottom-left corner.
    BottomLeft,
    /// The bottom-right corner.
    BottomRight,
    /// The window's centre: an alert.
    Center,
}

/// What a pop-up is placed against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// A node's rect, or a rect in its own units (a text caret, a table
    /// cell, a click point as a zero-size rect): `[x, y, width, height]`.
    /// The node need not be the owner.
    Node {
        /// The node.
        node: NodeId,
        /// A rect in the node's units, or `None` for the node's own.
        rect: Option<[f32; 4]>,
    },
    /// A window edge, corner or its centre. The placement's side,
    /// alignment and flip come from the edge; its gap and margin are used.
    Window(Edge),
}

impl Anchor {
    /// `node`'s rect.
    #[must_use]
    pub const fn node(node: NodeId) -> Self {
        Self::Node { node, rect: None }
    }

    /// `rect` in `node`'s units.
    #[must_use]
    pub const fn rect(node: NodeId, rect: [f32; 4]) -> Self {
        Self::Node {
            node,
            rect: Some(rect),
        }
    }

    /// The anchor's node, when it has one.
    #[must_use]
    pub const fn anchor_node(self) -> Option<NodeId> {
        match self {
            Self::Node { node, .. } => Some(node),
            Self::Window(_) => None,
        }
    }
}

/// The rules a pop-up closes by on its own, as a set.
///
/// The core acts on each but [`Self::CANCEL`], which the pop-up's root body
/// keeps ([`crate::phase::EventCx::dismiss`] with [`Reason::Cancel`]), since
/// content that handles Escape itself keeps it. An anchor that goes closes
/// every pop-up, whatever its set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Dismiss(u16);

impl Dismiss {
    /// No rule.
    pub const NONE: Self = Self(0);
    /// A press outside the pop-up. Its anchor counts as inside (a press
    /// on a menu's button), except a [`Tier::Tooltip`] pop-up's: a press on
    /// the control a tooltip names closes it.
    pub const OUTSIDE_PRESS: Self = Self(1);
    /// Escape, or ⌘., while it holds the focus.
    pub const CANCEL: Self = Self(1 << 1);
    /// Any fresh key press, which goes on to the focus (a tooltip).
    pub const ANY_KEY: Self = Self(1 << 2);
    /// The focus leaving it for a node outside it.
    pub const FOCUS_OUT: Self = Self(1 << 3);
    /// The window losing key, wherever it went (a menu, a list, a
    /// tooltip).
    pub const DEACTIVATE: Self = Self(1 << 4);
    /// Its anchor moving (a tooltip); without it, the pop-up follows.
    pub const ANCHOR_MOVE: Self = Self(1 << 5);
    /// A new viewport size or scale (a tooltip); without it, the pop-up is
    /// placed again.
    pub const RESIZE: Self = Self(1 << 6);
    /// The window losing key to another app or window, not to its own
    /// sheet or one of the app's panels ([`crate::input::BlurCause`]): a
    /// popover, whose button may open a save panel as a sheet.
    pub const KEY_ELSEWHERE: Self = Self(1 << 7);

    /// Whether every rule of `other` is in the set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether a rule of `other` is in the set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// The set with `other`'s rules too.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Why a pop-up closed ([`crate::input::Event::Dismiss`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// A press outside it.
    OutsidePress,
    /// Escape, or ⌘..
    Cancel,
    /// A key press (light dismiss).
    Key,
    /// The focus left it.
    FocusOut,
    /// The window lost key.
    Deactivate,
    /// Its anchor moved ([`Dismiss::ANCHOR_MOVE`]).
    AnchorMoved,
    /// Its anchor unmounted, was hidden or scrolled out of its clip.
    AnchorGone,
    /// A new viewport ([`Dismiss::RESIZE`]).
    Resize,
    /// Its time ran out.
    Timeout,
    /// An item of it was chosen.
    Chosen,
    /// A modal pop-up opened over it.
    ModalOpened,
}

/// What a pop-up is ([`crate::phase::Kids::portal`]): its tier, how it
/// takes hits, whether it is modal, what closes it, and where it goes.
/// Made by [`Self::new`], its fields set after.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct PopupSpec {
    /// Its tier, raised to the tier of the pop-up it is declared in.
    pub tier: Tier,
    /// Whether its root blocks the pointer outside its panel.
    pub hits: Hits,
    /// A sheet or an alert: its root is [`crate::node::NodeFlags::MODAL`]
    /// (it takes [`Hits::Block`] and the keys). Its opening closes every
    /// open [`Tier::Float`] pop-up ([`Reason::ModalOpened`]).
    pub modal: bool,
    /// Where the focus goes at its opening.
    pub focus: Focus,
    /// The rules it closes by.
    pub dismiss: Dismiss,
    /// What it is placed against.
    pub anchor: Anchor,
    /// How it is placed.
    pub place: Place,
    /// How it comes in, from its opening placement. Not a re-declare.
    pub enter: Motion,
    /// How it goes: closed, it stays mounted and inert while its exit
    /// plays, then unmounts. With none to play (it changes nothing,
    /// [`MotionMode::Off`], a covered window) it is over at once: unmounted
    /// in the same dispatch, or, closed by its owner's Build, hidden in that
    /// frame and unmounted at the re-test after it. Not a re-declare: a
    /// changed exit applies at the next close.
    pub exit: Motion,
    /// How much it dims the window below while it is the topmost modal
    /// pop-up, 0 to 1, eased with its motion. A spec value the motion pass
    /// is to publish beside its placement row's opacity, clamped there; no
    /// window draws a dim yet, so it is kept as given and not drawn.
    pub dim: f32,
}

// Copied by value at each naming, and with its entry by the anchor pass:
// a field that grows it is a cost on both. A debug `NodeId` carries a tag.
const _: () = assert!(size_of::<PopupSpec>() == if cfg!(debug_assertions) { 128 } else { 124 });

/// How a pop-up comes in or goes ([`PopupSpec::enter`],
/// [`PopupSpec::exit`]), drawn by the core on its placement row.
///
/// It plays over `ms` on the frame clock. An enter starts from its far end
/// and ends at rest; an exit starts where the pop-up was drawn and ends at
/// its far end. The far end: shrunk to `scale` about the anchor's middle
/// on the panel's near edge (its centre with no side), `slide` points
/// nearer its anchor, and transparent with `fade`.
///
/// An exit that cuts an enter short starts from the pose drawn: its far
/// end is never nearer rest than that pose (the smaller scale, the longer
/// slide), an exit with no fade holds the drawn opacity until its end, and
/// it plays only the share of its length left to go.
///
/// [`MotionMode::Calm`] keeps only the fade, and [`MotionMode::Off`]
/// nothing. A motion that changes nothing plays nothing: an exit like it is
/// over as the pop-up closes ([`PopupSpec::exit`]). The curve's value is held to 0..=1, so an
/// overshooting one stops at the motion's ends.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    /// Its length, in milliseconds, at most [`Self::MAX_MS`].
    pub ms: u16,
    /// Its easing.
    pub curve: Curve,
    /// The scale at its far end, [`Self::MIN_SCALE`] to 1.
    pub scale: f32,
    /// How far nearer its anchor the far end sits, in points, 0 to
    /// [`Self::MAX_SLIDE`].
    pub slide: f32,
    /// Whether the far end is transparent.
    pub fade: bool,
}

impl Motion {
    /// No motion.
    pub const NONE: Self = Self {
        ms: 0,
        curve: Curve::EaseOut,
        scale: 1.0,
        slide: 0.0,
        fade: false,
    };
    /// The longest motion.
    pub const MAX_MS: u16 = 250;
    /// The smallest far-end scale.
    pub const MIN_SCALE: f32 = 0.97;
    /// The longest slide, in points.
    pub const MAX_SLIDE: f32 = 4.0;

    /// A fade alone over `ms`, eased out.
    #[must_use]
    pub const fn fade(ms: u16) -> Self {
        Self {
            ms,
            fade: true,
            ..Self::NONE
        }
    }

    /// This motion as `mode` plays it, within its bounds: Calm keeps only
    /// the fade, Off nothing. A scale or slide that is not a number counts
    /// as none.
    pub(crate) fn under(self, mode: MotionMode) -> Self {
        let scale = if self.scale.is_finite() {
            self.scale.clamp(Self::MIN_SCALE, 1.0)
        } else {
            1.0
        };
        let slide = if self.slide.is_finite() {
            self.slide.clamp(0.0, Self::MAX_SLIDE)
        } else {
            0.0
        };
        match mode {
            MotionMode::Full => Self {
                ms: self.ms.min(Self::MAX_MS),
                scale,
                slide,
                ..self
            },
            MotionMode::Calm => Self {
                ms: self.ms.min(Self::MAX_MS),
                scale: 1.0,
                slide: 0.0,
                ..self
            },
            MotionMode::Off => Self::NONE,
        }
    }

    /// Whether it changes anything.
    pub(crate) fn moves(self) -> bool {
        self.ms > 0 && (self.fade || self.scale < 1.0 || self.slide > 0.0)
    }
}

impl PopupSpec {
    /// A [`Tier::Float`] pop-up anchored at `anchor` with `place`'s rules:
    /// passing hits, not modal, the focus kept, no dismissal rule, no
    /// motion and no dim.
    #[must_use]
    pub const fn new(anchor: Anchor, place: Place) -> Self {
        Self {
            tier: Tier::Float,
            hits: Hits::Pass,
            modal: false,
            focus: Focus::Keep,
            dismiss: Dismiss::NONE,
            anchor,
            place,
            enter: Motion::NONE,
            exit: Motion::NONE,
            dim: 0.0,
        }
    }
}

/// Where the core placed a pop-up's panel, for its body.
///
/// The corner, the side it took (an arrow, the side its motion opens
/// from), and where the anchor's middle lies along the panel's cross axis,
/// so an arrow keeps pointing at the anchor after the panel shifted.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Placed {
    /// The panel's top-left corner in the window, in points, on the
    /// device grid.
    pub at: Point,
    /// The side of the anchor it took ([`place`]).
    pub side: Side,
    /// The anchor's middle on the panel's cross axis (across a
    /// [`Side::Below`], [`Side::Above`] or [`Side::Over`] panel, down a
    /// [`Side::Right`] or [`Side::Left`] one), in points from the panel's
    /// start edge on that axis: outside `0..` the panel's extent when the
    /// panel shifted past the anchor. A window anchor's is its point's.
    pub anchor_mid: f32,
}

/// The window's pop-ups, counted ([`crate::phase::Phases::popups`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PopupStats {
    /// Open: mounted and not dismissed.
    pub open: u8,
    /// Dismissed inside a frame, inert, their dismissal waiting for the
    /// next dispatch.
    pub owed: u8,
    /// Dismissed and gone, kept closed while their owners still name them.
    pub latched: u8,
    /// Closed and still mounted, inert: unmounted once their exit is over
    /// ([`PopupSpec::exit`]).
    pub closing: u8,
    /// Every time an owner's Build named a dismissed pop-up, which stayed
    /// closed (the latch), since the window began: the namings in the
    /// frame that dismissed it, before its owner could hear, are counted
    /// too. A test's check that an owner heard its dismissal: the count
    /// stops growing.
    pub latched_names: u32,
    /// New pop-ups refused because the window held
    /// [`MAX_POPUPS`] ([`crate::node::NodeError::PopupsFull`]).
    pub refused: u32,
}
