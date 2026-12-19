//! The node table: every mounted node's header in dense columns, by slot.
//!
//! A node is a slot of the table's id space ([`crate::handle::Ids`]) and
//! one entry in each column: its kind, parent, depth, lane bits, flags,
//! record reserve and rows, and its links among its siblings
//! ([`crate::slots`]). The phases read and write those columns by index,
//! so work on a node touches a few cache lines and no map or lock. Bodies
//! (what a node draws and how it lays out) are kept apart by the code
//! that mounts nodes, in its own columns by the same index.
//!
//! **Ids.** A [`NodeId`] is a [`Handle`]: an index and a generation.
//! Unmounting frees the index, and the next mount reuses it with the
//! generation bumped, so the table never holds more slots than were ever
//! mounted at once and a [`NodeId`] kept past its node's unmount reads
//! nothing ([`NodeTable::node`] is `None`, every write is
//! [`NodeError::Stale`]) instead of the node that took its slot.
//!
//! **Cost.** Mount and every read or write of one node's header are O(1),
//! but for the nested-overlay check: mounting an `OVERLAY` node with
//! `POINTER` below a root, or setting `POINTER` on one, walks to its root
//! (O(depth)); every node in an overlay root is an `OVERLAY` node.
//! `OVERLAY` is fixed at mount, so no flags change walks a subtree. A child move is O(1) plus clearing the moved subtree's
//! draw-order labels. Unmount is O(the subtree it removes). None of them
//! allocates once the table has held as many nodes as it holds now: a
//! reused slot is written in place, and unmount walks the subtree through
//! its links, with no stack. The table holds at most
//! [`NodeTable::MAX_NODES`] nodes, the segment ids a node index becomes.
//!
//! **Draw order.** Each node has a `u64` label that rises along the whole
//! table's tree order ([`NodeRef::label`]): a segment's draw-order key and
//! the topmost-hit tie-break. Mounts and moves are labelled in a batch by
//! [`NodeTable::label_pending`] (see `order`).
//!
//! **Keys and focus.** A node that can take keyboard focus has
//! [`NodeFlags::FOCUSABLE`]; one that handles key events has
//! [`NodeFlags::KEYS`]. A key goes to the focused node, then bubbles along
//! [`NodeTable::ancestors`] to each node with [`NodeFlags::KEYS`] until one
//! handles it (a `KEYS` node that holds the pointer's capture hears it
//! first); focus traversal visits the focusable nodes in tree order
//! ([`NodeTable::preorder`]). A focused node's id goes stale when it is
//! unmounted, so whoever keeps the focus sees it. A node that takes
//! pointer input has [`NodeFlags::POINTER`] (the hit rule is in
//! `crate::phase`'s dispatch).
//!
//! **Rows and records.** A node owns up to [`MAX_NODE_ROWS`] property rows
//! (its transforms, scrolls, opacity and parameters), recycled with their
//! own generations ([`NodeRows`]), and declares a [`RecordReserve`]: the
//! most records it may draw in a frame, glyph runs drawn from pre-formatted
//! bytes included, so paint can size its buffers before a growing cell
//! needs them.

#![forbid(unsafe_code)]

mod order;
mod reserve;
mod rows;
#[cfg(test)]
mod tests;

use std::fmt;
use std::iter::FusedIterator;
use std::ops::{BitOr, BitOrAssign};

// What sort of node it is, numbered in the mounting crate's catalog
// (`NodeKind::of`); the table stores it and never reads it.
pub use kui_types::catalog::{CatalogId, NodeKind};
pub use order::{END_STEP, LabelChange, OrderStats};
pub use reserve::{RecordReserve, ReserveTotals};
pub use rows::{MAX_NODE_ROWS, NodeRows};

use kui_records::PropId;

use crate::handle::{Handle, Ids};
use crate::slots::{At, ChildSlots, Links, NIL, Pos, Preorder};
use rows::{RowAlloc, RowSpan};

/// What a [`NodeId`] names. A node has no Rust value of its own: its data
/// is the table's columns at its index.
#[derive(Debug)]
pub enum Node {}

/// A mounted node: a lease on one slot of the node table.
///
/// In a release build it names its slot, not its table: another table with
/// a live node at the same index and generation answers it too. A debug
/// build tags each table's ids, so another table answers nothing.
pub type NodeId = Handle<Node>;

/// A node's invalidation lane bits: bit `k` set means lane `k` has work on
/// this node.
///
/// The phases name the lanes, and use the two bits past them for a
/// sleeping subtree ([`crate::phase::BuildCx::set_child_awake`]); the
/// table only stores the bits. A newly mounted node has none, but under a
/// node with bit 6 set (a sleeping one) it has bits 0 to 6: it sleeps too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct LaneBits(u8);

/// Bit 6 of a node's lane bits: it is in a sleeping subtree.
const ASLEEP_BIT: u8 = 1 << 6;

impl LaneBits {
    /// No lane.
    pub const NONE: Self = Self(0);

    /// The bits of a node mounted under a node with these: none, or, under
    /// a sleeping one, bit 6 and every bit below it, so that the node's
    /// marks list nothing until its subtree wakes. Read where the mount
    /// looks the parent up anyway, so a mount pays one load for it.
    pub(crate) const fn under(self) -> Self {
        if self.0 & ASLEEP_BIT == 0 {
            Self::NONE
        } else {
            Self(ASLEEP_BIT | (ASLEEP_BIT - 1))
        }
    }

    /// The bits `bits`.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// The bits.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any bit of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether no bit is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Set `other`'s bits.
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear `other`'s bits.
    pub const fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for LaneBits {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for LaneBits {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// A node's flags word: what it takes part in. Bits not named here are
/// free for later flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct NodeFlags(u32);

impl NodeFlags {
    /// No flag.
    pub const NONE: Self = Self(0);
    /// The node can take keyboard focus; focus traversal stops on it while
    /// it is laid out with area or awaits its first layout, not while it is
    /// hidden (a parent's run did not measure it).
    pub const FOCUSABLE: Self = Self(1);
    /// The node handles key events that bubble through it from the
    /// focused node, and hears fresh key presses (and modifier edges)
    /// first while it holds the pointer's capture (and may release its own
    /// capture with [`crate::phase::EventCx::release`]). Once a node
    /// handles a non-modifier press, that press's repeats and release go
    /// directly to that holder rather than back along the key route.
    pub const KEYS: Self = Self(1 << 1);
    /// The node is in the overlay band: its Paint and Props demand is the
    /// overlay class, and its segment draws in [`kui_records::Layer::Overlay`].
    /// A node mounted under an overlay node is one too. Fixed at mount.
    pub const OVERLAY: Self = Self(1 << 2);
    /// The node takes pointer input: a hit inside its rect stops at it or
    /// in its subtree, whether or not it handles the event, so what lies
    /// under it gets nothing. Every body that paints an opaque surface over
    /// other content sets it. A node without it passes the hit to its
    /// subtree and then to the sibling below. Under a plain root, a node in
    /// a nested overlay (an `OVERLAY` node below the root, or a node under
    /// one) cannot set it: it draws above its later siblings but would be
    /// hit in sibling order, so mounting it with this flag and setting the
    /// flag on it are refused ([`NodeError::PointerInNestedOverlay`]).
    /// `OVERLAY` is fixed at mount, so no other change can put one there.
    /// In an overlay root every node may set it.
    pub const POINTER: Self = Self(1 << 3);
    /// The node takes the gestures that wake the window on their own: a
    /// press held under it arms a long press, whose deadline asks for a
    /// frame. A press under no node with it arms nothing, so it wakes
    /// nothing. It counts only on a `POINTER` node, the ones a press's
    /// events reach.
    pub const GESTURES: Self = Self(1 << 4);
    /// The node answers the cursor query ([`crate::phase::Body::cursor`]):
    /// a node without it is not asked, so a hover chain with none shows the
    /// default for nothing. It counts only on a `POINTER` node or the
    /// captor, the ones asked. Setting or clearing it costs one hit test,
    /// at the next hover re-test.
    pub const CURSOR: Self = Self(1 << 5);
    /// The node is a scroll view that scrolls across (`x`). A phased
    /// scroll's first moving wheel, cut to its dominant axis, that no node
    /// on its path takes (every scroller there at its edge or on another
    /// axis) stays with the innermost node with this flag
    /// when the wheel is across, or with [`Self::SCROLLS_Y`] when it is
    /// down, which can then show its edge: such a node gets the rest of the
    /// sequence though it returned [`crate::input::Handled::No`]. With
    /// none, the sequence goes nowhere ([`crate::input::Event::Wheel`]). A
    /// view that scrolls both ways sets both. It counts only on a `POINTER`
    /// node, the ones a wheel reaches, or the captor.
    pub const SCROLLS_X: Self = Self(1 << 6);
    /// The node is a scroll view that scrolls down (`y`): as
    /// [`Self::SCROLLS_X`], for a wheel whose dominant axis is the
    /// vertical.
    pub const SCROLLS_Y: Self = Self(1 << 7);
    /// The node is a segment root: it owns an origin row, which carries
    /// its offset from the root above it (every table root's carries the
    /// device scale), and its records and those of its descendants up to
    /// the next roots are in its units. Every table root is one. Fixed at
    /// mount ([`SegmentSpec::root`]).
    pub const ORIGIN: Self = Self(1 << 8);
    /// The node declared a segment at mount ([`MountSpec::segment`]): it
    /// paints. Fixed at mount. Paint runs only on such a node: a Paint mark
    /// of any other is dropped.
    pub const PAINTS: Self = Self(1 << 9);
    /// The flags fixed at mount: [`NodeTable::set_flags`] keeps them.
    pub const AT_MOUNT: Self = Self(
        Self::OVERLAY.0
            | Self::ORIGIN.0
            | Self::PAINTS.0
            | Self::MODAL.0
            | Self::HOTKEYS.0
            | Self::WAKES.0
            | Self::WALL.0
            | Self::FOCUS_SCOPE.0
            | Self::IN_SCOPE.0,
    );
    /// The node edits text. While it has the focus, the host routes keys
    /// through its text system, and the text and editing commands the
    /// system produces come to it as [`crate::input::Event::Text`]. A
    /// focused node without it gets keys only, and no text event. Setting
    /// or clearing it on the focused node tells the host at the next
    /// publish of the text client's snapshot, whose owner it changes
    /// ([`kui_types::ImeSnapshot::mode`]).
    pub const TEXT_INPUT: Self = Self(1 << 10);
    /// The node types plain keys (text and numeric fields): a field sets it
    /// while it is enabled and clears it when disabled, so key routing can
    /// tell that the focused node takes the plain keys a hotkey would
    /// otherwise match. While it has the focus,
    /// [`crate::phase::EventCx::focus_takes_text`] is true, so keyboard
    /// `Skip` hotkey rows do not match. Separate from [`Self::TEXT_INPUT`],
    /// which turns on the host's text system. Dynamic (not in
    /// [`Self::AT_MOUNT`]).
    pub const TEXT_ENTRY: Self = Self(1 << 11);
    /// On a table root: a modal layer. While any `MODAL` root is mounted,
    /// [`crate::phase::EventCx::modal`] is true; mounting one clears a focus
    /// outside it at the next input or hover re-test, and it counts as a key
    /// root so keys and Tab stay inside it. Requires [`Self::POINTER`]
    /// (refused with [`NodeError::ModalWithoutPointer`] without it) and is
    /// fixed at mount ([`Self::AT_MOUNT`]). Ignored on non-roots (debug
    /// assertion).
    pub const MODAL: Self = Self(1 << 12);
    /// The window's hotkey node (`H`): receives [`crate::input::Pass::Preempt`]
    /// (when [`MountSpec::hotkeys_preempt`] is set),
    /// [`crate::input::Pass::LastStop`], and [`crate::input::Event::Modifiers`]
    /// with [`crate::input::Pass::Direct`]. Fixed at mount
    /// ([`Self::AT_MOUNT`]); at most one per window (a second is a debug
    /// assertion and ignored & counted in release). One in a sleeping page
    /// ([`crate::phase::BuildCx::set_child_awake`]) hears no key; one with no
    /// layout still does: shortcuts need none.
    pub const HOTKEYS: Self = Self(1 << 13);
    /// The node may ask, from its Paint, to paint again at a later frame
    /// time ([`crate::phase::PaintCx::repaint_at`]): its wake entry is
    /// reserved at mount, so an ask never allocates. Fixed at mount. Paint
    /// runs only on a segment node, so it needs a segment
    /// ([`MountSpec::segment`]): a debug build stops without one, and an
    /// ask from a node mounted without it stops a debug build (a release
    /// build drops and counts it).
    pub const WAKES: Self = Self(1 << 14);
    /// The node reads wall time from its Paint
    /// ([`crate::phase::PaintCx::wall_ns`], [`crate::phase::PaintCx::at_wall`]):
    /// implies [`Self::WAKES`] and keeps the window's wall anchor alive while
    /// mounted. Fixed at mount; needs a segment ([`MountSpec::segment`]).
    pub const WALL: Self = Self(1 << 15);
    /// A pointer down focuses this node (when it also carries
    /// [`Self::FOCUSABLE`]): text and numeric fields, and keyed tables
    /// that opt in. Other focusable controls (buttons, toggles, segmented
    /// controls) leave the focus where it was on a click while Tab and
    /// programmatic focus still reach them. Dynamic (not in
    /// [`Self::AT_MOUNT`]).
    pub const CLICK_FOCUS: Self = Self(1 << 16);
    /// While this node has the focus, a primary pointer down outside its
    /// subtree that focuses no other node clears the focus
    /// ([`crate::input::FocusCause::Pointer`]) before the down is
    /// delivered. Entry fields set it so clicking empty space or a
    /// non-`CLICK_FOCUS` control blurs them while clicking a descendant
    /// inside the field (such as its stepper) keeps the focus. Dynamic
    /// (not in [`Self::AT_MOUNT`]).
    pub const BLUR_OUTSIDE: Self = Self(1 << 17);
    /// The node is a focus scope: the `FOCUSABLE` nodes below it are one Tab
    /// stop together, as in a toolbar or a radio list. Tab gives the focus
    /// to the one that had it when it last left the scope, else to the
    /// first, and from inside leaves them all; the node's body moves it
    /// among them ([`crate::phase::EventCx::focus_step_in_scope`], on an
    /// arrow key usually, for which it sets [`Self::KEYS`]). Mount it with
    /// [`Self::FOCUSABLE`]: it is the stop, and without it Tab reaches none
    /// of its members (clearing it later disables the scope). It hands on
    /// every focus it is given. Fixed at mount.
    pub const FOCUS_SCOPE: Self = Self(1 << 18);
    /// Tab passes the node, `FOCUSABLE` or not: it is below a
    /// [`Self::FOCUS_SCOPE`] node, whose one stop it shares. Every node
    /// mounted below one has it. A table root may be mounted with it, to
    /// take the focus a program gives it and be no Tab stop (a pop-up's
    /// does); the nodes below that root are as they would be without it. On
    /// any other node the mount takes it from the parent alone. Fixed at
    /// mount.
    pub const IN_SCOPE: Self = Self(1 << 19);
    /// The node is in the hover chain ([`crate::phase::Phases::hovered`]).
    /// A hovered node that unmounts hears [`crate::input::Event::Leave`]
    /// from its body, kept until the next check: right after the delivery
    /// that unmounted it (an input's, a deadline's, a focus move's, a
    /// dismissal's, a hover change's), and for an unmount outside any
    /// handler at the latest before the next input or at the host's
    /// re-test after the next frame. By then the states it made at
    /// its init are freed. Set and cleared by the core
    /// ([`Self::CORE_SET`]).
    pub const HOVERED: Self = Self(1 << 23);
    /// The node made states at its init ([`crate::phase::Body::init`]):
    /// they are freed at its unmount. Set by the core, never by a mount or
    /// [`NodeTable::set_flags`], which keep it as it is
    /// ([`Self::CORE_SET`]).
    pub const OWNS_STATE: Self = Self(1 << 20);
    /// A pop-up root dismissed and not yet gone: hit tests skip it, so it
    /// takes no pointer input while its dismissal waits for its delivery
    /// ([`crate::overlay`]). Set by the core ([`Self::CORE_SET`]).
    pub const INERT: Self = Self(1 << 21);
    /// The node is a control that Tab reaches only with Full Keyboard
    /// Access on ([`crate::phase::Phases::set_full_keyboard_access`]): a
    /// button, a checkbox, a segmented control, a focus scope of controls
    /// (which Tab then passes whole; every member must be a control, which
    /// a debug build checks at an arrow step). A text field, a list and a
    /// table, which Tab always reaches, do not set it. A program's focus
    /// and a focus scope's steps reach it either way. Dynamic (not in
    /// [`Self::AT_MOUNT`]).
    pub const TAB_CONTROL: Self = Self(1 << 22);
    /// The node declared a pop-up that is still in the window's table
    /// ([`crate::phase::Kids::portal`]): the end of its Build closes the
    /// ones it did not name, and its unmount closes them all. Set by the
    /// core ([`Self::CORE_SET`]).
    pub const POPUP_OWNER: Self = Self(1 << 24);
    /// An open pop-up is anchored to the node: its unmount dismisses that
    /// pop-up. Set by the core ([`Self::CORE_SET`]).
    pub const POPUP_ANCHOR: Self = Self(1 << 25);
    /// The node's Build read which child holds the key focus
    /// ([`crate::phase::BuildCx::focused_child`]): a focus move that
    /// changes that answer runs its Build again. Set by the read and
    /// cleared with that mark, never at a Build's start, so a Build that
    /// never reads pays nothing. Set by the core ([`Self::CORE_SET`]).
    pub const READS_FOCUS: Self = Self(1 << 26);
    /// The flags only the core sets: a mount's spec and
    /// [`NodeTable::set_flags`] leave them as they are.
    pub const CORE_SET: Self = Self(
        Self::OWNS_STATE.0
            | Self::INERT.0
            | Self::POPUP_OWNER.0
            | Self::POPUP_ANCHOR.0
            | Self::READS_FOCUS.0
            | Self::HOVERED.0,
    );
    /// The core-set flags an unmount's walk acts on, one test a gone node.
    pub(crate) const GONE_HOOKS: Self =
        Self(Self::OWNS_STATE.0 | Self::POPUP_OWNER.0 | Self::POPUP_ANCHOR.0 | Self::HOVERED.0);

    /// The bits `bits`.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any bit of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether no bit is set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Set `other`'s bits.
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear `other`'s bits.
    pub const fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl BitOr for NodeFlags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for NodeFlags {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// A node's segment, declared at mount ([`MountSpec::segment`]): the unit
/// its records are cut off, uploaded and drawn by. A node without one
/// paints nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SegmentSpec {
    /// The segment draws in the overlay band ([`NodeFlags::OVERLAY`]). An
    /// overlay segment is a root; the nodes under it inherit the band.
    pub overlay: bool,
    /// The node is a segment root ([`NodeFlags::ORIGIN`]): it moves by one
    /// row write. Containers whose children move on their own (scroll
    /// content, virtual rows, grid items, overlays) and anything that moves
    /// every frame (a crosshair, a drag preview) mount them as roots; a
    /// node whose records are drawn with its own rows must be one, since
    /// those rows hang from its origin row.
    pub root: bool,
}

/// What a node is mounted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MountSpec {
    /// Its kind.
    pub kind: NodeKind,
    /// Its flags. [`NodeFlags::ORIGIN`] and [`NodeFlags::PAINTS`] come from
    /// [`Self::segment`] and the node's place, not from here.
    pub flags: NodeFlags,
    /// The most records it may draw in a frame.
    pub reserve: RecordReserve,
    /// How many property rows it owns (at most [`MAX_NODE_ROWS`]).
    pub rows: u8,
    /// Its segment, if it paints.
    pub segment: Option<SegmentSpec>,
    /// One of this node's owned rows (`0..rows`) that its descendants hang
    /// from instead of its origin row (for example, a scroll container's
    /// `RowKind::Scroll` row). Only valid on a root ([`NodeFlags::ORIGIN`])
    /// with `row < rows`; fixed at mount.
    pub child_row: Option<u8>,
    /// With [`NodeFlags::HOTKEYS`]: whether this hotkey node declares any
    /// preempt bindings; fixed at mount. When false, dispatch skips the
    /// [`crate::input::Pass::Preempt`] delivery entirely.
    pub hotkeys_preempt: bool,
    /// The node's body makes states it owns: its
    /// [`crate::phase::Body::init`] runs once, before its first Build.
    /// Read at mount only.
    pub init: bool,
}

// Copied by value at every naming of a widget: a field that grows it past
// 32 bytes is a cost on the reconcile path.
const _: () = assert!(size_of::<MountSpec>() == 32);

impl MountSpec {
    /// A node of kind `kind` with no flags, no reserve, no rows and no
    /// segment.
    #[must_use]
    pub const fn new(kind: NodeKind) -> Self {
        Self {
            kind,
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE,
            rows: 0,
            segment: None,
            child_row: None,
            hotkeys_preempt: false,
            init: false,
        }
    }

    /// This spec with [`Self::init`] set: the body's
    /// [`crate::phase::Body::init`] runs before its first Build.
    #[must_use]
    pub const fn init(mut self) -> Self {
        self.init = true;
        self
    }

    /// This spec with segment `spec`: the node paints.
    #[must_use]
    pub const fn segment(mut self, spec: SegmentSpec) -> Self {
        self.segment = Some(spec);
        self
    }

    /// This spec with `row` as the owned row its descendants hang from
    /// ([`Self::child_row`]).
    #[must_use]
    pub const fn child_row(mut self, row: u8) -> Self {
        self.child_row = Some(row);
        self
    }
}

/// A node an unmount removed, as it was: what its owner needs to release
/// with it (its body, its rows on the drawing side).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unmounted {
    /// Its id, now stale.
    pub id: NodeId,
    /// Its kind.
    pub kind: NodeKind,
    /// Its flags.
    pub flags: NodeFlags,
    /// Its record reserve.
    pub reserve: RecordReserve,
    /// Its rows, now free: their generations are the ones it wrote with.
    pub rows: NodeRows,
    /// Its origin row, now free, when it was a segment root.
    pub origin: Option<PropId>,
}

/// Why the table refused an operation. A refused operation changes
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeError {
    /// The node is not mounted: its id is stale.
    Stale,
    /// The parent is not mounted.
    StaleParent,
    /// The sibling a position names is not mounted.
    StaleAnchor,
    /// The sibling a position names has another parent.
    NotASibling,
    /// The parent is at the deepest depth there is (`u16::MAX`).
    DepthOverflow,
    /// Every node index is in use: [`NodeTable::MAX_NODES`] are mounted.
    Full,
    /// More rows than [`MAX_NODE_ROWS`].
    TooManyRows {
        /// The rows asked for.
        asked: u8,
    },
    /// Every row index a [`kui_records::PropId`] can name is in use.
    RowsFull,
    /// A [`NodeFlags::POINTER`] node in a nested overlay, under a plain
    /// root: it would be hit in sibling order, not draw order.
    PointerInNestedOverlay,
    /// [`MountSpec::child_row`] names a row out of `0..rows` or a node
    /// without [`NodeFlags::ORIGIN`], or [`NodeTable::set_rows`] was called
    /// on a node whose child row was fixed at mount.
    InvalidChildRow,
    /// A [`NodeFlags::MODAL`] root was mounted without [`NodeFlags::POINTER`],
    /// or [`NodeTable::set_flags`] attempted to clear [`NodeFlags::POINTER`]
    /// on a mounted [`NodeFlags::MODAL`] root.
    ModalWithoutPointer,
    /// The window holds as many pop-ups as it can
    /// ([`crate::overlay::MAX_POPUPS`]): a new one is refused.
    PopupsFull,
}

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale => f.write_str("the node is not mounted"),
            Self::StaleParent => f.write_str("the parent is not mounted"),
            Self::StaleAnchor => f.write_str("the sibling named by the position is not mounted"),
            Self::NotASibling => {
                f.write_str("the sibling named by the position has another parent")
            }
            Self::DepthOverflow => f.write_str("the parent is at the deepest depth there is"),
            Self::Full => f.write_str("every node index is in use"),
            Self::TooManyRows { asked } => {
                write!(
                    f,
                    "{asked} rows asked for; a node owns at most {MAX_NODE_ROWS}"
                )
            }
            Self::RowsFull => f.write_str("every row index is in use"),
            Self::PointerInNestedOverlay => f.write_str(
                "a node in a nested overlay cannot take pointer input: it would be hit in \
                 sibling order, not draw order",
            ),
            Self::InvalidChildRow => f.write_str(
                "child_row requires a root node with an owned row in 0..rows, and its row \
                 block is fixed at mount",
            ),
            Self::ModalWithoutPointer => f.write_str(
                "a MODAL root must carry POINTER to block pointer input to layers below it",
            ),
            Self::PopupsFull => f.write_str("the window holds as many pop-ups as it can"),
        }
    }
}

impl std::error::Error for NodeError {}

/// A bug planted on one table (`mutants`), so the incremental oracle's
/// tests can show that their checks catch it. Never planted outside them.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mutant {
    /// An unmount below its root leaves the first leaf it reaches mounted,
    /// unreported and unreachable.
    UnmountLeavesChild,
    /// A reused node slot keeps its last occupant's generation, so the
    /// last occupant's id names the new node.
    GenerationStays,
    /// A reused row block keeps its last occupant's generation, so the
    /// freed rows' ids name the new node's rows.
    RowGenerationStays,
    /// A move keeps the moved subtree's draw-order labels, so they no
    /// longer rise along tree order.
    MoveKeepsLabels,
}

/// Sentinel for [`NodeTable::child_row`]: no owned row designated for
/// descendants (valid owned row indices are `0..MAX_NODE_ROWS`).
const NO_CHILD_ROW: u8 = u8::MAX;

/// Bit flags packed into [`NodeTable::hotkeys_flags`].
const HOTKEYS_PREEMPT: u8 = 1 << 0;
const MODAL_CLEAR_OWED: u8 = 1 << 1;
const TEXT_FLAGS_CHANGED: u8 = 1 << 2;
/// The mounted [`NodeFlags::HOTKEYS`] node sleeps: its lane bits have
/// [`ASLEEP_BIT`], kept here so a key tests one bit it loads anyway.
const HOTKEYS_ASLEEP: u8 = 1 << 3;
const INPUT_SYNC_PENDING: u8 = MODAL_CLEAR_OWED | TEXT_FLAGS_CHANGED;

/// The flags a [`NodeFlags::HOTKEYS`] node never carries (debug
/// assertions in [`NodeTable::mount`] and [`NodeTable::set_flags`]).
const HOTKEYS_NEVER: NodeFlags =
    NodeFlags::from_bits(NodeFlags::KEYS.bits() | NodeFlags::FOCUSABLE.bits());

/// The node table: dense header columns by node index.
pub struct NodeTable {
    ids: Ids<Node>,
    kind: Vec<NodeKind>,
    parent: Vec<u32>,
    depth: Vec<u16>,
    lanes: Vec<LaneBits>,
    flags: Vec<NodeFlags>,
    reserve: Vec<RecordReserve>,
    rows: Vec<RowSpan>,
    /// Each segment root's origin row: a one-row block, kept for life.
    origin: Vec<RowSpan>,
    /// Owned row index (`0..rows`) descendants hang from, or [`NO_CHILD_ROW`].
    child_row: Vec<u8>,
    pub(crate) links: Links,
    /// Each node's draw-order label (`order`), 0 until it is labelled.
    label: Vec<u64>,
    /// Nodes mounted or moved under a labelled parent since the last
    /// [`NodeTable::label_pending`].
    pending: Vec<NodeId>,
    /// Flat [`OrderStats`] counters (stored inline to avoid 4 B tail padding
    /// on `OrderStats`, keeping `size_of::<NodeTable>()` and `size_of::<Phases>()`
    /// unchanged in both default and `mutants` builds).
    order_labelled: u64,
    order_relabelled: u64,
    order_respreads: u64,
    order_largest_window: u32,
    /// The most slots the table leases: [`NodeTable::MAX_NODES`], lowered
    /// only by a test.
    max_slots: u32,
    /// Slot index of the mounted [`NodeFlags::HOTKEYS`] node, or `NIL`.
    hotkeys_slot: u32,
    /// Count of mounted [`NodeFlags::MODAL`] roots (recounted on unmount if saturated).
    modal_roots: u8,
    /// Refused second [`NodeFlags::HOTKEYS`] mounts in release (saturating).
    hotkeys_refused: u8,
    /// Packed `HOTKEYS_PREEMPT`, `MODAL_CLEAR_OWED`, `TEXT_FLAGS_CHANGED`
    /// and `HOTKEYS_ASLEEP` flags.
    hotkeys_flags: u8,
    row_alloc: RowAlloc,
    totals: ReserveTotals,
    largest: RecordReserve,
    #[cfg(feature = "mutants")]
    mutant: Option<Mutant>,
}

impl Default for NodeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for NodeTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeTable")
            .field("live", &self.ids.live())
            .field("slots", &self.ids.slots())
            .field("live_rows", &self.row_alloc.live())
            .field("row_slots", &self.row_alloc.slots())
            .finish()
    }
}

impl NodeTable {
    /// The most nodes a table holds: a node's index is its segment's
    /// index, which has 24 bits ([`kui_records::SegmentId::MAX_INDEX`]).
    pub const MAX_NODES: u32 = kui_records::SegmentId::MAX_INDEX + 1;

    /// An empty table.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ids: Ids::new(),
            kind: Vec::new(),
            parent: Vec::new(),
            depth: Vec::new(),
            lanes: Vec::new(),
            flags: Vec::new(),
            reserve: Vec::new(),
            rows: Vec::new(),
            origin: Vec::new(),
            child_row: Vec::new(),
            links: Links::new(),
            label: Vec::new(),
            pending: Vec::new(),
            order_labelled: 0,
            order_relabelled: 0,
            order_respreads: 0,
            order_largest_window: 0,
            max_slots: Self::MAX_NODES,
            hotkeys_slot: NIL,
            modal_roots: 0,
            hotkeys_refused: 0,
            hotkeys_flags: 0,
            row_alloc: RowAlloc::new(),
            totals: ReserveTotals {
                record_bytes: 0,
                runs: 0,
                glyphs: 0,
                given_runs: 0,
            },
            largest: RecordReserve::NONE,
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// An empty table with room for `nodes` nodes and `rows` rows before it
    /// allocates.
    #[must_use]
    pub fn with_capacity(nodes: usize, rows: usize) -> Self {
        Self {
            ids: Ids::with_capacity(nodes),
            kind: Vec::with_capacity(nodes),
            parent: Vec::with_capacity(nodes),
            depth: Vec::with_capacity(nodes),
            lanes: Vec::with_capacity(nodes),
            flags: Vec::with_capacity(nodes),
            reserve: Vec::with_capacity(nodes),
            rows: Vec::with_capacity(nodes),
            origin: Vec::with_capacity(nodes),
            child_row: Vec::with_capacity(nodes),
            links: Links::with_capacity(nodes),
            label: Vec::with_capacity(nodes),
            pending: Vec::with_capacity(nodes),
            row_alloc: RowAlloc::with_capacity(rows),
            ..Self::new()
        }
    }

    /// Mount a node under `parent` (a root when `None`), at `at` among its
    /// siblings. O(1), or O(depth) for an `OVERLAY` node with `POINTER`
    /// below a root (the nested-overlay check; every node in an overlay
    /// root is one). It is unlabelled until the
    /// next [`NodeTable::label_pending`].
    ///
    /// Its fixed flags ([`NodeFlags::AT_MOUNT`]) are set here: a segment
    /// gives [`NodeFlags::PAINTS`]; a table root, a segment root and an
    /// overlay segment get [`NodeFlags::ORIGIN`] and an origin row; the
    /// overlay flag comes from the spec, its segment or the parent.
    pub fn mount(
        &mut self,
        parent: Option<NodeId>,
        at: At,
        spec: MountSpec,
    ) -> Result<NodeId, NodeError> {
        self.mount_at_depth(parent, at, spec, 0)
    }

    /// A pop-up's root: a table root at build depth `depth`, its owner's
    /// plus one, so its content sits in the work lists where the owner's
    /// own children would ([`crate::phase::Kids::portal`]). As
    /// [`Self::mount`] otherwise.
    pub(crate) fn mount_popup_root(
        &mut self,
        depth: u16,
        at: At,
        spec: MountSpec,
    ) -> Result<NodeId, NodeError> {
        self.mount_at_depth(None, at, spec, depth)
    }

    /// [`Self::mount`], a root taking `root_depth`. Always inlined, so a
    /// plain mount's code is what it was.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn mount_at_depth(
        &mut self,
        parent: Option<NodeId>,
        at: At,
        spec: MountSpec,
        root_depth: u16,
    ) -> Result<NodeId, NodeError> {
        let (parent, depth, lanes) = match parent {
            None => (NIL, root_depth, LaneBits::NONE),
            Some(parent) => {
                let parent = self.index_of(parent).ok_or(NodeError::StaleParent)?;
                let depth = self.depth[parent as usize]
                    .checked_add(1)
                    .ok_or(NodeError::DepthOverflow)?;
                (parent, depth, self.lanes[parent as usize].under())
            }
        };
        let pos = self.resolve(parent, at)?;
        // The flags it takes, the overlay its segment or parent gives
        // included.
        let mut flags = self.mount_flags(parent, spec);
        if flags.contains(NodeFlags::MODAL) {
            if parent == NIL {
                if !flags.contains(NodeFlags::POINTER) {
                    return Err(NodeError::ModalWithoutPointer);
                }
                debug_assert!(
                    flags.contains(NodeFlags::KEYS),
                    "a MODAL root should carry NodeFlags::KEYS"
                );
            } else {
                debug_assert!(false, "NodeFlags::MODAL is only valid on a root node");
                flags.remove(NodeFlags::MODAL);
            }
        }
        if self.pointer_in_nested_overlay(parent, flags) {
            return Err(NodeError::PointerInNestedOverlay);
        }
        let child_row = match spec.child_row {
            None => NO_CHILD_ROW,
            Some(slot) if flags.contains(NodeFlags::ORIGIN) && slot < spec.rows => slot,
            Some(_) => return Err(NodeError::InvalidChildRow),
        };
        if !self.ids.can_lease_below(self.max_slots) {
            return Err(NodeError::Full);
        }
        let rows = self.row_alloc.alloc(spec.rows)?;
        let origin = if flags.contains(NodeFlags::ORIGIN) {
            match self.row_alloc.alloc(1) {
                Ok(origin) => origin,
                Err(error) => {
                    self.row_alloc.free(rows);
                    return Err(error);
                }
            }
        } else {
            RowSpan::default()
        };
        let mut register_hotkeys = false;
        if flags.contains(NodeFlags::HOTKEYS) {
            // `H`'s shape (MT-D2 §3.1): a node below a root that neither
            // takes keys on the route nor focus, so no key reaches it
            // twice and Tab never stops on it.
            debug_assert!(parent != NIL, "a NodeFlags::HOTKEYS node is never a root");
            debug_assert!(
                !flags.intersects(HOTKEYS_NEVER),
                "a NodeFlags::HOTKEYS node never carries KEYS or FOCUSABLE"
            );
            if self.hotkeys_slot == NIL {
                register_hotkeys = true;
            } else {
                debug_assert!(
                    false,
                    "a window can mount at most one NodeFlags::HOTKEYS node"
                );
                self.hotkeys_refused = self.hotkeys_refused.saturating_add(1);
                flags.remove(NodeFlags::HOTKEYS);
            }
        }
        #[cfg(feature = "mutants")]
        self.planted_rows(rows);
        let Some(id) = self.ids.lease() else {
            unreachable!("a lease the id space has room for");
        };
        #[cfg(feature = "mutants")]
        let id = self.planted_lease(id);
        let index = id.index();
        let i = index as usize;
        if i == self.kind.len() {
            self.kind.push(spec.kind);
            self.parent.push(parent);
            self.depth.push(depth);
            self.lanes.push(lanes);
            self.flags.push(flags);
            self.reserve.push(spec.reserve);
            self.rows.push(rows);
            self.origin.push(origin);
            self.child_row.push(child_row);
            self.label.push(order::UNLABELLED);
        } else {
            self.kind[i] = spec.kind;
            self.parent[i] = parent;
            self.depth[i] = depth;
            self.lanes[i] = lanes;
            self.flags[i] = flags;
            self.reserve[i] = spec.reserve;
            self.rows[i] = rows;
            self.origin[i] = origin;
            self.child_row[i] = child_row;
            self.label[i] = order::UNLABELLED;
        }
        if register_hotkeys {
            self.hotkeys_slot = index;
            if spec.hotkeys_preempt {
                self.hotkeys_flags |= HOTKEYS_PREEMPT;
            } else {
                self.hotkeys_flags &= !HOTKEYS_PREEMPT;
            }
            // Mounted under a sleeping node, it sleeps from the start.
            self.sync_hotkey_sleep();
        }
        if parent == NIL && flags.contains(NodeFlags::MODAL) {
            self.modal_roots = self.modal_roots.saturating_add(1);
            self.hotkeys_flags |= MODAL_CLEAR_OWED;
        }
        self.links.reset(index);
        self.links.link(parent, index, pos);
        self.wants_label(id, parent);
        self.totals.add(spec.reserve);
        self.largest = self.largest.max(spec.reserve);
        Ok(id)
    }

    /// Unmount `id` and its whole subtree, calling `on_unmount` once for
    /// each removed node, children before their parent and `id` last.
    /// Returns how many nodes it removed. O(the subtree).
    ///
    /// Every removed node's id is stale by the time `on_unmount` sees it,
    /// and its rows are free. If `on_unmount` panics, the rest of the
    /// subtree is still removed as the panic unwinds, without being
    /// reported, so the table never names a freed node.
    pub fn unmount(
        &mut self,
        id: NodeId,
        mut on_unmount: impl FnMut(Unmounted),
    ) -> Result<u32, NodeError> {
        self.unmount_with_lanes(id, |gone, _| on_unmount(gone))
    }

    /// As [`Self::unmount`], also passing each removed node's lane bits as
    /// they were before freeing its slot (for tracking awake counts across
    /// mixed awake and sleeping subtrees).
    pub(crate) fn unmount_with_lanes(
        &mut self,
        id: NodeId,
        mut on_unmount: impl FnMut(Unmounted, LaneBits),
    ) -> Result<u32, NodeError> {
        let root = self.index_of(id).ok_or(NodeError::Stale)?;
        self.links.unlink(self.parent[root as usize], root);
        let next = self.links.first_leaf(root);
        let mut walk = Unmounting {
            table: self,
            root,
            next,
        };
        #[cfg(feature = "mutants")]
        if walk.table.mutant == Some(Mutant::UnmountLeavesChild) && next != root {
            walk.leave_one();
        }
        let mut removed = 0;
        while let Some((gone, lanes)) = walk.step() {
            on_unmount(gone, lanes);
            removed += 1;
        }
        Ok(removed)
    }

    /// Move `child` to `at` among its siblings. O(1), plus clearing the
    /// moved subtree's draw-order labels until the next
    /// [`NodeTable::label_pending`].
    ///
    /// A node keeps its parent for life: to give it another, unmount it
    /// and mount a new one there.
    pub fn move_to(&mut self, child: NodeId, at: At) -> Result<(), NodeError> {
        let index = self.index_of(child).ok_or(NodeError::Stale)?;
        let parent = self.parent[index as usize];
        let pos = self.resolve(parent, at)?;
        // The neighbours `at` names; a move next to itself stays put, and
        // keeps its labels.
        let (prev, next) = match pos {
            Pos::Start => (NIL, self.links.first(parent)),
            Pos::End => (self.links.last(parent), NIL),
            Pos::Before(sibling) => (self.links.prev(sibling), sibling),
            Pos::After(sibling) => (sibling, self.links.next(sibling)),
        };
        if prev == index || next == index {
            return Ok(());
        }
        self.links.unlink(parent, index);
        self.links.link(parent, index, pos);
        #[cfg(feature = "mutants")]
        if self.mutant == Some(Mutant::MoveKeepsLabels) {
            return Ok(());
        }
        self.unlabel(child, index);
        Ok(())
    }

    /// Whether `id` is mounted.
    #[must_use]
    pub fn contains(&self, id: NodeId) -> bool {
        self.ids.contains(id)
    }

    /// The node `id` names, or `None` when it is not mounted.
    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<NodeRef<'_>> {
        let index = self.index_of(id)?;
        Some(NodeRef {
            table: self,
            index,
            id,
        })
    }

    /// The node mounted at slot `index`, if any: for work lists kept by
    /// index.
    #[must_use]
    pub fn id_at(&self, index: u32) -> Option<NodeId> {
        self.ids.live_at(index)
    }

    /// The node mounted at slot `index`, or `None` when the slot is free.
    #[must_use]
    pub fn node_at(&self, index: u32) -> Option<NodeRef<'_>> {
        let id = self.ids.live_at(index)?;
        Some(NodeRef {
            table: self,
            index,
            id,
        })
    }

    /// How many nodes are mounted.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.ids.live() as usize
    }

    /// Whether no node is mounted.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.ids.live() == 0
    }

    /// How many slots the table holds: with none retired, the most nodes
    /// that were ever mounted at once. Every node index is below it.
    #[must_use]
    pub const fn slots(&self) -> u32 {
        self.ids.slots()
    }

    /// Slots retired after their last generation (see [`crate::handle`]).
    #[must_use]
    pub const fn retired(&self) -> u32 {
        self.ids.retired()
    }

    /// The roots, in order.
    #[must_use]
    pub const fn roots(&self) -> ChildSlots<'_> {
        ChildSlots::new(self, NIL)
    }

    /// `id`'s children, in order, or `None` when it is not mounted.
    #[must_use]
    pub fn children(&self, id: NodeId) -> Option<ChildSlots<'_>> {
        Some(ChildSlots::new(self, self.index_of(id)?))
    }

    /// `root`'s subtree in tree order, `root` first, or `None` when it is
    /// not mounted.
    #[must_use]
    pub fn preorder(&self, root: NodeId) -> Option<Preorder<'_>> {
        Some(Preorder::new(self, self.index_of(root)?))
    }

    /// `id`, its parent, and so on up to its root (nothing when `id` is not
    /// mounted): the path a key bubbles along.
    #[must_use]
    pub fn ancestors(&self, id: NodeId) -> Ancestors<'_> {
        Ancestors {
            table: self,
            next: self.index_of(id).unwrap_or(NIL),
        }
    }

    /// Replace `id`'s lane bits; returns the old ones.
    pub fn set_lanes(&mut self, id: NodeId, lanes: LaneBits) -> Result<LaneBits, NodeError> {
        let lane = self.lanes_mut(id).ok_or(NodeError::Stale)?;
        Ok(std::mem::replace(lane, lanes))
    }

    /// `id`'s lane bits, to set or clear in place, or `None` when it is not
    /// mounted.
    pub fn lanes_mut(&mut self, id: NodeId) -> Option<&mut LaneBits> {
        let index = self.index_of(id)?;
        Some(&mut self.lanes[index as usize])
    }

    /// The lane bits of the node mounted at slot `index`, to set or clear
    /// in place, or `None` when the slot is free: for work lists kept by
    /// index.
    pub fn lanes_at_mut(&mut self, index: u32) -> Option<&mut LaneBits> {
        self.ids.live_at(index)?;
        Some(&mut self.lanes[index as usize])
    }

    /// Replace `id`'s flags but the ones fixed at mount
    /// ([`NodeFlags::AT_MOUNT`]) and the core's own
    /// ([`NodeFlags::CORE_SET`]), which it keeps whatever `flags` says;
    /// returns the old ones. Changing a fixed flag is an unmount and a
    /// mount. Refused, with the flags kept, when the change would leave a
    /// `POINTER` node in a nested overlay, as at mount: O(depth) for an
    /// `OVERLAY` node (every node in an overlay root is one), O(1)
    /// otherwise. The same flags again change nothing and check nothing:
    /// they were checked when they were set.
    pub fn set_flags(&mut self, id: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        let index = self.index_of(id).ok_or(NodeError::Stale)? as usize;
        let old = self.flags[index];
        let kept = NodeFlags::AT_MOUNT.bits() | NodeFlags::CORE_SET.bits();
        let fixed = NodeFlags::from_bits(old.bits() & kept);
        let free = NodeFlags::from_bits(flags.bits() & !kept);
        let flags = fixed | free;
        if old == flags {
            return Ok(old);
        }
        debug_assert!(
            !(flags.contains(NodeFlags::HOTKEYS) && flags.intersects(HOTKEYS_NEVER)),
            "a NodeFlags::HOTKEYS node never carries KEYS or FOCUSABLE"
        );
        if old.contains(NodeFlags::MODAL) && !flags.contains(NodeFlags::POINTER) {
            return Err(NodeError::ModalWithoutPointer);
        }
        if self.pointer_in_nested_overlay(self.parent[index], flags) {
            return Err(NodeError::PointerInNestedOverlay);
        }
        if (old.bits() ^ flags.bits()) & (NodeFlags::TEXT_ENTRY | NodeFlags::TEXT_INPUT).bits() != 0
        {
            self.hotkeys_flags |= TEXT_FLAGS_CHANGED;
        }
        self.flags[index] = flags;
        Ok(old)
    }

    /// Give `id` [`NodeFlags::OWNS_STATE`]: its init made states
    /// ([`crate::phase::Body::init`]). False when it is not mounted.
    pub(crate) fn set_owns_state(&mut self, id: NodeId) -> bool {
        self.set_core_flags(id, NodeFlags::OWNS_STATE, true)
    }

    /// Set (`on`) or clear `flags`, core-set ones ([`NodeFlags::CORE_SET`]),
    /// on `id`. False when it is not mounted.
    pub(crate) fn set_core_flags(&mut self, id: NodeId, flags: NodeFlags, on: bool) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.set_core_flags_at(index, flags, on);
        true
    }

    /// [`Self::set_core_flags`] on the mounted node at `index`, which the
    /// caller looked up.
    #[inline]
    pub(crate) fn set_core_flags_at(&mut self, index: u32, flags: NodeFlags, on: bool) {
        debug_assert!(
            NodeFlags::CORE_SET.contains(flags),
            "{flags:?} is not the core's own"
        );
        if on {
            self.flags[index as usize].insert(flags);
        } else {
            self.flags[index as usize].remove(flags);
        }
    }

    /// Replace `id`'s record reserve; returns the old one. The same reserve
    /// again changes nothing.
    pub fn set_reserve(
        &mut self,
        id: NodeId,
        reserve: RecordReserve,
    ) -> Result<RecordReserve, NodeError> {
        let index = self.index_of(id).ok_or(NodeError::Stale)?;
        if self.reserve[index as usize] == reserve {
            return Ok(reserve);
        }
        let old = std::mem::replace(&mut self.reserve[index as usize], reserve);
        self.totals.sub(old);
        self.totals.add(reserve);
        self.largest = self.largest.max(reserve);
        Ok(old)
    }

    /// Give `id` a new block of `count` rows (none for 0) in place of the
    /// rows it owns; returns the old rows, now free. On an error the node
    /// keeps its rows.
    ///
    /// Rows are recycled by exact block length (see [`NodeTable::row_slots`]),
    /// so the row space a mix of lengths needs is bounded per length, not
    /// by the rows live in total.
    pub fn set_rows(&mut self, id: NodeId, count: u8) -> Result<NodeRows, NodeError> {
        let index = self.index_of(id).ok_or(NodeError::Stale)? as usize;
        if self.child_row[index] != NO_CHILD_ROW {
            return Err(NodeError::InvalidChildRow);
        }
        let span = self.row_alloc.alloc(count)?;
        #[cfg(feature = "mutants")]
        self.planted_rows(span);
        let old = std::mem::replace(&mut self.rows[index], span);
        let freed = self.row_alloc.rows(old);
        self.row_alloc.free(old);
        Ok(freed)
    }

    /// The live nodes' record reserves, summed.
    #[must_use]
    pub const fn reserve_totals(&self) -> ReserveTotals {
        self.totals
    }

    /// The largest reserve any node has declared since the table was made,
    /// field by field. It never shrinks, so buffers sized from it never
    /// shrink back under a node that comes and goes.
    #[must_use]
    pub const fn largest_reserve(&self) -> RecordReserve {
        self.largest
    }

    /// Rows owned by live nodes.
    #[must_use]
    pub const fn live_rows(&self) -> u32 {
        self.row_alloc.live()
    }

    /// The row space: every row index is below it.
    ///
    /// A freed block is reused only by a block of the same length, so with
    /// none retired the space is the sum, over each length, of the most
    /// blocks of that length ever live at once, times the length. A steady
    /// mix of lengths never grows it; a workload that shifts between
    /// lengths grows it by the new lengths' peaks. It stops at
    /// [`kui_records::PropId`]'s index range (2^24 rows), past which
    /// mounts and [`NodeTable::set_rows`] that need a new block fail with
    /// [`NodeError::RowsFull`].
    #[must_use]
    pub const fn row_slots(&self) -> u32 {
        self.row_alloc.slots()
    }

    /// Rows in blocks retired after their last generation.
    #[must_use]
    pub const fn retired_rows(&self) -> u32 {
        self.row_alloc.retired()
    }

    /// Whether a node with `flags` (its fixed ones resolved) under `parent`
    /// (`NIL`: it is a root) would be a `POINTER` node in a nested overlay:
    /// it has `OVERLAY` and its root does not. A node without `OVERLAY` has
    /// no `OVERLAY` node above it, since a node mounted under one is one,
    /// both fixed at mount, and a node keeps its parent for life. So only a
    /// `POINTER` `OVERLAY` node below a root walks, to its root: O(depth).
    fn pointer_in_nested_overlay(&self, parent: u32, flags: NodeFlags) -> bool {
        if parent == NIL || !flags.contains(NodeFlags::POINTER | NodeFlags::OVERLAY) {
            return false;
        }
        let mut at = parent as usize;
        while self.parent[at] != NIL {
            at = self.parent[at] as usize;
        }
        !self.flags[at].contains(NodeFlags::OVERLAY)
    }

    /// The flags fixed at mount ([`NodeFlags::AT_MOUNT`]) a node mounted
    /// under `parent` with `spec` takes, the overlay its parent gives
    /// included (a parent no longer mounted as none).
    pub(crate) fn fixed_flags(&self, parent: NodeId, spec: MountSpec) -> NodeFlags {
        let parent = self.index_of(parent).unwrap_or(NIL);
        NodeFlags::from_bits(self.mount_flags(parent, spec).bits() & NodeFlags::AT_MOUNT.bits())
    }

    /// The flags a node mounted under `parent` (`NIL` for a table root)
    /// with `spec` takes.
    fn mount_flags(&self, parent: u32, spec: MountSpec) -> NodeFlags {
        let mut flags = NodeFlags::from_bits(
            spec.flags.bits()
                & !(NodeFlags::ORIGIN.bits()
                    | NodeFlags::PAINTS.bits()
                    | NodeFlags::CORE_SET.bits()),
        );
        if flags.contains(NodeFlags::WALL) {
            flags.insert(NodeFlags::WAKES);
        }
        if parent != NIL {
            flags.remove(NodeFlags::IN_SCOPE);
            let up = self.flags[parent as usize];
            if up.contains(NodeFlags::OVERLAY) {
                flags.insert(NodeFlags::OVERLAY);
            }
            if up.intersects(NodeFlags::FOCUS_SCOPE | NodeFlags::IN_SCOPE)
                && (up.contains(NodeFlags::FOCUS_SCOPE) || self.parent[parent as usize] != NIL)
            {
                flags.insert(NodeFlags::IN_SCOPE);
            }
        }
        if parent == NIL {
            flags.insert(NodeFlags::ORIGIN);
        }
        if let Some(segment) = spec.segment {
            flags.insert(NodeFlags::PAINTS);
            if segment.overlay {
                flags.insert(NodeFlags::OVERLAY | NodeFlags::ORIGIN);
            }
            if segment.root {
                flags.insert(NodeFlags::ORIGIN);
            }
        }
        flags
    }

    /// The mounted [`NodeFlags::HOTKEYS`] node, if any.
    #[inline]
    #[must_use]
    pub fn hotkey_node(&self) -> Option<NodeId> {
        (self.hotkeys_slot != NIL)
            .then(|| self.ids.live_at(self.hotkeys_slot))
            .flatten()
    }

    /// Whether a [`NodeFlags::HOTKEYS`] node is mounted.
    #[must_use]
    pub const fn has_hotkeys(&self) -> bool {
        self.hotkeys_slot != NIL
    }

    /// Whether the mounted [`NodeFlags::HOTKEYS`] node opted into preempt
    /// delivery (`MountSpec::hotkeys_preempt`).
    #[must_use]
    pub const fn hotkeys_preempt(&self) -> bool {
        self.hotkeys_slot != NIL && self.hotkeys_flags & HOTKEYS_PREEMPT != 0
    }

    /// Whether the mounted [`NodeFlags::HOTKEYS`] node sleeps (bit 6 of its
    /// [`LaneBits`]): it hears no key. One bit of a byte, kept by
    /// [`Self::sync_hotkey_sleep`] where a sleep, a wake or the node's
    /// mount changes it, so a key pays no lookup of the node.
    #[inline]
    #[must_use]
    pub(crate) const fn hotkey_asleep(&self) -> bool {
        self.hotkeys_flags & HOTKEYS_ASLEEP != 0
    }

    /// Read the [`NodeFlags::HOTKEYS`] node's sleep from its lane bits into
    /// [`Self::hotkey_asleep`]: after a walk that set or cleared bit 6 (a
    /// sleep or a wake), and at its mount.
    #[cold]
    pub(crate) fn sync_hotkey_sleep(&mut self) {
        let asleep =
            self.hotkeys_slot != NIL && self.lanes[self.hotkeys_slot as usize].0 & ASLEEP_BIT != 0;
        if asleep {
            self.hotkeys_flags |= HOTKEYS_ASLEEP;
        } else {
            self.hotkeys_flags &= !HOTKEYS_ASLEEP;
        }
    }

    /// Refused second [`NodeFlags::HOTKEYS`] mounts counted in release builds.
    #[must_use]
    pub const fn hotkeys_refused(&self) -> u32 {
        self.hotkeys_refused as u32
    }

    /// Count of mounted [`NodeFlags::MODAL`] roots.
    #[must_use]
    pub const fn modal_roots(&self) -> u32 {
        self.modal_roots as u32
    }

    /// Cold exact recount of mounted `MODAL` roots when `modal_roots` reached
    /// `u8::MAX` (called after `unmount` already unlinked the freeing root).
    #[cold]
    #[inline(never)]
    fn count_modal_roots_capped(&self) -> u8 {
        let mut count: u8 = 0;
        for root in self.roots() {
            if self.flags[root.index() as usize].contains(NodeFlags::MODAL) {
                count = count.saturating_add(1);
                if count == u8::MAX {
                    break;
                }
            }
        }
        count
    }

    /// Whether at least one [`NodeFlags::MODAL`] root is mounted.
    #[must_use]
    pub const fn has_modal(&self) -> bool {
        self.modal_roots != 0
    }

    /// Whether a [`NodeFlags::MODAL`] root mounted or a node's text-entry
    /// flags changed since the last input check.
    #[inline]
    pub(crate) const fn input_sync_pending(&self) -> bool {
        self.hotkeys_flags & INPUT_SYNC_PENDING != 0
    }

    /// Whether a [`NodeFlags::MODAL`] root mounted since the last focus check.
    pub(crate) const fn modal_clear_owed(&self) -> bool {
        self.hotkeys_flags & MODAL_CLEAR_OWED != 0
    }

    /// Clear the pending modal focus-clear flag after checking focus.
    pub(crate) const fn clear_modal_clear_owed(&mut self) {
        self.hotkeys_flags &= !MODAL_CLEAR_OWED;
    }

    /// Take and clear the pending text-flags-changed bit.
    pub(crate) const fn take_text_flags_changed(&mut self) -> bool {
        let changed = self.hotkeys_flags & TEXT_FLAGS_CHANGED != 0;
        self.hotkeys_flags &= !TEXT_FLAGS_CHANGED;
        changed
    }

    /// `id`'s index when it is mounted.
    fn index_of(&self, id: NodeId) -> Option<u32> {
        self.ids.contains(id).then_some(id.index())
    }

    /// The id of the node at `index`, which is linked into the tree (and so
    /// mounted), or `None` for `NIL`.
    pub(crate) fn id_of_linked(&self, index: u32) -> Option<NodeId> {
        if index == NIL {
            return None;
        }
        self.ids.live_at(index)
    }

    /// The parent index of the mounted node at `index` (`NIL` for a root).
    pub(crate) fn parent_index(&self, index: u32) -> u32 {
        self.parent[index as usize]
    }

    /// Permanently reserve a dense, collision-free [`kui_records::SegmentId`]
    /// for the window-owned overlay-band emitter segment.
    ///
    /// Uses a retired slot in `ids` so the segment index stays dense (keeping
    /// `FrameDelta`'s segment index compact) while never colliding with any
    /// mounted or future node segment and never appearing in `len()`,
    /// `contains()`, `id_at()`, `roots()`, or `preorder()`.
    #[cfg(not(all(test, loom)))]
    pub(crate) fn reserve_band_segment(&mut self) -> Option<kui_records::SegmentId> {
        let index = self.ids.reserve_retired(self.max_slots)?;
        self.kind.push(NodeKind::new(0));
        self.parent.push(NIL);
        self.depth.push(0);
        self.lanes.push(LaneBits::NONE);
        self.flags.push(NodeFlags::NONE);
        self.reserve.push(RecordReserve::NONE);
        self.rows.push(RowSpan::default());
        self.origin.push(RowSpan::default());
        self.child_row.push(NO_CHILD_ROW);
        self.label.push(order::UNLABELLED);
        self.links.reset(index);
        kui_records::SegmentId::new(index, 1).ok()
    }

    /// `at` resolved among `parent`'s children.
    fn resolve(&self, parent: u32, at: At) -> Result<Pos, NodeError> {
        let (sibling, before) = match at {
            At::Start => return Ok(Pos::Start),
            At::End => return Ok(Pos::End),
            At::Before(sibling) => (sibling, true),
            At::After(sibling) => (sibling, false),
        };
        let sibling = self.index_of(sibling).ok_or(NodeError::StaleAnchor)?;
        if self.parent[sibling as usize] != parent {
            return Err(NodeError::NotASibling);
        }
        Ok(if before {
            Pos::Before(sibling)
        } else {
            Pos::After(sibling)
        })
    }

    /// Free the mounted node at `index`: its id, its rows and its share of
    /// the reserve totals. Its links are left for the unmount walk.
    fn free(&mut self, index: u32) -> Unmounted {
        let i = index as usize;
        let id = self
            .ids
            .live_at(index)
            .expect("an unmount frees only mounted nodes");
        let span = self.rows[i];
        let origin = self.origin[i];
        let gone = Unmounted {
            id,
            kind: self.kind[i],
            flags: self.flags[i],
            reserve: self.reserve[i],
            rows: self.row_alloc.rows(span),
            origin: self.row_alloc.rows(origin).get(0),
        };
        self.row_alloc.free(span);
        self.row_alloc.free(origin);
        self.rows[i] = RowSpan::default();
        self.origin[i] = RowSpan::default();
        self.child_row[i] = NO_CHILD_ROW;
        self.totals.sub(gone.reserve);
        if self.parent[i] == NIL && gone.flags.contains(NodeFlags::MODAL) {
            if self.modal_roots == u8::MAX {
                self.modal_roots = self.count_modal_roots_capped();
            } else {
                self.modal_roots -= 1;
            }
        }
        if self.hotkeys_slot == index {
            self.hotkeys_slot = NIL;
            self.hotkeys_flags &= !(HOTKEYS_PREEMPT | HOTKEYS_ASLEEP);
        }
        self.ids.release(id);
        gone
    }

    /// Plant `mutant` on this table (`mutants`): the incremental oracle's
    /// tests plant one on the table they check, and none on the fresh one
    /// they compare it with.
    #[cfg(feature = "mutants")]
    pub const fn plant(&mut self, mutant: Mutant) {
        self.mutant = Some(mutant);
    }

    /// Whether a bug is planted on the table (`mutants`).
    #[cfg(feature = "mutants")]
    pub(crate) const fn planted(&self) -> bool {
        self.mutant.is_some()
    }

    /// [`Mutant::GenerationStays`]: a reused slot takes back its last
    /// occupant's generation.
    #[cfg(feature = "mutants")]
    fn planted_lease(&mut self, id: NodeId) -> NodeId {
        if self.mutant != Some(Mutant::GenerationStays) || id.generation() == 1 {
            return id;
        }
        self.ids
            .set_generation_for_test(id.index(), id.generation() - 1);
        self.ids
            .live_at(id.index())
            .expect("the slot was just leased")
    }

    /// [`Mutant::RowGenerationStays`]: a reused block takes back its last
    /// occupant's generation.
    #[cfg(feature = "mutants")]
    fn planted_rows(&mut self, span: RowSpan) {
        if self.mutant != Some(Mutant::RowGenerationStays) {
            return;
        }
        let Some(first) = self.row_alloc.rows(span).get(0) else {
            return;
        };
        if first.generation() > 1 {
            self.row_alloc
                .set_generation_for_test(span.base, first.generation() - 1);
        }
    }

    /// The table's id space, for tests that reach the retirement path.
    #[cfg(test)]
    pub(crate) const fn ids_mut_for_test(&mut self) -> &mut Ids<Node> {
        &mut self.ids
    }

    /// The table's row space, for tests that reach the retirement path.
    #[cfg(test)]
    pub(crate) const fn rows_mut_for_test(&mut self) -> &mut RowAlloc {
        &mut self.row_alloc
    }

    /// Lower the most slots the table leases, so a test reaches
    /// [`NodeError::Full`] without mounting [`NodeTable::MAX_NODES`] nodes.
    #[cfg(test)]
    pub(crate) const fn set_max_slots_for_test(&mut self, slots: u32) {
        self.max_slots = slots;
    }
}

/// An unmount's walk: post-order through the links, each node freed once
/// its children are. A freed node's links stay readable until a later
/// mount reuses its slot, which cannot happen while the walk holds the
/// table. Dropping the walk finishes it, so a panicking callback cannot
/// leave freed nodes in the tree.
struct Unmounting<'t> {
    table: &'t mut NodeTable,
    root: u32,
    next: u32,
}

impl Unmounting<'_> {
    #[inline]
    fn step(&mut self) -> Option<(Unmounted, LaneBits)> {
        let current = self.next;
        if current == NIL {
            return None;
        }
        let links = &self.table.links;
        self.next = if current == self.root {
            NIL
        } else {
            match links.next(current) {
                NIL => self.table.parent[current as usize],
                sibling => links.first_leaf(sibling),
            }
        };
        let lanes = self.table.lanes[current as usize];
        Some((self.table.free(current), lanes))
    }
}

impl Unmounting<'_> {
    /// [`Mutant::UnmountLeavesChild`]: step past the next node, which is
    /// not the root, without freeing it.
    #[cfg(feature = "mutants")]
    fn leave_one(&mut self) {
        let links = &self.table.links;
        self.next = match links.next(self.next) {
            NIL => self.table.parent[self.next as usize],
            sibling => links.first_leaf(sibling),
        };
    }

    /// The rest of the walk, unreported: only a panicking callback leaves
    /// any. Kept out of line so the walk's loop inlines `step`.
    #[cold]
    #[inline(never)]
    fn finish(&mut self) {
        while self.step().is_some() {}
    }
}

impl Drop for Unmounting<'_> {
    fn drop(&mut self) {
        if self.next != NIL {
            self.finish();
        }
    }
}

/// One mounted node's header ([`NodeTable::node`]). Every read is O(1).
#[derive(Clone, Copy)]
pub struct NodeRef<'a> {
    table: &'a NodeTable,
    index: u32,
    id: NodeId,
}

impl<'a> NodeRef<'a> {
    /// Its id.
    #[must_use]
    pub const fn id(self) -> NodeId {
        self.id
    }

    /// Its kind.
    #[must_use]
    pub fn kind(self) -> NodeKind {
        self.table.kind[self.index as usize]
    }

    /// Its parent, or `None` for a root.
    #[must_use]
    pub fn parent(self) -> Option<NodeId> {
        self.table
            .id_of_linked(self.table.parent[self.index as usize])
    }

    /// Its build depth: the key the Build, Measure and Place work lists
    /// order it by. 0 for a base root; a pop-up's root takes its owner's
    /// plus one ([`crate::phase::Kids::portal`]), and a child its parent's
    /// plus one.
    #[must_use]
    pub fn depth(self) -> u16 {
        self.table.depth[self.index as usize]
    }

    /// Its lane bits.
    #[must_use]
    pub fn lanes(self) -> LaneBits {
        self.table.lanes[self.index as usize]
    }

    /// Its flags.
    #[must_use]
    pub fn flags(self) -> NodeFlags {
        self.table.flags[self.index as usize]
    }

    /// Its record reserve.
    #[must_use]
    pub fn reserve(self) -> RecordReserve {
        self.table.reserve[self.index as usize]
    }

    /// Its draw-order label, or `None` until the next
    /// [`NodeTable::label_pending`] after it was mounted or moved. Labels
    /// rise strictly along the whole table's tree order.
    #[must_use]
    pub fn label(self) -> Option<u64> {
        let label = self.table.label[self.index as usize];
        (label != order::UNLABELLED).then_some(label)
    }

    /// Its rows.
    #[must_use]
    pub fn rows(self) -> NodeRows {
        self.table
            .row_alloc
            .rows(self.table.rows[self.index as usize])
    }

    /// Its origin row, when it is a segment root ([`NodeFlags::ORIGIN`]).
    #[must_use]
    pub fn origin_row(self) -> Option<PropId> {
        self.table
            .row_alloc
            .rows(self.table.origin[self.index as usize])
            .get(0)
    }

    /// The owned row its descendants hang from, when declared at mount
    /// ([`MountSpec::child_row`]).
    #[must_use]
    pub fn child_row(self) -> Option<PropId> {
        let slot = self.table.child_row[self.index as usize];
        (slot != NO_CHILD_ROW).then(|| {
            self.rows()
                .get(usize::from(slot))
                .expect("a mounted child_row is within the node's rows")
        })
    }

    /// Its children, in order.
    #[must_use]
    pub const fn children(self) -> ChildSlots<'a> {
        ChildSlots::new(self.table, self.index)
    }

    /// The sibling after it.
    #[must_use]
    pub fn next_sibling(self) -> Option<NodeId> {
        self.table.id_of_linked(self.table.links.next(self.index))
    }

    /// The sibling before it.
    #[must_use]
    pub fn prev_sibling(self) -> Option<NodeId> {
        self.table.id_of_linked(self.table.links.prev(self.index))
    }
}

impl fmt::Debug for NodeRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeRef")
            .field("id", &self.id)
            .field("kind", &self.kind())
            .field("parent", &self.parent())
            .field("depth", &self.depth())
            .field("flags", &self.flags())
            .field("children", &self.children().len())
            .finish()
    }
}

/// A node and its ancestors, up to the root ([`NodeTable::ancestors`]).
#[derive(Clone)]
pub struct Ancestors<'a> {
    table: &'a NodeTable,
    next: u32,
}

impl Iterator for Ancestors<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let current = self.table.id_of_linked(self.next)?;
        self.next = self.table.parent[self.next as usize];
        Some(current)
    }
}

impl FusedIterator for Ancestors<'_> {}

impl fmt::Debug for Ancestors<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.clone()).finish()
    }
}
