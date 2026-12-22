//! Dispatch: a window's input delivered to its bodies at the frame's
//! produce point ([`Phases::dispatch`]), before the frame, on the last
//! frame's layout.
//!
//! **The hit rule.** A node takes hits only inside its own rect, and so
//! does its subtree: what overflows paints but takes none, and an
//! unmeasured node (size 0) takes none. Each level's children are tried
//! last to first, since the later sibling is on top. A child takes the hit
//! only if its subtree yields a target, a node with [`NodeFlags::POINTER`];
//! otherwise the hit falls through to the sibling below, and a leaf
//! without `POINTER` is passed with no descent. The target is the deepest
//! `POINTER` node found. `POINTER` blocks whether or not the node handles
//! the event: an unhandled event bubbles to its ancestors, never to the
//! sibling below. So a foreground child (a border, a focus ring) blocks
//! nothing unless it takes pointer input, and a panel over a button blocks
//! it only with `POINTER`.
//!
//! **Roots.** The window's roots are tried in turn until one yields a
//! target: the `OVERLAY` roots first, last to first, since they draw above
//! everything, then the others, last to first. Every root is the
//! viewport's size, so a modal root blocks what is under it by carrying
//! `POINTER` itself. Under a plain root, a node in a nested overlay (an
//! `OVERLAY` node below the root, or a node under one) draws above its
//! later siblings but would be hit in sibling order, so it cannot take
//! pointer input: the table refuses `POINTER` on one at mount and in
//! `set_flags` ([`PointerInNestedOverlay`]). `OVERLAY` is fixed at mount
//! and inherited from the parent, so no later change can leave one there;
//! a debug build's hit check stays as a guard. An overlay root's subtree
//! is the overlay band, so there sibling order is draw order.
//!
//! [`PointerInNestedOverlay`]: crate::node::NodeError::PointerInNestedOverlay
//!
//! **The scan.** Each level is scanned last to first: O(the siblings it
//! passes) per level. A parent with many children answers from its hit
//! index instead (see `hit`): the same children in the same order, pruned
//! by their bounding boxes, so O(log s) per level where layout follows
//! sibling order. The scan stays as the reference the index answers
//! against.
//!
//! **Bubbling and hover.** The hover chain is the `POINTER` nodes from the
//! target's root down to the target. An event goes to the target, then up
//! the chain until a node handles it. Each pointer input re-tests the
//! chain: the nodes that left it get [`Event::Leave`] (deepest first),
//! then those that joined get [`Event::Enter`] (shallowest first). The
//! pointer leaving the window sends `Leave` to the whole chain. After a
//! frame that moved, resized or restructured anything, [`Phases::rehover`]
//! re-tests the chain at the pointer's last position; handlers run only
//! if it changed.
//!
//! **Capture.** [`EventCx::capture`] in a down's handler sends the
//! pointer's moves and ups to that node, in its own coordinates, with no
//! hit test, until the last button is up, [`EventCx::release`], or the
//! node unmounts or hides (see "Hidden nodes"). The hover chain is frozen
//! while it lasts, and re-tested when it ends.
//!
//! **Cancel.** [`Event::Cancel`] goes to the captor, or else to the node
//! that handled the press: when the OS takes the pointer
//! ([`Input::Cancel`]), when the window loses key focus with a button down
//! ([`Input::Blur`]), and when the press's target unmounts or hides. It
//! ends the capture, and the ups of the buttons held then are swallowed. A captor
//! that another node takes the pointer from (at a drag's start or a long
//! press) hears it then, since its up goes to the new captor; from then on
//! the press is the new captor's: a later cancel passes the old one over,
//! a drag that follows starts at the new captor, and only the new captor's
//! unmount (or hiding) cancels the press. When the window loses key focus, each node that handled
//! a key's first down whose release has not come hears it too, once (a
//! node the pointer's cancel reached included), and the rest of that
//! press, its repeats and its release, is swallowed until the key is
//! pressed afresh. A key is known by its place on the keyboard
//! ([`Input::Key`]'s `code`) when the host gives one, and by its
//! logical key otherwise, so Shift+A coming up as 'a' still ends its press.
//!
//! **Focus.** A down focuses the deepest node carrying both
//! [`NodeFlags::FOCUSABLE`] and [`NodeFlags::CLICK_FOCUS`] among its
//! target's ancestors (the target first, `POINTER` or not), before the
//! down is delivered. With none, if the currently focused node carries
//! [`NodeFlags::BLUR_OUTSIDE`] and a primary down lies outside its subtree
//! (or on empty space), the focus clears (`FocusCause::Pointer`) before the
//! down is delivered; otherwise the focus stays, as `AppKit` does (a
//! secondary down outside, which opens a context menu, keeps it).
//! [`Event::FocusLost`] goes to the node that had it, then
//! [`Event::FocusGained`] to the new one, at the produce point. When the
//! focused node unmounts, the focus falls to the deepest live `FOCUSABLE`
//! node on its last path, or to none: at the next input, or at the hover
//! re-test after the frame ([`Phases::rehover`]), whichever comes first.
//! When it hides, the focus falls at that re-test (see "Hidden nodes").
//! A handler takes the focus for its own node with [`EventCx::focus`],
//! and any code with a lease moves it, or clears it, with
//! [`super::Lease::focus`]: from a handler once its input is delivered,
//! from outside one before the next input (at the next dispatch or hover
//! re-test). So a modal root takes the keys from a focused field below it
//! by clearing the focus, and a root's hotkey can focus a search field.
//! Each [`Event::FocusGained`] says what moved the focus and whether to
//! show a ring, by CSS's `:focus-visible` heuristic; the window keeps two
//! flags for it, the focus's own and whether the last input that tells
//! was a key press, set as each input is dispatched.
//!
//! **Keys** take the key route, as any event that goes their way will.
//! When the window mounts a hotkey node ([`NodeFlags::HOTKEYS`]) with
//! [`MountSpec::hotkeys_preempt`](crate::node::MountSpec::hotkeys_preempt),
//! a fresh non-modifier press or command goes to it first with
//! [`Pass::Preempt`], ahead of any captor, focus, or modal root. Unless
//! handled there, it takes the key route ([`Pass::Route`]): first to the
//! captor when it has [`NodeFlags::KEYS`], so Esc mid-drag reaches the
//! drag's captor wherever the focus is; a captor passes on what it does
//! not handle (a body's default). Unless the captor handled it, it goes
//! on to the focused node, then up its ancestors to each node with
//! `KEYS`, until one handles it, passing the captor over: a node hears a
//! key once. With no focus, it goes first to the newest key home that
//! may hear it ([`Lease::set_key_home`]: a main scroll's frame, as macOS
//! sends keys to a window's main scroll view), then to the last root with
//! `KEYS` or [`NodeFlags::MODAL`] (unless that is the captor or the key
//! home, and delivering only when that root carries `KEYS`), so a tooltip
//! root does not silence the main root's keys and a modal root takes them
//! by carrying it. A key home below such a root hears none. If
//! the route leaves a fresh press or command unhandled and a hotkey node
//! is mounted, it gets a final pass with [`Pass::LastStop`] (also with
//! no focus, and for a command before the beep). When a `MODAL` root
//! mounts while focus lies below it, focus clears (`FocusCause::Program`)
//! at the next input or [`Phases::rehover`], whichever comes first.
//! Once a node handles a non-modifier press, that press's repeats and
//! release go directly to that holder ([`Pass::Direct`]) rather than back
//! along the key route: a route-node holder gets repeats only while a
//! fresh press would still reach it (it is the focus, a `KEYS` ancestor
//! on the focus path, the `KEYS` captor, or with no focus the `KEYS` key
//! root or the key home that may hear one), else dropped; its release
//! always reaches the holder while mounted, even if focus moved or cleared
//! or a `KEYS` or `MODAL` overlay mounted mid-press. The hotkey node always gets both repeats and
//! release. A press nobody handled, a release with no recorded press, and
//! the rest of a press whose holder unmounted reach no node (though every
//! non-modifier release still updates [`EventCx::last_key_up`]). Modifier
//! keys' own `Key` edges take the key route with no holder; modifier
//! state changes ([`Input::Modifiers`]) reach the hotkey node as
//! [`Event::Modifiers`] (`Pass::Direct`). A key's handler never takes the
//! pointer, though the captor may give its own capture back with
//! [`EventCx::release`]. An unhandled Tab, or Shift-Tab (including its
//! repeats), moves the focus to the next, or previous, `FOCUSABLE` node
//! in tree order within the focused node's root, passing a node laid out
//! at zero size (only the node's own size counts, not its ancestors') and
//! a hidden one (a node mounted since the last frame, not laid out yet,
//! is a stop unless an ancestor is hidden), wrapping once (with no focus:
//! the first, or last, in the last root with `KEYS` or `MODAL`, or else
//! in the window's first root). So a modal root keeps the focus that is
//! in it. That is O(the root's nodes), on that key's frame only. A focus
//! scope is one stop, a control is one only with Full Keyboard Access, and
//! a container may put its stops in an order of its own (see `scope`).
//!
//! **Gestures.** They follow the first button of a press, on its target,
//! by the OS's stamps, and bubble up the target's `POINTER` ancestors as
//! the down did. A move past the slop (4 points) is a drag:
//! [`Event::DragStart`], before the move that crossed. An up of that
//! button on the same target with no drag is a [`Event::Click`], after the
//! up; it counts one more than the last click's when it went down within
//! 500 ms of that click's up and 4 points of its down, on the same target
//! with the same button. A press held 500 ms within the slop is a
//! [`Event::LongPress`], armed only when a node on the hover chain has
//! [`NodeFlags::GESTURES`], so a plain held press wakes nothing; it fires
//! in order among the input (before an input stamped at or after its
//! deadline), or at the first dispatch whose `now` reaches it
//! ([`Phases::next_deadline`] asks for that frame), once, and no click
//! follows it. The up, a drag, a cancel or the target's unmount or hiding
//! disarm it.
//! A cancel also goes to the nodes that handled the long press and the
//! drag's start, each node once.
//!
//! **Deadlines.** A node asks for [`Event::Deadline`] at an instant with
//! [`EventCx::arm_deadline`] (outside a handler, [`Lease::arm_deadline`]):
//! one a node, a new ask replacing the old and `None` cancelling, eight in
//! the window. Each fires once, to that node alone ([`Pass::Direct`]), in
//! time order with the long press and among the input, as the long press
//! does; [`Phases::next_deadline`] asks the window for the dispatch that
//! fires the earliest. Nothing is armed while idle, so an idle window
//! wakes for nothing. A node's unmount clears its deadline. A covered
//! window wakes for none, and none fires there, input or no input: one
//! that passed fires at the first dispatch after the window shows, and
//! [`EventCx::covered_epoch`] tells a handler that the window was covered
//! since the arm, an arm made under the cover included.
//!
//! **The wheel's target** (F-289). A phased scroll
//! ([`crate::input::WheelPhase`]) is a sequence, from its `Began` through
//! the momentum after its fingers lift. Its start is hit-tested (its
//! `Began`, or the `MomentumBegan` of momentum that opens a sequence of
//! its own), and its wheels go up from the node it began over until the
//! first that moves: a trackpad's `Began` can carry no delta. That wheel
//! is cut to its dominant axis (the larger, the vertical on a tie), so a
//! strip that scrolls only across does not take a vertical gesture, and
//! the node that takes it ([`Handled::Yes`]) keeps the rest of the
//! sequence. A node that cannot scroll that way, at its edge or on that
//! axis, or that does nothing with the wheel, passes it on; the carve-out
//! is a node that uses the wheel on purpose (a chart's zoom, a rotary or
//! zoom on a 3D surface), which takes it as a scroller does. Still wheels
//! before it go up from the begun node the same way, and a scroll view
//! passes them on. When no node takes it, the innermost scroller on its
//! axis that it reached ([`NodeFlags::SCROLLS_X`] for a wheel across,
//! [`NodeFlags::SCROLLS_Y`] for one down) keeps the sequence, every
//! scroller there being at its edge; with none, the rest goes nowhere.
//! Only that wheel is cut: the rest come whole, to that node alone,
//! with no hit test and no bubble: it keeps the sequence at its edge,
//! momentum included, an inner scroller that slides under the pointer does
//! not take it, and the sequence goes on after the pointer leaves the
//! window, at its last place. A begun node that unmounts before the first
//! move was only the leaf under the pointer: the next wheel begins again
//! by a hit test (or goes nowhere, the pointer out of the window, and an
//! end goes nowhere too); a captor that unmounts drops the sequence begun
//! under its capture. A sequence begun over nothing, or with the pointer
//! out of the window, goes nowhere. The OS taking the pointer
//! ([`Input::Cancel`]) sends the sequence's node a `Cancelled` wheel (up
//! from the node it began over, while it has none) and drops the rest of
//! the sequence, and so does the keeping node's unmount (with no event);
//! the next sequence begins afresh. Its node hiding ends it too (see
//! "Hidden nodes"). A wheel click (no phase) is
//! hit-tested each time and goes up to the first node that takes it, and
//! a captor takes every wheel but the rest of a sequence that lost its
//! node or that no node kept.
//!
//! A sequence's end (`MomentumEnded` or `Cancelled`) leaves no latch,
//! whoever took it, a captor too. An end with no latch goes to no node, a
//! captor neither, since none holds its sequence: not to one the pointer
//! has since come over. A capture that begins ends the sequence in
//! progress, whoever holds it, the capturing node too: its node hears
//! `Cancelled`, as when the OS takes the pointer, and the rest of that
//! sequence goes nowhere, during the capture and after it. A captor that
//! captures again, at a drag's start or a long press, begins nothing. A
//! sequence that begins under a capture (its `Began`, or momentum that
//! opens a sequence of its own) keeps to the captor alone, during the
//! capture and after it: its still wheels, its first move and a cancel
//! before that move go to the captor only, never up to its ancestors, and
//! the captor keeps the rest when it takes the first move or scrolls on
//! its axis (its flag checked on it alone); else the rest goes nowhere.
//! The host's glue ends a sequence left open, a
//! lift with no momentum after it, with a `Cancelled` wheel when the next
//! sequence starts (kui-app's `CoreWindow`), so the latch never takes the
//! next sequence's momentum.
//!
//! **Hidden nodes** (F-619). A container hides a child by not measuring it
//! in its run: the child and its subtree lose their layout (size 0) and
//! keep their place in the tree. Hidden is out of view for input, as it is
//! for Paint wakes and loops. A hidden node takes no hit (it has no area)
//! and is no Tab stop. A focus asked for it lands only while a frame is
//! wanted, on trust: that frame may show it (a handler shows a tab's page
//! and focuses its field in one input), and the re-test after it judges
//! it. That trust is for a move only: a restore never lands on a hidden
//! node ([`Phases::take_asked`]). A node mounted since the last frame
//! awaits its first layout: it is a Tab stop and takes the focus unless an
//! ancestor is hidden, and once a frame has passed it over without
//! measuring it, it is hidden. At the
//! hover re-test after a frame that hid a node, or while the focus has no
//! layout ([`Phases::rehover`]), input that a hidden node holds ends as on
//! its unmount, and the node, still
//! mounted, hears it: a press whose target is hidden is cancelled
//! ([`Event::Cancel`], as above); a capture whose captor is hidden ends; a
//! wheel sequence whose node is hidden (the one it keeps to, or the one it
//! began over) hears `Cancelled`, as when the OS takes the pointer, and the
//! rest of it goes nowhere; and a hidden focus falls to the deepest
//! `FOCUSABLE` ancestor that is not hidden, or to none. The exception is a
//! drag: once a node has handled a press's [`Event::DragStart`], hiding its
//! source (a dashboard hides the tile it drags while a ghost follows the
//! pointer) ends neither the press nor the capture, nor a wheel sequence
//! the captor keeps, and the drag ends at its up (the drop) or a cancel, as
//! any other. Showing a node again gives nothing back: the focus stays
//! where it fell. A container that keeps rows mounted but unmeasured (a
//! virtual list) hides them in this sense, so a focus or a press on a row
//! that scrolls out of view ends; recycle or unmount rows instead.
//!
//! **The cursor.** After each dispatch that delivered input, each hover
//! re-test, and the re-test after a frame that rebound a `CURSOR` node to
//! unequal props (on the standing chain, with no hit test, when nothing
//! moved or restructured), while the pointer is in the window, the captor
//! is asked for
//! the cursor ([`super::Body::cursor`]), then the hover target and up the
//! chain, each only with [`NodeFlags::CURSOR`]; the first answer wins, and
//! with none it is the default.
//! [`Phases::take_cursor`] gives it once each time it changes, for the
//! host. The pointer leaving the window keeps it: the host shows the
//! window's cursor only over the window.
//!
//! **Commands.** A menu's command ([`Input::Command`]) takes the key
//! route, with none of a key's holding or swallowing. It leaves the key
//! modality alone (a click in the menu is not a key), but a focus its
//! handler takes is a keyboard focus, which shows the ring
//! ([`Event::FocusGained`]). A focus that takes text gets Select All as
//! the text command, after a `KEYS` captor that is not the focus, which
//! hears it as the command first; when the focus does not handle it, its
//! ancestors with `KEYS` hear it as the command, as the Command-A key goes
//! on to them. If that captor's handler takes the text away from the
//! focus, the rest of the key route hears it as the command. An Undo or a
//! Redo no node handles runs the newest group of the window's app undo hub
//! ([`Lease::undo_push`]), a held chord's repeats one group each, unless a
//! modal pop-up is open over the app: the app is out of reach, and the
//! command beeps. A text field handles them only while its own typing is
//! the newer change ([`EventCx::undo_tier`]). A command nothing answers owes the host one
//! beep ([`Phases::take_beep`]), however many there were, as does a node's
//! ask ([`Lease::beep`]): a field that owns a Copy with nothing selected
//! handles it, so it goes no further, and beeps. A Paste carries the text
//! the host read from the pasteboard before it sent it, and a Cut's or a
//! Copy's text goes to the host through the lease
//! ([`Lease::write_clipboard`], taken with [`Phases::take_clipboard`]):
//! the pasteboard is the host's alone, so the thread that builds frames
//! never waits on it.
//!
//! **Text input.** Text and editing commands from the host's text system
//! ([`Input::Text`]) go to the focused node when it has
//! [`NodeFlags::TEXT_INPUT`], and no further; each one's fate, the barrier
//! a focus change raises, and the answer the host's text client reads
//! ([`Phases::take_ime`]) are in `ime`'s doc.
//!
//! **Cost.** A frame with no input and no deadline due dispatches nothing.
//! Input with no press and no focus asked passes over the deadline and the
//! focus checks. The cursor costs a call per `CURSOR` node asked, at most
//! the chain's depth, per dispatch and per re-test, and once more per frame
//! that rebound any `CURSOR` node to unequal props, hovered or not (a
//! rebind costs a flags read until one sets the flag); with no captor and
//! no `CURSOR` node on the chain, none. A key or button press stores one
//! flag for the ring's advice, and a key's press or release scans the keys
//! held, at most 8, kept inline. A key reads the captor's flags when there
//! is one, and with a `KEYS` captor walks its ancestors once for its
//! origin; each hop of the focus path compares its node with the captor.
//! A frame that hid a node, or a focus with no layout, costs the re-test
//! after it a check of the press, the captor, the wheel's node and the
//! focus: O(1) each for a node that had a layout. A focus move reads the
//! new focus's layout once. No key, press, wheel or move checks more than
//! before; Tab tests only its pick for hidden, and scans again only when
//! the pick is hidden (`scope` has the other two cases).
//! Nothing here allocates once the chain, the scan's path, the focus and
//! gesture paths and the index's stack have held as many entries as they
//! hold now; the chain and the paths hold 64 from the start, and the stack
//! 256.

use std::any::Any;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod ime;

pub(in crate::phase) use ime::ImeState;
pub use ime::TextInputCx;

use super::hit::{Cursor, STACK};
use super::measure::rect_size;
use super::overlay::Planted;
#[cfg(feature = "mutants")]
use super::overlay::PopupMutant;
use super::{Lease, Marks, Phases, StateId, Tree};
use crate::input::{
    BlurCause, Button, Command, CursorIcon, Event, FocusCause, Handled, Input, Key, KeyCode,
    KeysDown, Modifiers, NamedKey, Pass, Pending, Point, Stamp, Step, TextCommand, TextInput,
    WheelPhase,
};
use crate::layout::Size;
use crate::node::{NodeFlags, NodeId, NodeRef, NodeTable};
use crate::overlay::Dismiss;
use crate::visits::Visits;

/// Nodes the hover chain, the scan's path and the focus readers' move chain
/// hold before they allocate.
pub(super) const DEPTH: usize = 64;
/// Keys held at once: the list never grows past them ([`Phases::key_input`]).
const KEYS_HELD: usize = 8;
/// Nodes that may hold a deadline at once ([`EventCx::arm_deadline`]): a
/// pop-up layer uses up to four together (a tooltip's delay, a submenu's
/// hover intent, a toast's expiry, a held key's repeat), so eight leave
/// room.
const NODE_DEADLINES: usize = 8;
/// The most deadlines one [`Phases::fire_due`] fires: the long press and a
/// full table. A node that keeps re-arming in the past cannot hold the
/// thread past it.
pub(super) const FIRES_A_CALL: usize = 1 + NODE_DEADLINES;

/// What pairs a key's press with its release: its physical key code
/// when the host gave one, else its logical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyId {
    Code(KeyCode),
    Logical(Key),
}

impl KeyId {
    fn of(key: Key, code: Option<KeyCode>) -> Self {
        code.map_or(Self::Logical(key), Self::Code)
    }
}

/// Who holds a key press currently tracked in [`HeldKeys`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Handled by this node (repeats and release go directly to it while live).
    Node(NodeId),
    /// Unhandled press still physically held (appears in [`KeysDown`], dropped on blur).
    Nobody,
    /// Press cancelled by a window blur (swallows repeats and release; omitted from [`KeysDown`]).
    Blurred,
}

/// The four tracked modifier flags in fixed slot order for [`HeldMods`].
const MOD_BITS: [Modifiers; 4] = [
    Modifiers::SHIFT,
    Modifiers::CONTROL,
    Modifiers::ALT,
    Modifiers::SUPER,
];

/// Held modifier flags and when each became held (`Input::Modifiers`).
#[derive(Debug, Clone, Copy)]
struct HeldMods {
    held: Modifiers,
    down_at: [Option<Instant>; 4],
}

impl HeldMods {
    const fn new() -> Self {
        Self {
            held: Modifiers::NONE,
            down_at: [None; 4],
        }
    }

    fn update(&mut self, modifiers: Modifiers, at: Instant) {
        for (i, &bit) in MOD_BITS.iter().enumerate() {
            if modifiers.contains(bit) {
                if !self.held.contains(bit) {
                    self.down_at[i] = Some(at);
                }
            } else {
                self.down_at[i] = None;
            }
        }
        self.held = modifiers;
    }

    const fn clear(&mut self) {
        self.held = Modifiers::NONE;
        self.down_at = [None; 4];
    }

    fn fresh(&self, cutoff: Option<Instant>) -> Modifiers {
        let mut out = Modifiers::NONE;
        for (i, &bit) in MOD_BITS.iter().enumerate() {
            if self.held.contains(bit)
                && self.down_at[i].is_some_and(|down| cutoff.is_none_or(|cut| down > cut))
            {
                out |= bit;
            }
        }
        out
    }
}

/// Every fresh non-modifier press whose release has not come (both handled
/// and unhandled, plus blurred presses awaiting release), held modifier
/// timestamps, `last_key_up`, fresh-modifier cutoff, the modal opener
/// (the focus a sheet took, for its return when the sheet closes), and the
/// nodes' deadlines. One entry per key, oldest first, at most
/// [`KEYS_HELD`], boxed in [`InputState`].
#[derive(Debug)]
struct HeldKeys {
    entries: [(KeyId, Holder); KEYS_HELD],
    len: u8,
    mods: HeldMods,
    fresh: Modifiers,
    last_key_up: Option<Instant>,
    last_menu_or_cmd: Option<Instant>,
    /// The node the captor handed the capture to
    /// ([`EventCx::pass_capture`]), taken as its event settles; cleared
    /// when the capture ends or moves.
    passed: Option<NodeId>,
    /// The nodes' deadlines ([`EventCx::arm_deadline`]), one a node, in
    /// the order each took its slot (a replace keeps it; a re-arm from
    /// the firing handler takes a new one, the fired entry being freed
    /// first): the first `node_deadlines_len` are `Some`. An
    /// unmounted node's entry is skipped by every reader and freed at an
    /// armed dispatch's end, or when an arm finds the table full.
    node_deadlines: [Option<(NodeId, Instant)>; NODE_DEADLINES],
    node_deadlines_len: u8,
    /// Arms refused because the table was full of mounted nodes'
    /// deadlines ([`Phases::deadlines_full`]).
    node_deadlines_full: u32,
    /// Calls that fired [`FIRES_A_CALL`] deadlines and left due ones for
    /// the next ([`Phases::deadline_fires_capped`]).
    node_deadline_caps: u32,
    /// The tree's restructure count when the unmounted nodes' entries were
    /// last freed: only an unmount leaves one, and every unmount counts.
    node_deadlines_pruned: u64,
}

// Boxed in the input state, which keeps only the pointer: pinned, so the
// box grows only on purpose. A debug build's node ids carry their space's
// tag (`Handle` in handle.rs), and `Option<Instant>` varies by OS (16 B
// on macOS, 24 B on Linux). The deadlines add their table, two counts and
// the restructure count of their last prune; their length fits in the
// padding.
const HELD_KEYS_SIZE: usize = if cfg!(debug_assertions) {
    216 + 6 * size_of::<Option<Instant>>()
} else {
    184 + 6 * size_of::<Option<Instant>>()
} + NODE_DEADLINES * size_of::<Option<(NodeId, Instant)>>()
    + 2 * size_of::<u32>()
    + size_of::<u64>();
const _: () = assert!(size_of::<HeldKeys>() == HELD_KEYS_SIZE);

impl HeldKeys {
    const fn new() -> Self {
        Self {
            entries: [(KeyId::Logical(Key::Unidentified), Holder::Nobody); KEYS_HELD],
            len: 0,
            mods: HeldMods::new(),
            fresh: Modifiers::NONE,
            last_key_up: None,
            last_menu_or_cmd: None,
            passed: None,
            node_deadlines: [None; NODE_DEADLINES],
            node_deadlines_len: 0,
            node_deadlines_full: 0,
            node_deadline_caps: 0,
            node_deadlines_pruned: 0,
        }
    }

    fn as_slice(&self) -> &[(KeyId, Holder)] {
        &self.entries[..usize::from(self.len)]
    }

    #[inline]
    fn position(&self, id: KeyId) -> Option<usize> {
        let len = usize::from(self.len);
        let mut i = 0;
        while i < len {
            if self.entries[i].0 == id {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    #[inline]
    const fn is_full(&self) -> bool {
        self.len as usize == KEYS_HELD
    }

    /// Remove the entry at `i`, keeping the others' order.
    #[inline]
    fn remove(&mut self, i: usize) {
        let last = usize::from(self.len) - 1;
        debug_assert!(i <= last, "removing entry {i} of {}", last + 1);
        if i < last {
            self.entries.copy_within(i + 1..=last, i);
        }
        self.len = last as u8;
    }

    /// Evict one entry when full in priority order: oldest `Blurred`,
    /// oldest `Nobody`, oldest non-hotkey `Node`, else oldest hotkey `Node`.
    /// Returns the evicted `NodeId` when a `Node` entry was evicted so the
    /// caller can send `Event::Cancel` immediately.
    fn evict_one(&mut self, hotkey: Option<NodeId>) -> Option<(NodeId, KeyId)> {
        debug_assert!(self.is_full(), "evict_one called on non-full HeldKeys");
        let slice = self.as_slice();
        let idx = slice
            .iter()
            .position(|&(_, h)| matches!(h, Holder::Blurred))
            .or_else(|| slice.iter().position(|&(_, h)| matches!(h, Holder::Nobody)))
            .or_else(|| {
                slice
                    .iter()
                    .position(|&(_, h)| matches!(h, Holder::Node(n) if Some(n) != hotkey))
            })
            .unwrap_or(0);
        let evicted = match slice[idx] {
            (id, Holder::Node(n)) => Some((n, id)),
            (_, Holder::Nobody | Holder::Blurred) => None,
        };
        self.remove(idx);
        evicted
    }

    /// Push `entry` as the newest; caller ensures `!self.is_full()`.
    fn push_unchecked(&mut self, entry: (KeyId, Holder)) {
        debug_assert!(!self.is_full(), "push_unchecked called on full HeldKeys");
        self.entries[usize::from(self.len)] = entry;
        self.len += 1;
    }

    /// On window blur: drop `Nobody` entries and mark remaining `Node`
    /// entries as `Blurred` so their repeats and release are swallowed.
    fn blur_entries(&mut self) {
        let mut write = 0;
        let len = usize::from(self.len);
        for read in 0..len {
            let (id, holder) = self.entries[read];
            if !matches!(holder, Holder::Nobody) {
                self.entries[write] = (id, Holder::Blurred);
                write += 1;
            }
        }
        self.len = write as u8;
    }

    /// Physically held keys (`Node` and `Nobody` entries with a `KeyCode`).
    fn keys_down(&self) -> KeysDown {
        let mut out = KeysDown::default();
        for &(id, holder) in self.as_slice() {
            if !matches!(holder, Holder::Blurred)
                && let KeyId::Code(code) = id
            {
                out.push(code);
            }
        }
        out
    }

    fn cutoff(&self) -> Option<Instant> {
        match (self.last_key_up, self.last_menu_or_cmd) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    #[cold]
    #[inline(never)]
    fn recompute_fresh(&mut self) {
        self.fresh = self.mods.fresh(self.cutoff());
    }

    fn update_mods(&mut self, modifiers: Modifiers, at: Instant) {
        self.mods.update(modifiers, at);
        self.recompute_fresh();
    }

    const fn clear_mods(&mut self) {
        self.mods.clear();
        self.fresh = Modifiers::NONE;
    }

    #[inline]
    fn note_key_up(&mut self, at: Instant) {
        self.last_key_up = Some(at);
        if !self.mods.held.is_empty() {
            self.recompute_fresh();
        }
    }

    #[inline]
    fn note_menu_or_cmd(&mut self, at: Instant) {
        self.last_menu_or_cmd = Some(self.last_menu_or_cmd.map_or(at, |prev| prev.max(at)));
        if !self.mods.held.is_empty() {
            self.recompute_fresh();
        }
    }

    #[inline]
    const fn has_any_deadline(&self) -> bool {
        self.node_deadlines_len != 0
    }

    fn node_deadline_position(&self, node: NodeId) -> Option<usize> {
        let len = usize::from(self.node_deadlines_len);
        (0..len).find(|&i| self.node_deadlines[i].is_some_and(|(n, _)| n == node))
    }

    fn remove_node_deadline(&mut self, i: usize) {
        let len = usize::from(self.node_deadlines_len);
        debug_assert!(i < len, "removing node deadline {i} of {len}");
        let last = len - 1;
        if i < last {
            self.node_deadlines.copy_within(i + 1..=last, i);
        }
        self.node_deadlines[last] = None;
        self.node_deadlines_len = last as u8;
    }

    /// Free the unmounted nodes' entries, keeping the others' order.
    fn prune_dead_deadlines(&mut self, table: &NodeTable) {
        let len = usize::from(self.node_deadlines_len);
        let mut write = 0;
        for read in 0..len {
            let entry = self.node_deadlines[read].expect("occupied node deadline");
            if table.contains(entry.0) {
                self.node_deadlines[write] = Some(entry);
                write += 1;
            }
        }
        for slot in &mut self.node_deadlines[write..len] {
            *slot = None;
        }
        self.node_deadlines_len = write as u8;
    }

    /// `node`'s deadline at `at`, replacing its earlier one; `None`
    /// cancels. False when the table is full of mounted nodes' deadlines
    /// (counted), never for a cancel.
    fn arm_node_deadline(&mut self, node: NodeId, at: Option<Instant>, table: &NodeTable) -> bool {
        match (at, self.node_deadline_position(node)) {
            (None, Some(i)) => {
                self.remove_node_deadline(i);
                true
            }
            (None, None) => true,
            (Some(at), Some(i)) => {
                self.node_deadlines[i] = Some((node, at));
                true
            }
            (Some(at), None) => {
                if usize::from(self.node_deadlines_len) == NODE_DEADLINES {
                    self.prune_dead_deadlines(table);
                }
                let len = usize::from(self.node_deadlines_len);
                if len == NODE_DEADLINES {
                    self.node_deadlines_full = self.node_deadlines_full.saturating_add(1);
                    return false;
                }
                self.node_deadlines[len] = Some((node, at));
                self.node_deadlines_len = (len + 1) as u8;
                true
            }
        }
    }

    /// The earliest mounted node's deadline.
    fn earliest_deadline(&self, table: &NodeTable) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for &(node, at) in self.node_deadlines[..usize::from(self.node_deadlines_len)]
            .iter()
            .flatten()
        {
            if table.contains(node) {
                earliest = Some(earliest.map_or(at, |e| e.min(at)));
            }
        }
        earliest
    }
}

/// How far a press moves, in points, before it is a drag.
const SLOP: f32 = 4.0;
/// The longest gap from a click's up to the next down that counts on.
const CLICK_GAP: Duration = Duration::from_millis(500);
/// How long a press is held for a long press.
const LONG_PRESS: Duration = Duration::from_millis(500);

/// Whether `b` lies past the slop from `a`.
fn past_slop(a: Point, b: Point) -> bool {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    dx * dx + dy * dy > SLOP * SLOP
}

/// The earliest due deadline ([`Phases::earliest_due`]).
#[derive(Debug, Clone, Copy)]
enum DueDeadline {
    /// The press's long press.
    LongPress(Instant),
    /// A node's deadline: its index in the table, the node, the instant.
    Node(usize, NodeId, Instant),
}

impl DueDeadline {
    const fn at(self) -> Instant {
        match self {
            Self::LongPress(at) | Self::Node(_, _, at) => at,
        }
    }
}

/// The press a click, a drag or a long press may come of: its first
/// button's.
#[derive(Debug, Clone, Copy)]
struct Gesture {
    button: Button,
    target: NodeId,
    /// Where it went down, in the window.
    at: Point,
    /// Its click count, should it be a click.
    count: u32,
    /// The long press's deadline, while it is armed.
    long_at: Option<Instant>,
    /// It moved past the slop: no click, no long press.
    dragging: bool,
    /// The long press fired: no click.
    longed: bool,
}

/// Where a phased scroll goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Latch {
    /// No sequence: the next phased wheel that does not end one begins
    /// one, by a hit test or at the captor; an end reaches no node.
    #[default]
    Open,
    /// A sequence began over this node, and none of its wheels has moved
    /// yet: they go up from it until the first that moves picks the node;
    /// to it `alone` when the sequence began under its capture.
    Begun {
        /// The node it began over, or the captor it began under.
        node: NodeId,
        /// It began under the node's capture: its wheels go to the node
        /// alone, after the capture too, never to its ancestors.
        alone: bool,
    },
    /// The sequence keeps to this node, which took its first moving wheel
    /// (or, with none that did, the innermost scroller on its axis that it
    /// reached).
    To(NodeId),
    /// The sequence lost its node, or no node took it: the rest of it goes
    /// nowhere.
    Dropped,
}

/// Where a wheel of a sequence with no node yet goes.
#[derive(Debug, Clone, Copy)]
enum Reach {
    /// Up from the node the sequence began over.
    Up(NodeId),
    /// To the captor the sequence began under, alone.
    Alone(NodeId),
    /// To the captor, or by a hit test.
    Hit,
}

/// The last click: the one the next click's count follows.
#[derive(Debug, Clone, Copy)]
struct LastClick {
    target: NodeId,
    button: Button,
    /// Where its press went down, in the window.
    at: Point,
    /// The OS's stamp of its up.
    up: Instant,
    count: u32,
}

/// A node on the hover chain, and its origin in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hop {
    node: NodeId,
    origin: Point,
}

/// The reveal's cold side, in the window's [`super::overlay::Overlay`]
/// (F-925): an [`EventCx::reveal`] not yet walked, a key's focus that waits
/// for its first layout, and the path a walk from a node other than the
/// focus reads.
#[derive(Debug, Default)]
pub(super) struct Reveals {
    /// The node that asked, and the rect in its coordinates.
    ask: Option<(NodeId, Point, Size)>,
    /// A key moved the focus to a node with no layout yet: it is revealed
    /// at the re-test that gives it one.
    focus: bool,
    /// The asking node's ancestors, nearest first, with their origins.
    path: Vec<Hop>,
}

/// Packed pass + optional physical key code for coordinate-free key/command
/// deliveries, keeping [`Phases::deliver_key`] inside register arguments.
#[derive(Debug, Clone, Copy)]
struct KeyPass {
    pass: Pass,
    key_code: Option<KeyCode>,
}

/// A node on the scan's path, its origin in the window, the translated origin
/// for its children (`origin + child_offset`), and where it stands in its
/// children (the scan's or the index's cursor).
#[derive(Debug, Clone, Copy)]
struct Level {
    node: NodeId,
    origin: Point,
    children_origin: Point,
    cursor: Cursor,
}

/// What a handler asked of the pointer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Ask {
    #[default]
    Nothing,
    Capture,
    Release,
}

/// What a pointer event's delivery came to.
#[derive(Debug, Clone, Copy, Default)]
struct Outcome {
    /// The hit target, or the captor.
    target: Option<NodeId>,
    /// The node that handled it.
    by: Option<NodeId>,
    /// The last node that asked to capture.
    capture: Option<NodeId>,
    /// The captor asked to release.
    release: bool,
}

/// A focus ask waiting to land.
#[derive(Clone, Copy, Debug)]
enum Asked {
    /// None waits.
    No,
    /// The focus to this node, if it is `FOCUSABLE` when the ask lands,
    /// by this cause.
    To(NodeId, FocusCause),
    /// No node focused.
    Clear,
    /// A closed pop-up's focus, or a woken page's, back to this node,
    /// unless the focus moves before it lands (a press focused a field outside), which drops it
    /// ([`Phases::restore_focus`]). Kept to a node, so `Phases` keeps its
    /// size.
    Restore(NodeId),
    /// A fading pop-up's focus to none ([`Phases::retire_root`]): the
    /// weakest ask, which any other replaces. It moves nothing itself:
    /// once taken, as after any ask, a focus still in a fading pop-up goes
    /// to none ([`Phases::take_asked`]), so one a press moved outside
    /// stays.
    Retire,
}

impl Asked {
    /// Whether an ask waits.
    const fn waits(self) -> bool {
        !matches!(self, Self::No)
    }
}

/// Bit flags packed into [`InputState::flags`] so adding small per-window
/// booleans never grows `size_of::<Phases>()`.
const INPUT_BEEP: u8 = 1 << 0;
const INPUT_COPIED: u8 = 1 << 1;
const INPUT_FOCUS_ORIGINS_STALE: u8 = 1 << 2;
const INPUT_FOCUS_TAKES_TEXT: u8 = 1 << 3;
/// A node holds a deadline ([`HeldKeys::node_deadlines`]): kept inline so
/// an idle window reads no box.
const INPUT_HAS_DEADLINES: u8 = 1 << 4;
/// Full Keyboard Access is off ([`Phases::set_full_keyboard_access`]).
const INPUT_NO_TAB_CONTROLS: u8 = 1 << 5;
/// A press on a scroll bar's track jumps there
/// ([`Phases::set_scroll_track_jumps`]).
const INPUT_TRACK_JUMPS: u8 = 1 << 6;

/// The hover re-test after a frame is delivering its `Leave` and `Enter`
/// ([`EventCx::hover_by_move`]): set from its first check that can end a
/// capture (whose end re-tests the hover) to its hover call, around the
/// pop-up exits it retires, and around the pop-up work a dispatch takes on
/// before its first input.
const INPUT_REHOVER: u8 = 1 << 7;

/// Every input flag. Each takes its own bit: a new flag joins this list,
/// and a test checks that no two share one (two constants on two lines
/// can name one bit with nothing to show it).
#[cfg(test)]
pub(super) const INPUT_FLAGS: [u8; 8] = [
    INPUT_BEEP,
    INPUT_COPIED,
    INPUT_FOCUS_ORIGINS_STALE,
    INPUT_FOCUS_TAKES_TEXT,
    INPUT_HAS_DEADLINES,
    INPUT_NO_TAB_CONTROLS,
    INPUT_TRACK_JUMPS,
    INPUT_REHOVER,
];

/// What a dispatch folds of each input ([`activity`]): the user was
/// active ([`Input::is_user_activity`]).
const ACTIVE: u8 = 1;
/// A press, a key's press, a menu's command or a press the menu took, or
/// the text system's input: [`LastInput::press`]. (A wheel's time and a
/// blur's are written as they are handled: [`Phases::wheel_noted`],
/// [`Phases::blur_input`].)
const PRESSED: u8 = 1 << 1;

/// What `input` tells of the user, as [`ACTIVE`] and [`PRESSED`]: a
/// dispatch folds it over its inputs, one `or` each, and acts once after
/// them.
const fn activity(input: &Input) -> u8 {
    match *input {
        Input::Down { .. }
        | Input::Key { pressed: true, .. }
        | Input::Command { .. }
        | Input::MenuTook { .. } => ACTIVE | PRESSED,
        Input::Text { input, .. } => {
            if matches!(input, TextInput::Unmark) {
                0
            } else {
                ACTIVE | PRESSED
            }
        }
        Input::Move { .. }
        | Input::Wheel { .. }
        | Input::Up { .. }
        | Input::Key { pressed: false, .. }
        | Input::Modifiers { .. } => ACTIVE,
        Input::Leave { .. } | Input::Cancel { .. } | Input::Blur { .. } => 0,
    }
}

/// The pointer's state between dispatches.
#[derive(Debug)]
pub(super) struct InputState {
    /// Its last position, while it is in the window.
    pointer: Option<Point>,
    /// The hover chain, root first.
    hover: Vec<Hop>,
    /// The chain a hit test found: the next hover chain.
    next: Vec<Hop>,
    /// A `POINTER` node with `CURSOR` is on the hover chain, as of the hit
    /// test that found it.
    asks: bool,
    /// The same for the next hover chain.
    next_asks: bool,
    /// The scan's path.
    levels: Vec<Level>,
    /// The indexed levels' boxes still to test.
    stack: Vec<u32>,
    captor: Option<NodeId>,
    /// The buttons held, by [`crate::input::Button`]'s bits.
    buttons: u8,
    /// The buttons whose next up is swallowed: held through a cancel.
    swallow: u8,
    /// The first down's target, while a button is held; the captor that
    /// takes the pointer from another, from then on.
    press: Option<NodeId>,
    /// The node that handled that down.
    pressed_by: Option<NodeId>,
    /// The frame the chain was last kept against ([`Phases::rehover`]).
    kept: u32,
    /// The tree's restructure count at that keep.
    restructures: u64,
    /// The tree's child-offset epoch at that keep.
    offset_epoch: u64,
    /// The frame count's low byte when a program's ask put the focus on a
    /// hidden node: the re-tests before the next frame see the same byte
    /// and leave it there. A byte, so `Phases` keeps its size: the re-test
    /// after the next frame judges it, long before the byte comes round.
    trusted: Option<u8>,
    /// The focused node, then its ancestors up to its root, each at its
    /// origin in the window: filled when the focus moves, walked in place
    /// on key events (origins refreshed lazily when layout moves or child
    /// offsets change), and kept for the fallback when the focused node
    /// unmounts.
    focus_path: Vec<Hop>,
    /// The focus asked for, the last ask winning. A handler's ask
    /// ([`EventCx::focus`], or its lease's) is taken at its input's end; a
    /// lease's from outside any handler ([`super::Lease::focus`]), before
    /// the next input.
    asked: Asked,
    /// A first down, a focus ask (a handler's or a lease's) or a node's
    /// deadline, since the last dispatch's end that ran with it set; it
    /// stays set while a press or a deadline lasts. The deadlines and the
    /// focus asked are checked only while it is set, so it is set whenever
    /// any exists (see [`Phases::settled`]).
    armed: bool,
    /// The press in progress, for its gestures.
    gesture: Option<Gesture>,
    last_click: Option<LastClick>,
    /// The nodes that handled the long press and the drag's start: a
    /// cancel reaches them too.
    long_by: Option<NodeId>,
    drag_by: Option<NodeId>,
    /// The keys held ([`HeldKeys`]), boxed: only a key or a blur reads
    /// them.
    keys: Box<HeldKeys>,
    /// A gesture's target and its ancestors, each at its origin.
    path: Vec<Hop>,
    latch: Latch,
    /// Where the last wheel went, in the window.
    wheel_at: Point,
    /// The cursor last answered ([`Phases::take_cursor`]).
    cursor: CursorIcon,
    /// It changed since the last take.
    cursor_owed: bool,
    /// The last input that tells the modality was a key press (not a
    /// modifier or lock key alone); a button press clears it. A `Program`
    /// focus is visible by it, and a pop-up's first focus is a key's move
    /// by it (F-925).
    pub(super) key_modality: bool,
    /// Timestamp of the last non-synthetic user activity seen by
    /// [`Phases::dispatch`] or [`Phases::note_user_input`], kept inline so
    /// dispatch never touches `Box<AnimTable>` when no ambient loops exist.
    pub(super) last_user_activity: Option<Instant>,
    /// Text inputs dropped at a focus that takes no text.
    text_dropped: u64,
    /// Packed booleans (`INPUT_BEEP`, `INPUT_COPIED`,
    /// `INPUT_FOCUS_ORIGINS_STALE`, `INPUT_FOCUS_TAKES_TEXT`,
    /// `INPUT_HAS_DEADLINES`, `INPUT_NO_TAB_CONTROLS`, `INPUT_TRACK_JUMPS`,
    /// `INPUT_REHOVER`). All eight bits are taken: the next input flag
    /// widens this to a `u16`.
    flags: u8,
    /// The focused node when it takes text, as last seen: inline, since
    /// each delivered event compares it and each Place, Paint and Props
    /// pass loads it.
    ime_owner: Option<NodeId>,
    /// The text inputs' sequence and the owner's answer, boxed: only text
    /// input and the owner's asks read them.
    ime: Box<ImeState>,
    #[cfg(feature = "mutants")]
    mutant: Option<PopupMutant>,
}

impl InputState {
    /// Whether Tab reaches every control
    /// ([`Phases::set_full_keyboard_access`]).
    pub(super) const fn tab_controls(&self) -> bool {
        self.flags & INPUT_NO_TAB_CONTROLS == 0
    }

    pub(super) const fn set_tab_controls(&mut self, on: bool) {
        if on {
            self.flags &= !INPUT_NO_TAB_CONTROLS;
        } else {
            self.flags |= INPUT_NO_TAB_CONTROLS;
        }
    }

    /// Whether a press on a scroll bar's track jumps there
    /// ([`Phases::set_scroll_track_jumps`]).
    pub(super) const fn track_jumps(&self) -> bool {
        self.flags & INPUT_TRACK_JUMPS != 0
    }

    pub(super) const fn set_track_jumps(&mut self, on: bool) {
        if on {
            self.flags |= INPUT_TRACK_JUMPS;
        } else {
            self.flags &= !INPUT_TRACK_JUMPS;
        }
    }

    pub(super) fn new() -> Self {
        Self {
            pointer: None,
            hover: Vec::with_capacity(DEPTH),
            next: Vec::with_capacity(DEPTH),
            asks: false,
            next_asks: false,
            levels: Vec::with_capacity(DEPTH),
            stack: Vec::with_capacity(STACK),
            captor: None,
            buttons: 0,
            swallow: 0,
            press: None,
            pressed_by: None,
            kept: 0,
            restructures: 0,
            offset_epoch: 0,
            trusted: None,
            focus_path: Vec::with_capacity(DEPTH),
            asked: Asked::No,
            armed: false,
            gesture: None,
            last_click: None,
            long_by: None,
            drag_by: None,
            keys: Box::new(HeldKeys::new()),
            path: Vec::with_capacity(DEPTH),
            latch: Latch::Open,
            wheel_at: Point::ZERO,
            cursor: CursorIcon::Default,
            cursor_owed: false,
            key_modality: false,
            last_user_activity: None,
            text_dropped: 0,
            flags: 0,
            ime_owner: None,
            ime: Box::new(ImeState::new()),
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }
}

/// The clipboard and the beep: what a node asks of the host that has no
/// answer to wait for.
impl Lease<'_> {
    /// Put `text` on the clipboard, as the Edit menu's Cut and Copy do: the
    /// host writes it to the pasteboard on its own thread, after this
    /// dispatch or frame, so nothing here waits on the pasteboard. The last
    /// write before the host takes it wins. Each write moves the window's
    /// count of them ([`Phases::clipboard_writes`]), and the window keeps
    /// the text until a Paste that saw it, or the next write, so a Paste
    /// the host read before this write reached it pastes this text
    /// ([`crate::input::Event::Command`]). It copies `text` once (one
    /// allocation), and frees the text the last write kept.
    pub fn write_clipboard(&mut self, text: &str) {
        let ime = &mut self.phases.input.ime;
        ime.clipboard_writes = ime.clipboard_writes.wrapping_add(1);
        ime.clipboard = Some(Arc::from(text));
        self.phases.input.flags |= INPUT_COPIED;
    }

    /// Ask the host for the system beep: what the user asked cannot be
    /// done (a Copy with nothing selected). Beeps asked, and commands no
    /// node handled, between two of the host's takes sound once
    /// ([`Phases::take_beep`]).
    pub const fn beep(&mut self) {
        self.phases.input.flags |= INPUT_BEEP;
    }

    /// The user's last input of the kinds a tooltip waits out: when a
    /// press, a key or a menu's command last came, when a wheel last came,
    /// when the window last lost key, and whether a pointer button is held
    /// now. A move, a release and a modifier alone are none of them.
    ///
    /// Each time is the clock sample ([`EventCx::now`]) of the dispatch
    /// that delivered the input. A wheel's and a blur's are written as the
    /// input is handled, before its handlers run: the handlers of a later
    /// input of the same dispatch see them, and so does a deadline the
    /// dispatch fires before that later input. (The queue hands a span's
    /// move on before its wheel sum, so for a wheel a later input is one
    /// past a barrier: a key, a button, a modifier.) A press's is written
    /// after the dispatch's inputs and before the deadlines due at its end:
    /// those read the new time, the inputs' handlers the time before. So
    /// does a deadline that fires before a later input of the same
    /// dispatch: a tip whose delay ends between a key and a move delivered
    /// together shows though the key came first (both within one
    /// dispatch). An `Enter` and a press or a blur of one dispatch carry
    /// the same sample: compare with `>=` to see one since an `Enter`.
    /// The times are kept in the window's cold side, so a window
    /// records them only once it has it (a window value set, a pop-up
    /// declared, a state owned or a call asked); a tooltip host sets its
    /// value from its first Build, so it sees every press after that.
    /// `None` before the first.
    #[must_use]
    pub fn last_input(&self) -> LastInput {
        let (press, wheel, blur) = self
            .phases
            .tree
            .overlay
            .as_deref()
            .map_or((None, None, None), |overlay| {
                (overlay.pressed, overlay.wheeled, overlay.blurred)
            });
        LastInput {
            press,
            wheel,
            blur,
            // A button held through a cancel still is.
            button_down: (self.phases.input.buttons | self.phases.input.swallow) != 0,
        }
    }
}

/// The user's last input of the kinds a tooltip waits out
/// ([`Lease::last_input`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LastInput {
    /// When a pointer press, a key's press, a menu's command (a click in
    /// the menu bar or its shortcut) or the text system's input last came.
    pub press: Option<Instant>,
    /// When a wheel or a trackpad's scroll last came, momentum included.
    pub wheel: Option<Instant>,
    /// When the window last lost key ([`Input::Blur`], whatever took it).
    /// A blur is no user activity: an ambient animation's idle clock does
    /// not restart at it.
    pub blur: Option<Instant>,
    /// Whether a pointer button is held now.
    pub button_down: bool,
}

/// A handler's context ([`super::Body::event`]): the window, as a lease,
/// the node's props, and the pointer's verbs.
pub struct EventCx<'a> {
    lease: Lease<'a>,
    /// A reconcile's child's props ([`Self::props`]).
    props: Option<&'a dyn Any>,
    node: NodeId,
    origin: Point,
    size: Size,
    stamp: Stamp,
    now: Instant,
    down: bool,
    ask: Ask,
    /// A focus event's handler: [`Self::focus`] does nothing.
    moving_focus: bool,
    focus: bool,
    /// Routing pass that delivered this event.
    pass: Pass,
    /// Physical key code for [`Event::Key`], when known.
    key_code: Option<KeyCode>,
}

impl<'a> EventCx<'a> {
    /// The node this call runs for.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }

    /// Its size in the last frame's layout.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Its origin in the window, in the last frame's layout.
    #[must_use]
    pub const fn origin(&self) -> Point {
        self.origin
    }

    /// The input's stamps.
    #[must_use]
    pub const fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// The dispatch's clock sample: the frame's.
    #[must_use]
    pub const fn now(&self) -> Instant {
        self.now
    }

    /// Which routing pass delivered this event. A key or a command reads
    /// its pass; an event a key holder hears directly (a held key's repeat
    /// or release, a key's [`Event::Cancel`]) and a node's own
    /// [`Event::Deadline`] read [`Pass::Direct`]; any
    /// other event (the pointer's, the focus's, the pointer's cancel, text)
    /// reads [`Pass::Route`].
    #[must_use]
    pub const fn pass(&self) -> Pass {
        self.pass
    }

    /// For an [`Event::Enter`] or an [`Event::Leave`]: true when a
    /// dispatch's input brought it (a move, a press, a release, a key or a
    /// blur that ended a capture), false when the hover re-test after a
    /// frame did. That re-test follows a frame that moved, resized, hid or
    /// restructured what lies under a resting pointer (a scroll under it,
    /// [`Phases::rehover`]). A capture it ends gives its hover back as the
    /// re-test's: its captor unmounted or hidden, or in a pop-up whose exit
    /// it retired. So does one that a pop-up's dismissal owed by a frame
    /// ends before a dispatch's first input. A tooltip starts its delay for
    /// a true one and waits out a false one.
    ///
    /// A gone node's `Leave` (a hovered node that unmounted, heard at the
    /// next check) reads the check that delivers it: true at a check
    /// inside a dispatch, false at the re-test after a frame, the same
    /// unmount either way.
    ///
    /// Read it for those two events only: another event the re-test
    /// delivers (a press's `Cancel`, a focus that falls back) reads false
    /// as well.
    #[must_use]
    pub const fn hover_by_move(&self) -> bool {
        self.lease.phases.input.flags & INPUT_REHOVER == 0
    }

    /// Whether at least one [`NodeFlags::MODAL`] root is currently mounted,
    /// a closing one too (the keys and the undo route pass a closing one
    /// over). A host whose clock must not run under a modal pop-up asks
    /// [`Lease::hear_after_modal`] and acts on its answer, not on this:
    /// this counts a `MODAL` root mounted outside the pop-ups too.
    #[must_use]
    pub const fn modal(&self) -> bool {
        self.lease.phases.tree.table.has_modal()
    }

    /// The physical key code (USB HID page `0x07`) for an [`Event::Key`],
    /// and for the [`Event::Cancel`] of a press evicted from the held keys;
    /// `None` when unknown, for a blur's cancel and for other events.
    #[must_use]
    pub const fn key_code(&self) -> Option<KeyCode> {
        self.key_code
    }

    /// Whether the currently focused node types plain keys: it carries
    /// [`NodeFlags::TEXT_ENTRY`] or [`NodeFlags::TEXT_INPUT`].
    #[must_use]
    pub const fn focus_takes_text(&self) -> bool {
        self.lease.phases.input.flags & INPUT_FOCUS_TAKES_TEXT != 0
    }

    /// Whether a primary press on a scroll bar's track jumps there rather
    /// than paging toward it ([`Phases::set_scroll_track_jumps`]): a scroll
    /// grip then pages with Option, where it otherwise jumps with Option.
    #[must_use]
    pub const fn scroll_track_jumps(&self) -> bool {
        self.lease.phases.input.track_jumps()
    }

    /// Physical non-modifier keys currently held down (both handled and
    /// unhandled; excludes modifiers and keys cancelled by window blur).
    #[must_use]
    pub fn keys_down(&self) -> KeysDown {
        self.lease.phases.input.keys.keys_down()
    }

    /// `Stamp::os` of the last non-modifier key release the window received
    /// (matched or orphan; unaffected by modifier key-ups, commands, or
    /// menu-taken chords).
    #[must_use]
    pub const fn last_key_up(&self) -> Option<Instant> {
        self.lease.phases.input.keys.last_key_up
    }

    /// Held modifiers whose press timestamp is strictly after the latest of
    /// [`Self::last_key_up`], the last [`Input::Command`], and the last
    /// [`Input::MenuTook`].
    #[must_use]
    pub const fn fresh_modifiers(&self) -> Modifiers {
        self.lease.phases.input.keys.fresh
    }

    /// The modifiers held, as the host last told ([`Input::Modifiers`]):
    /// what a node that takes the focus finds already held (a menu opened
    /// by a Control-click finds Control).
    #[must_use]
    pub const fn held_modifiers(&self) -> Modifiers {
        self.lease.phases.input.keys.mods.held
    }

    /// The node's props: what its parent's reconcile bound it to
    /// ([`super::Kids::child`]), or `None` when a reconcile did not make
    /// the node. The read is untracked, since input runs in no lane: a
    /// rebind re-runs nothing for it.
    ///
    /// They are the props of the last Build. A dispatch delivers its whole
    /// batch of inputs with no Build between them, so a later input in the
    /// batch sees the props from before an earlier one's writes: a second
    /// click in one batch still sees a button enabled that the first
    /// click's write disabled. A one-shot action checks the state it
    /// writes, not the props alone.
    ///
    /// The reference has the context's lifetime, not this call's, so a
    /// handler can read its props and then write through
    /// [`Self::update`].
    ///
    /// # Panics
    ///
    /// In a debug build, when the node has props and they are not a `P`
    /// (a release build returns `None`), as [`super::Rd::props`] panics:
    /// a handler that names the wrong type would otherwise never fire.
    #[must_use]
    pub fn props<P: 'static>(&self) -> Option<&'a P> {
        let props = self.props?;
        let typed = props.downcast_ref();
        debug_assert!(
            typed.is_some(),
            "the handler of {:?} read its props as {}, which they are not",
            self.node,
            std::any::type_name::<P>()
        );
        typed
    }

    /// Run `handler` with this context and `props`, a reconcile's child's
    /// ([`Self::props`]); what it asks (the pointer, the focus) comes back
    /// to this context.
    pub(super) fn with_props<R>(
        &mut self,
        props: &dyn Any,
        handler: impl FnOnce(&mut EventCx<'_>) -> R,
    ) -> R {
        let mut cx = EventCx {
            lease: Lease {
                phases: &mut *self.lease.phases,
            },
            props: Some(props),
            node: self.node,
            origin: self.origin,
            size: self.size,
            stamp: self.stamp,
            now: self.now,
            down: self.down,
            ask: self.ask,
            moving_focus: self.moving_focus,
            focus: self.focus,
            pass: self.pass,
            key_code: self.key_code,
        };
        let out = handler(&mut cx);
        // Every field named: one a handler can change comes back, and a
        // new field must say whether it does.
        let EventCx {
            lease: _,
            props: _,
            node: _,
            origin: _,
            size: _,
            stamp: _,
            now: _,
            down: _,
            ask,
            moving_focus: _,
            focus,
            pass: _,
            key_code: _,
        } = cx;
        self.ask = ask;
        self.focus = focus;
        out
    }

    /// Write state `id` now, as [`Lease::update`] does: its locals' edits
    /// mark their readers for this frame.
    pub fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        self.lease.update(id, write)
    }

    /// The window, to edit as a lease. This node's own body is out while
    /// its handler runs, so the lease finds no body at its id.
    pub const fn lease(&mut self) -> &mut Lease<'a> {
        &mut self.lease
    }

    /// Take the pointer: its moves and ups come to this node, in its own
    /// coordinates, until the last button is up, [`Self::release`], or the
    /// node unmounts. Only the handler of a down, a drag's start or a long
    /// press takes it; elsewhere it does nothing. A node with
    /// [`NodeFlags::KEYS`] hears each key first while it holds it, before
    /// the focus (so a drag can take Esc).
    ///
    /// Taking it ends a phased scroll in progress, this node's own too:
    /// the node that scroll reached hears a zero-delta
    /// [`WheelPhase::Cancelled`](crate::input::WheelPhase::Cancelled), and
    /// the rest of that sequence reaches no node. A captor that captures
    /// again ends nothing. If the cancel's handlers unmount this node, it
    /// takes nothing.
    ///
    /// Taking it from another captor sends that one [`Event::Cancel`],
    /// since its up comes here now.
    pub const fn capture(&mut self) {
        if self.down {
            self.ask = Ask::Capture;
        }
    }

    /// Give the pointer back, when this node holds it: in a handler for a
    /// move, a button, a wheel, or a key the captor gets. A gesture's
    /// handler (a drag's start, a long press, a click) cannot, nor a key
    /// handler on a node that does not hold the capture.
    pub const fn release(&mut self) {
        self.ask = Ask::Release;
    }

    /// Take the key focus for this node once this input is delivered:
    /// [`Event::FocusLost`] goes to the node that had it, then
    /// [`Event::FocusGained`] to this one. Only a
    /// [`NodeFlags::FOCUSABLE`] node takes it, and a hidden one only on
    /// trust, while a frame is wanted (see the module doc); a focus event's
    /// handler cannot, nor through its lease (so two nodes cannot pass it
    /// back and forth). It wins over a [`Lease::focus`] in the same handler. The
    /// focus takes this input's cause ([`Event::FocusGained`]).
    pub const fn focus(&mut self) {
        if !self.moving_focus {
            self.focus = true;
        }
    }

    /// Ask the scrolls around this node to show the rect at `at`, `size`
    /// big, in this node's coordinates: [`Event::Reveal`] goes to its
    /// ancestors that scroll ([`NodeFlags::SCROLLS_X`],
    /// [`NodeFlags::SCROLLS_Y`]), nearest first, until one answers
    /// [`Handled::Yes`] with nothing handed on. It lands at the end of the
    /// dispatch or re-test whose handler asked, on the last frame's layout,
    /// and a later ask replaces it. Asked in a `FocusGained` that a key's
    /// move delivered, it is the rect that move reveals, in place of the
    /// whole node. From a `Reveal` handler it hands the rect on, as the
    /// moved content now holds it: the walk goes on from this node's parent
    /// with it. A key's focus move asks it for the new focus by itself.
    pub fn reveal(&mut self, at: Point, size: Size) {
        let node = self.node;
        self.lease
            .phases
            .tree
            .overlay
            .get_or_insert_with(Box::default)
            .reveal
            .ask = Some((node, at, size));
    }

    /// Ask for [`Event::Deadline`] at `at`, to this node alone, once,
    /// replacing this node's earlier ask; `None` cancels. It fires in time
    /// order among the input: before an input stamped after it, or at the
    /// first dispatch whose `now` reaches it ([`Phases::next_deadline`]
    /// asks the window for that dispatch). A time already past fires in
    /// time order too, in this dispatch. It is cleared when the node
    /// unmounts. It never fires while the window is covered, input or no
    /// input: one that passed then fires at the first dispatch after the
    /// window shows ([`Self::covered_epoch`]).
    ///
    /// A repeat (a held key's, a held button's) re-arms from its handler.
    /// Re-armed from the instant that fired, it catches up on beats a
    /// stalled thread missed, up to the bound on one dispatch's fires
    /// ([`Phases::deadline_fires_capped`]), after which an input may come
    /// before the rest; re-armed from [`Self::now`], it skips them.
    ///
    /// The window holds eight; an ask that finds them all held by mounted
    /// nodes is refused (`false`, counted by [`Phases::deadlines_full`]):
    /// the node then holds none, and may ask again later or act at once (a
    /// tooltip shows without its delay). A node that holds one is never
    /// refused (its new ask takes its slot), nor is a cancel.
    #[must_use = "a refused deadline never fires: act now or ask again"]
    pub fn arm_deadline(&mut self, at: Option<Instant>) -> bool {
        self.lease.phases.arm_node_deadline(self.node, at)
    }

    /// The window's covers and shows, counted ([`Phases::covered_epoch`]):
    /// a node that keeps it when it arms a deadline can tell, when the
    /// deadline fires, whether the window was covered at any time since,
    /// an arm made under the cover included (a toast then lives afresh
    /// rather than vanish as the window shows).
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.lease.phases.covered_epoch()
    }

    /// Whether the window is covered now ([`Phases::is_occluded`]): a
    /// clock whose end comes while nothing shows waits for the show (a
    /// toast ends no life unseen). [`Self::covered_epoch`] tells whether a
    /// cover came since a moment; this tells whether one holds now.
    #[must_use]
    pub const fn covered(&self) -> bool {
        self.lease.phases.is_occluded()
    }
}

/// What the cursor query reads ([`super::Body::cursor`]): the node's size,
/// the pointer in its own coordinates, and its props.
#[derive(Clone, Copy)]
pub struct CursorCx<'a> {
    size: Size,
    local: Point,
    props: Option<&'a dyn Any>,
    /// The node asked, for a wrong-type read's message; `None` in a
    /// widget's own test ([`Self::new`]).
    node: Option<NodeId>,
}

impl<'a> CursorCx<'a> {
    /// A query of a node `size` big, with the pointer at `local` in its
    /// own coordinates, and no props: what the core passes a node no
    /// reconcile made. Public so a widget's tests can call its
    /// [`super::Body::cursor`] directly.
    #[must_use]
    pub const fn new(size: Size, local: Point) -> Self {
        Self {
            size,
            local,
            props: None,
            node: None,
        }
    }

    /// The core's query of `node`.
    const fn of(node: NodeId, size: Size, local: Point) -> Self {
        Self {
            size,
            local,
            props: None,
            node: Some(node),
        }
    }

    /// This query with `props`, as the core passes a reconcile's child
    /// the props it is bound to ([`super::Kids::child`]). Public so a
    /// widget's tests can call its [`super::Body::cursor`] directly.
    pub fn with_props<'b>(&self, props: &'b dyn Any) -> CursorCx<'b> {
        CursorCx {
            size: self.size,
            local: self.local,
            props: Some(props),
            node: self.node,
        }
    }

    /// The node's size, as last laid out.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// The pointer, in the node's own coordinates.
    #[must_use]
    pub const fn local(&self) -> Point {
        self.local
    }

    /// The node's props: what its parent's reconcile bound it to
    /// ([`super::Kids::child`]); `None` for a node a reconcile did not
    /// make. The read records nothing: a rebind of a `CURSOR` node to
    /// unequal props asks for the cursor again at the next hover re-test,
    /// whatever the query read.
    ///
    /// # Panics
    ///
    /// In a debug build, when the node has props and they are not a `P`
    /// (a release build returns `None`), as [`EventCx::props`] does: a
    /// query that names the wrong type would otherwise answer no cursor.
    #[must_use]
    pub fn props<P: 'static>(&self) -> Option<&'a P> {
        let props = self.props?;
        let typed = props.downcast_ref();
        debug_assert!(
            typed.is_some(),
            "the cursor query of {:?} read its props as {}, which they are not",
            self.node,
            std::any::type_name::<P>()
        );
        typed
    }
}

impl std::fmt::Debug for CursorCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorCx")
            .field("size", &self.size)
            .field("local", &self.local)
            .field("props", &self.props.is_some())
            .field("node", &self.node)
            .finish()
    }
}

impl std::fmt::Debug for EventCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventCx")
            .field("node", &self.node)
            .field("origin", &self.origin)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Whether `key` is a modifier or lock key: pressed alone, it tells
/// nothing of the modality ([`Event::FocusGained`]'s `visible`).
const fn is_modifier(key: Key) -> bool {
    matches!(
        key,
        Key::Named(
            NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::Super
                | NamedKey::CapsLock
                | NamedKey::NumLock
                | NamedKey::ScrollLock
        )
    )
}

/// Whether a rect was laid out with both sides above zero.
fn has_area(&[_, _, width, height]: &[f32; 4]) -> bool {
    width > 0.0 && height > 0.0
}

/// Whether Tab's scan may stop at `node`: it has area in the last frame's
/// layout, or it has no layout: it was mounted since and awaits its first
/// layout (a modal opened in the same batch as the Tab), or it is hidden,
/// which only the pick is tested for ([`Phases::tab`]).
pub(super) fn tab_stop(tree: &Tree, node: NodeId) -> bool {
    let index = node.index() as usize;
    tree.entries[index].committed.is_none() || has_area(&tree.rects[index])
}

/// Whether `node` is hidden: a frame passed it over (its parent's run did
/// not measure it, or an ancestor's did not), so it draws nothing and
/// takes no input (see the module doc). A node awaiting its first layout
/// (mounted since the last frame) is not hidden by itself, but is under a
/// hidden ancestor. Hiding a node clears its whole subtree's layout, so the
/// walk up stops at the first node with a layout (shown) or that a frame
/// passed over without one (hidden): O(1) for a node that had a layout,
/// O(the new nodes above it) for one that awaits its first. Out of line:
/// Tab calls it for its pick when that has no layout, and only a hide, a
/// mount, a focus ask or Tab's rare second scan reach it otherwise.
#[cold]
#[inline(never)]
pub(super) fn hidden(tree: &Tree, node: NodeId) -> bool {
    // Every node of a sleeping subtree is marked, one mounted in it and not
    // built yet too.
    if Tree::asleep(&tree.table, node) {
        return true;
    }
    for up in tree.table.ancestors(node) {
        let index = up.index() as usize;
        if tree.entries[index].committed.is_some() {
            return false;
        }
        if tree.dry[index].built.since_mount() {
            return true;
        }
    }
    false
}

/// `node`'s origin under `base` when `at` lies in its rect (one node
/// tested).
pub(super) fn inside(
    rects: &[[f32; 4]],
    visits: &mut Visits,
    node: NodeId,
    base: Point,
    at: Point,
) -> Option<Point> {
    visits.hit_node();
    let [x, y, width, height] = rects[node.index() as usize];
    let origin = Point::new(base.x + x, base.y + y);
    (at.x >= origin.x && at.x < origin.x + width && at.y >= origin.y && at.y < origin.y + height)
        .then_some(origin)
}

/// `origin` shifted by `node`'s child hit-test translation.
fn child_origin(offsets: &[[f32; 2]], node: NodeId, origin: Point) -> Point {
    let [dx, dy] = offsets[node.index() as usize];
    Point::new(origin.x + dx, origin.y + dy)
}

/// `node`, then its ancestors up to its root, each at its origin in the
/// window (summed from the root down, including ancestors' child offsets),
/// into `path`.
fn fill_path(tree: &Tree, node: NodeId, path: &mut Vec<Hop>) {
    path.clear();
    for id in tree.table.ancestors(node) {
        let [x, y, ..] = tree.rects[id.index() as usize];
        path.push(Hop {
            node: id,
            origin: Point::new(x, y),
        });
    }
    let mut origin = Point::ZERO;
    for hop in path.iter_mut().rev() {
        origin = Point::new(origin.x + hop.origin.x, origin.y + hop.origin.y);
        hop.origin = origin;
        origin = child_origin(&tree.child_offsets, hop.node, origin);
    }
}

/// A wheel's delta cut to its dominant axis: the larger, or the vertical
/// on a tie.
fn dominant(delta: Point) -> Point {
    if delta.x.abs() > delta.y.abs() {
        Point::new(delta.x, 0.0)
    } else {
        Point::new(0.0, delta.y)
    }
}

pub(super) fn has(table: &NodeTable, node: NodeId, flag: NodeFlags) -> bool {
    table
        .node(node)
        .is_some_and(|node| node.flags().contains(flag))
}

/// Whether `node` is `FOCUSABLE` and has no flag of `skip`
/// ([`Phases::tab_skip`]): one test of its flags.
fn stops(table: &NodeTable, node: NodeId, skip: NodeFlags) -> bool {
    let of = NodeFlags::FOCUSABLE.bits() | skip.bits();
    table
        .node(node)
        .is_some_and(|node| node.flags().bits() & of == NodeFlags::FOCUSABLE.bits())
}

impl Phases {
    /// Deliver `pending`'s input in order at `now` (the frame's clock
    /// sample), on the last frame's layout, and empty it. Call it before
    /// [`Self::frame`]: a handler's writes show in that frame. Nothing
    /// waiting costs one store, the sample the next frame's Builds read.
    /// See `dispatch`'s module doc.
    pub fn dispatch(&mut self, pending: &mut Pending, now: Instant) {
        // The sample the next frame's Builds read (`BuildCx::dispatched_at`):
        // first, so a dispatch with nothing pending renews it too.
        self.tree.paint.scratch.time.dispatched = now;
        if self.input.asked.waits() {
            // A lease's ask from outside any handler: the next input sees
            // it, after a hovered node unmounted there hears its `Leave`.
            self.leave_gone_owed(Stamp::at(now), now);
            self.take_asked(Stamp::at(now), now);
        }
        // Pop-ups dismissed inside a frame hear it before the input.
        if self.popups_settle() {
            self.settle_popups_owed(now);
        }
        // Unarmed, nothing waits: no press, so no long press, and no
        // deadline (`settled`).
        if pending.is_empty() && !(self.input.armed && self.armed_without_input(now)) {
            // A reveal the focus or dismiss handlers above asked.
            self.take_reveal_ask(now);
            return;
        }
        let mut active = 0;
        pending.drain_arena(|input, arena| {
            let bits = activity(input);
            debug_assert_eq!(bits & ACTIVE != 0, input.is_user_activity());
            active |= bits;
            self.one(input, arena, now);
            // An anchor this input's handler unmounted: its pop-up hears it
            // before the next input, which its inert root's captor would
            // still get.
            self.dismiss_owed(now);
            // After the dismissals: what they push is this input's, as is
            // what a pop-up pushes as its fade ends here.
            self.marks.commands.end_input();
        });
        if active != 0 {
            self.input.last_user_activity = Some(now);
            #[cfg(debug_assertions)]
            self.tree.forget_asks();
            // A press or a key: its time, for a tooltip. Move alone pays
            // this one test.
            if active & PRESSED != 0 {
                self.note_input(now);
            }
            if self.tree.has_ambient() {
                self.wake_ambient_on_input(now);
            }
        }
        if self.input.armed {
            self.fire_due(now, now);
            self.take_asked(Stamp::at(now), now);
            if self.input.flags & INPUT_HAS_DEADLINES != 0
                && self.input.keys.node_deadlines_pruned != self.tree.restructures
            {
                self.prune_dead_deadlines();
            }
            // No focus is asked now: only a press or a deadline keeps it
            // armed.
            self.input.armed =
                self.input.gesture.is_some() || self.input.flags & INPUT_HAS_DEADLINES != 0;
        }
        // A handler's reveal (F-925), before the dismissals its own
        // handlers may owe. Every handler run here hears its own check:
        // a deadline's, a focus move's, a reveal walk's.
        self.take_reveal_ask(now);
        self.dismiss_owed(now);
        debug_assert!(
            !self.input.asked.waits() && self.settled(),
            "a focus ask, a press or a deadline outlived the dispatch unarmed"
        );
        self.ask_cursor();
    }

    /// The pop-ups' dismissals owed ([`Self::deliver_dismissals`]), their
    /// exits to settle ([`Self::settle_exits`]) and the nodes' calls due
    /// ([`Self::deliver_heard`]), and the focus their handlers asked for.
    /// One load and one test of the table's gate bits in a window with a
    /// pop-up table, one pointer test in one without; the work is out of
    /// line ([`Self::settle_popups`]).
    #[allow(
        clippy::inline_always,
        reason = "a dispatch runs it once, then once after each input: a call each time costs the key path"
    )]
    #[inline(always)]
    fn dismiss_owed(&mut self, now: Instant) {
        if self.popups_settle() {
            self.settle_popups(now);
        }
    }

    /// [`Self::settle_popups`] at a dispatch's start, before its input:
    /// what a frame or a lease owed. A capture an exit ends there gives
    /// back a hover that reads as the re-test's, not the input's
    /// ([`EventCx::hover_by_move`]).
    #[cold]
    #[inline(never)]
    fn settle_popups_owed(&mut self, now: Instant) {
        self.input.flags |= INPUT_REHOVER;
        self.settle_popups(now);
        self.input.flags &= !INPUT_REHOVER;
    }

    /// [`Self::dismiss_owed`]'s work: a dismissal owed, a pop-up fading,
    /// or a call due. The calls come last, so a call after a sheet's close
    /// sees the table that close left.
    #[cold]
    #[inline(never)]
    fn settle_popups(&mut self, now: Instant) {
        if self.popups_owed() {
            self.deliver_dismissals(Stamp::at(now), now);
            if self.input.asked.waits() {
                self.take_asked(Stamp::at(now), now);
            }
        }
        if self.popups_closing() {
            self.settle_exits(Stamp::at(now), now);
            // A hovered node that went with its pop-up hears its `Leave` now.
            self.leave_gone_owed(Stamp::at(now), now);
        }
        if self.popups_hear() {
            self.deliver_heard(now);
            if self.input.asked.waits() {
                self.take_asked(Stamp::at(now), now);
            }
        }
    }

    /// Whether an armed dispatch with no input has a deadline to fire by
    /// `now` (none of the nodes' while covered). When it has none, it
    /// settles here what the dispatch's end would: the unmounted nodes'
    /// entries freed after a restructure, and `armed` kept only for a
    /// press or a deadline still held, so a window left with dead entries
    /// stops paying for them before its next input. Out of line, so an
    /// idle dispatch's early return reads one flag.
    #[inline(never)]
    fn armed_without_input(&mut self, now: Instant) -> bool {
        if self.earliest_due(now).is_some() {
            return true;
        }
        if self.input.flags & INPUT_HAS_DEADLINES != 0
            && self.input.keys.node_deadlines_pruned != self.tree.restructures
        {
            self.prune_dead_deadlines();
        }
        // The lease's focus ask was taken above, but its handlers (a key
        // holder's cancel among them) may have asked again.
        self.input.armed = self.input.gesture.is_some()
            || self.input.flags & INPUT_HAS_DEADLINES != 0
            || self.input.asked.waits();
        false
    }

    /// `node`'s deadline at `at` ([`EventCx::arm_deadline`],
    /// [`Lease::arm_deadline`]): an unmounted node arms nothing (`false`),
    /// and its cancel is a no-op (`true`).
    pub(super) fn arm_node_deadline(&mut self, node: NodeId, at: Option<Instant>) -> bool {
        if !self.tree.table.contains(node) {
            return at.is_none();
        }
        let ok = self
            .input
            .keys
            .arm_node_deadline(node, at, &self.tree.table);
        self.sync_deadline_flag();
        ok
    }

    /// Set `INPUT_HAS_DEADLINES` from the table, and `armed` with it: a
    /// deadline is checked only while the input is armed (`settled`).
    fn sync_deadline_flag(&mut self) {
        if self.input.keys.has_any_deadline() {
            self.input.flags |= INPUT_HAS_DEADLINES;
            self.input.armed = true;
        } else {
            self.input.flags &= !INPUT_HAS_DEADLINES;
        }
    }

    /// Free the unmounted nodes' deadlines, so a dead node neither holds a
    /// slot nor keeps the input armed. At an armed dispatch's end after the
    /// tree restructured, not per input: every reader skips an unmounted
    /// node already.
    #[cold]
    #[inline(never)]
    fn prune_dead_deadlines(&mut self) {
        self.input.keys.prune_dead_deadlines(&self.tree.table);
        self.input.keys.node_deadlines_pruned = self.tree.restructures;
        self.sync_deadline_flag();
    }

    /// Plant `mutant` on the pop-up layer's input side (the pop-up flows'
    /// tests).
    #[cfg(feature = "mutants")]
    pub fn plant_popup(&mut self, mutant: PopupMutant) {
        self.input.mutant = Some(mutant);
        self.tree
            .overlay
            .get_or_insert_with(Box::default)
            .popups
            .mutant = Some(mutant);
    }

    #[cfg(feature = "mutants")]
    pub(super) fn popup_planted(&self, mutant: PopupMutant) -> bool {
        self.input.mutant == Some(mutant)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    pub(super) const fn popup_planted(&self, _mutant: Planted) -> bool {
        false
    }

    /// Arms refused because all eight deadlines were held by mounted
    /// nodes ([`EventCx::arm_deadline`]), saturating.
    #[must_use]
    pub fn deadlines_full(&self) -> u64 {
        u64::from(self.input.keys.node_deadlines_full)
    }

    /// Dispatch steps that fired as many deadlines as one may and left due
    /// ones for the next input or dispatch, saturating: a node re-arming
    /// in the past, or a repeat catching up on a long stall
    /// ([`EventCx::arm_deadline`]).
    #[must_use]
    pub fn deadline_fires_capped(&self) -> u64 {
        u64::from(self.input.keys.node_deadline_caps)
    }

    /// The window's covers and shows, counted: each cover of a shown
    /// window and each show of a covered one ([`Self::set_occluded`])
    /// adds one, wrapping. A deadline's handler that reads another value
    /// than its arm did saw a cover in between, or was armed under one:
    /// compare it for equality only. [`EventCx::covered_epoch`] reads it.
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.tree.anim.table.covered_epoch()
    }

    /// Cold slow path: record user activity on `Box<AnimState>` and wake any
    /// idle-paused ambient animations and band loops when an opt-in idle
    /// timeout is active (`N1`/`N8`).
    #[cold]
    #[inline(never)]
    fn wake_ambient_on_input(&mut self, now: Instant) {
        if self.tree.anim.note_user_input(now) {
            self.tree.sync_anim_flags();
        }
    }

    /// A dispatch delivered a press or a key ([`PRESSED`]): its time for
    /// [`Lease::last_input`], in the cold side when the window has one.
    /// Out of line, so a dispatch of moves pays one test.
    #[cold]
    #[inline(never)]
    fn note_input(&mut self, now: Instant) {
        if let Some(overlay) = self.tree.overlay.as_deref_mut() {
            overlay.pressed = Some(now);
        }
    }

    /// What `armed` promises: no press (so no long press), no node's
    /// deadline and no focus asked without it. Every place that sets any
    /// of them sets `armed`, and only the dispatch's end clears it, after
    /// taking the ask.
    const fn settled(&self) -> bool {
        self.input.armed
            || (!self.input.asked.waits()
                && self.input.gesture.is_none()
                && self.input.flags & INPUT_HAS_DEADLINES == 0)
    }

    /// Whether the deadline and focus checks run for the next input.
    #[cfg(test)]
    pub(super) const fn armed(&self) -> bool {
        self.input.armed
    }

    /// Whether the cursor query walks the hover chain: a `CURSOR` node is
    /// on it.
    #[cfg(test)]
    pub(super) const fn asks(&self) -> bool {
        self.input.asks
    }

    /// The cursor the window shows, when it changed since the last take
    /// (see `dispatch`'s module doc).
    pub const fn take_cursor(&mut self) -> Option<CursorIcon> {
        if self.input.cursor_owed {
            self.input.cursor_owed = false;
            Some(self.input.cursor)
        } else {
            None
        }
    }

    /// How many text inputs reached a focus that takes no text and were
    /// dropped: a composition, a command, or an insert no key typed or of
    /// more than one character. A key's one typed character goes as that
    /// key, a press and its release.
    pub const fn text_dropped(&self) -> u64 {
        self.input.text_dropped
    }

    /// Whether a menu's command reached no node that handled it, or a
    /// node asked for the beep ([`Lease::beep`]), since the last take
    /// ([`Event::Command`]): the host then beeps, once however many there
    /// were, as a Mac app does for a command nothing answers.
    pub const fn take_beep(&mut self) -> bool {
        let owed = self.input.flags & INPUT_BEEP != 0;
        self.input.flags &= !INPUT_BEEP;
        owed
    }

    /// The text a node put on the clipboard since the last take
    /// ([`Lease::write_clipboard`]), the last write winning, with that
    /// write's number ([`Self::clipboard_writes`]): the host writes it to
    /// the pasteboard on its own thread and records the number, which its
    /// next Paste carries back as `seen`
    /// ([`crate::input::Input::Command`]). The window keeps its own
    /// reference to the text; the take clones it (no copy). With nothing
    /// written it reads one flag, not the boxed text state.
    pub fn take_clipboard(&mut self) -> Option<(u32, Arc<str>)> {
        let copied = self.input.flags & INPUT_COPIED != 0;
        self.input.flags &= !INPUT_COPIED;
        if copied {
            let ime = &self.input.ime;
            ime.clipboard
                .as_ref()
                .map(|text| (ime.clipboard_writes, Arc::clone(text)))
        } else {
            None
        }
    }

    /// The number of the window's last clipboard write, wrapping
    /// ([`Lease::write_clipboard`]); 0 before the first. A host that took
    /// every write the window handed over stamps a Paste with it.
    #[must_use]
    pub fn clipboard_writes(&self) -> u32 {
        self.input.ime.clipboard_writes
    }

    /// When the input needs a dispatch of its own: the earliest of an
    /// armed long press's deadline and the mounted nodes' deadlines
    /// ([`EventCx::arm_deadline`]). A dispatch whose `now` reaches it fires
    /// it; while the window is covered the host asks for no wake, and no
    /// node's deadline fires.
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut earliest = self.input.gesture.and_then(|gesture| gesture.long_at);
        if self.input.flags & INPUT_HAS_DEADLINES != 0
            && let Some(at) = self.input.keys.earliest_deadline(&self.tree.table)
        {
            earliest = Some(earliest.map_or(at, |e| e.min(at)));
        }
        earliest
    }

    /// Keep the hover chain against the last frame: once per frame, when
    /// it moved, resized or restructured anything (a mount, an unmount, an
    /// order-changing move, a `POINTER` or `CURSOR` change), re-test the
    /// chain at the pointer's last position, while it is in the window and
    /// no captor holds it; `Leave` and `Enter` go out only if it changed. A
    /// restructure between frames waits for the frame it asks for, on
    /// fresh rects; one that asks for none (a flags change) is re-tested at
    /// once. A press whose target unmounted is cancelled here too, and a
    /// focus that unmounted falls back; after a frame that hid a node, or
    /// since one that did, or while the focus has no layout, input a hidden
    /// node holds ends, and a hidden focus falls back (see the module doc).
    /// A page that woke in the frame gives back the focus it kept
    /// ([`super::BuildCx::set_child_awake`]), after any frame. A lease's
    /// focus ask lands first, whatever else is new. A frame that rebound a
    /// `CURSOR` node to unequal props and moved, resized and restructured
    /// nothing asks for the cursor again on the standing chain, with no hit
    /// test. Call it after the frame's present, or before the next dispatch
    /// when it had none; a second call with nothing new does nothing.
    pub fn rehover(&mut self, now: Instant) {
        self.retest(now);
        // A reveal its handlers asked (F-925), on this frame's layout.
        self.take_reveal_ask(now);
    }

    /// [`Self::rehover`]'s re-test.
    #[inline]
    fn retest(&mut self, now: Instant) {
        // One test of the table's gate bits, as before the focus readers.
        if self.popups_rehover() {
            self.rehover_popups(now);
        } else if self.input.asked.waits() {
            // A lease's ask: before the next dispatch, and for a window
            // that builds no frame (occluded).
            self.take_asked(Stamp::at(now), now);
        }
        self.keep_hits();
        // A page that woke gives its focus back after the frame, whatever
        // else the frame did: it takes the full re-test below.
        let page_waits = self.tree.page_focus_waits();
        let restructured = self.tree.restructures != self.input.restructures;
        let offset_changed = self.tree.offset_epoch != self.input.offset_epoch;
        if !page_waits
            && self.input.kept == self.number
            && (!restructured || self.wants_frame())
            && !offset_changed
        {
            return;
        }
        self.input.kept = self.number;
        self.input.restructures = self.tree.restructures;
        self.input.offset_epoch = self.tree.offset_epoch;
        let rebound = std::mem::take(&mut self.tree.cursor_rebound);
        if !page_waits
            && !restructured
            && !offset_changed
            && self.layout.moved.is_empty()
            && self.layout.resized.is_empty()
            && !self.layout.hid
        {
            if rebound {
                // The chain stands: only its answers may have changed.
                self.ask_cursor();
            }
            return;
        }
        let stamp = Stamp::at(now);
        debug_assert!(self.settled(), "a focus ask, a press or a deadline unarmed");
        // Every `Enter` and `Leave` from here to the hover reads as the
        // re-test's ([`EventCx::hover_by_move`]): the hover a capture gives
        // back when its captor went or hid, and the hover itself.
        self.input.flags |= INPUT_REHOVER;
        self.check_live(stamp, now);
        let restore = if page_waits {
            self.tree.take_page_focus()
        } else {
            None
        };
        // A hide, or a focus with no layout, which the frame may have
        // passed over (or the check before it may have left on trust).
        if std::mem::take(&mut self.layout.hid) {
            self.check_hidden(stamp, now);
            if self.tree.overlay.as_ref().is_some_and(|o| o.reveal.focus) {
                self.reveal_waiting_focus(stamp, now);
            }
        }
        if let Some(node) = restore {
            // After a focus in the page that went to sleep fell, so that the
            // fall does not drop it.
            self.ask_restore(node, false);
        }
        if self.input.captor.is_none()
            && let Some(at) = self.input.pointer
        {
            self.hover(at, stamp, now);
        }
        self.input.flags &= !INPUT_REHOVER;
        self.take_asked(stamp, now);
        self.ask_cursor();
    }

    /// The pointer's last position in the window, while it is inside.
    pub const fn pointer(&self) -> Option<Point> {
        self.input.pointer
    }

    /// The node that holds the pointer ([`EventCx::capture`]).
    pub const fn captor(&self) -> Option<NodeId> {
        self.input.captor
    }

    /// The hover chain, root first: the `POINTER` nodes under the pointer.
    pub fn hovered(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.input.hover.iter().map(|hop| hop.node)
    }

    /// [`Self::rehover`]'s start with pop-ups that fade or a host move to
    /// compare ([`Self::popups_rehover`]), in its order: a fade a frame
    /// drew to its end unmounts before the hit test, the hit indexes kept
    /// against the last frame first (once a frame); a lease's ask lands;
    /// then a pop-up holding the focus that the frame named in another
    /// node moves its readers' answers. Only here: a re-test follows every
    /// frame, before any dispatch reads a Build's result.
    #[cold]
    #[inline(never)]
    fn rehover_popups(&mut self, now: Instant) {
        if self.popups_closing() {
            self.keep_hits();
            // A capture in an exit it retires ends here: the hover it gives
            // back is the re-test's ([`EventCx::hover_by_move`]).
            self.input.flags |= INPUT_REHOVER;
            self.settle_exits(Stamp::at(now), now);
            self.input.flags &= !INPUT_REHOVER;
        }
        if self.input.asked.waits() {
            self.take_asked(Stamp::at(now), now);
        }
        // The ask's own move compared already when it moved the focus.
        if self.popup_host_moved() {
            self.tree.focus_moved();
        }
    }

    /// The node with key focus. It can be stale until the next input or
    /// [`Self::rehover`] runs its fallback, and hidden until that re-test.
    pub const fn focused(&self) -> Option<NodeId> {
        self.tree.focus
    }

    /// The mounted [`NodeFlags::HOTKEYS`] node, if any.
    #[must_use]
    pub fn hotkey_node(&self) -> Option<NodeId> {
        self.tree.table.hotkey_node()
    }

    /// Refused second [`NodeFlags::HOTKEYS`] mounts counted in release builds.
    #[must_use]
    pub const fn hotkeys_refused(&self) -> u32 {
        self.tree.table.hotkeys_refused()
    }

    /// Whether at least one [`NodeFlags::MODAL`] root is currently mounted,
    /// a closing one too (the keys and the undo route pass a closing one
    /// over).
    #[must_use]
    pub const fn modal(&self) -> bool {
        self.tree.table.has_modal()
    }

    /// The target a hit at `at` finds now, on the last frame's layout (a
    /// hit test, counted; the hover chain is left as it is).
    pub fn hit(&mut self, at: Point) -> Option<NodeId> {
        self.test(at);
        self.input.next.last().map(|hop| hop.node)
    }

    /// One input, then the focus asked for during it; its text is in
    /// `arena`, the queue's whole text. The undo edits pushed from its
    /// delivery on are one group; a deadline that fires before it is not
    /// the input's, so neither is what it pushes.
    fn one(&mut self, input: &Input, arena: &str, now: Instant) {
        debug_assert!(self.settled(), "a focus ask, a press or a deadline unarmed");
        self.visits.dispatch();
        let stamp = input.stamp();
        self.check_live(stamp, now);
        if self.input.armed {
            self.fire_due(stamp.os, now);
            // A pop-up a deadline's handler dismissed hears it now: it is
            // no more this input's than the deadline is.
            self.dismiss_owed(now);
        }
        let serial = self.visits.dispatches() as u32;
        self.marks.commands.begin_input(serial);
        self.deliver_input(input, arena, stamp, now);
        // A hovered node this input's handlers unmounted hears its `Leave`
        // now, before the focus they asked moves.
        self.leave_gone_owed(stamp, now);
        if self.input.armed {
            self.take_asked(stamp, now);
        }
    }

    /// The earliest deadline at or before `limit`: the long press's or,
    /// unless the window is covered, a mounted node's. On a tie the long
    /// press comes first, then the node that has held its slot longest.
    fn earliest_due(&self, limit: Instant) -> Option<DueDeadline> {
        let mut best = self
            .input
            .gesture
            .and_then(|gesture| gesture.long_at)
            .filter(|&at| at <= limit)
            .map(DueDeadline::LongPress);
        if self.input.flags & INPUT_HAS_DEADLINES != 0 && !self.tree.is_occluded() {
            let early = self.popup_planted(Planted::DeadlineFiresAtNow);
            let keys = &self.input.keys;
            for i in 0..usize::from(keys.node_deadlines_len) {
                if let Some((node, at)) = keys.node_deadlines[i]
                    && (at <= limit || early)
                    && best.is_none_or(|best| at < best.at())
                    && self.tree.table.contains(node)
                {
                    best = Some(DueDeadline::Node(i, node, at));
                }
            }
        }
        best
    }

    /// Fire every deadline at or before `limit`, in time order: the long
    /// press to its target, then up its `POINTER` ancestors; a node's
    /// [`Event::Deadline`] to that node alone ([`Pass::Direct`]). Each is
    /// stamped at its own instant, and the focus a handler asks moves
    /// before the next fires. A deadline a handler arms for a time already
    /// past fires in its turn, in this call. One call fires at most
    /// [`FIRES_A_CALL`]: the rest wait for the next input or dispatch
    /// (counted, [`Self::deadline_fires_capped`]), so a node that keeps
    /// re-arming in the past cannot hold the thread, though it holds the
    /// others' due deadlines back while it does.
    fn fire_due(&mut self, limit: Instant, now: Instant) {
        for _ in 0..FIRES_A_CALL {
            let Some(first) = self.earliest_due(limit) else {
                return;
            };
            // The press's target or the focus may be gone by now: settle
            // them first, which can disarm the long press.
            self.check_live(Stamp::at(first.at()), now);
            let Some(due) = self.earliest_due(limit) else {
                return;
            };
            let stamp = Stamp::at(due.at());
            match due {
                DueDeadline::LongPress(_) => {
                    let Some(gesture) = self.input.gesture.as_mut().filter(|g| g.long_at.is_some())
                    else {
                        continue;
                    };
                    gesture.long_at = None;
                    gesture.longed = true;
                    let (target, button, at) = (gesture.target, gesture.button, gesture.at);
                    let out =
                        self.bubble(target, &Event::LongPress { button, at }, stamp, now, true);
                    self.input.long_by = out.by;
                    self.settle(out, stamp, now);
                }
                DueDeadline::Node(i, node, at) => {
                    self.input.keys.remove_node_deadline(i);
                    self.sync_deadline_flag();
                    self.deliver_held(node, &Event::Deadline { at }, None, stamp, now);
                }
            }
            // A hovered node the deadline's handler unmounted hears its
            // `Leave` before the input that follows.
            self.leave_gone_owed(stamp, now);
            if self.input.asked.waits() {
                self.take_asked(stamp, now);
            }
        }
        if self.earliest_due(limit).is_some() {
            self.note_fires_capped();
        }
    }

    #[cold]
    #[inline(never)]
    fn note_fires_capped(&mut self) {
        let keys = &mut self.input.keys;
        keys.node_deadline_caps = keys.node_deadline_caps.saturating_add(1);
    }

    /// The focus asked for: to its node if that node is still mounted and
    /// `FOCUSABLE` (else nothing changes), or to none. A hidden node takes
    /// a move on trust, and only while a frame is wanted, which may show
    /// it: the re-test after that frame judges it ([`Self::check_hidden`]).
    /// The trust sees only a show that frame lays out (not one a cell
    /// written from another thread brings later), and a node it does not
    /// show loses the focus to its deepest shown `FOCUSABLE` ancestor, not
    /// back to the node that had it before the ask. A restore (a pop-up's
    /// close, a sheet opening over a menu, a page that woke giving its
    /// focus back) is never taken on trust: only a node that is not
    /// hidden takes it (shown, or awaiting its first layout under no
    /// hidden ancestor), and a hidden one takes nothing. A pop-up's close
    /// keeps Tab's place for that case (`keep_tab_place`); a page that
    /// woke keeps none of its own, so Tab starts over unless an earlier
    /// close's place still stands.
    pub(super) fn take_asked(&mut self, stamp: Stamp, now: Instant) {
        // Nothing asked returns at once, the common case: a focus in a
        // fading pop-up always has an ask waiting, its retire's at least.
        let (ask, is_restore) = match std::mem::replace(&mut self.input.asked, Asked::No) {
            Asked::No => {
                debug_assert!(
                    !self
                        .tree
                        .focus
                        .is_some_and(|node| self.tree.in_fading_root(node)),
                    "a focus in a fading pop-up with no ask waiting"
                );
                return;
            }
            Asked::Clear => {
                // The app's clear: Tab starts over.
                self.tree.drop_tab_place();
                return self.set_focus(None, FocusCause::Program, stamp, now);
            }
            Asked::To(node, by) => (Some((node, by)), false),
            // Still waiting, so the focus has not moved since the close.
            Asked::Restore(node) => (Some((node, FocusCause::Program)), true),
            // It moves nothing itself; the check below does.
            Asked::Retire => (None, false),
        };
        if let Some((node, by)) = ask
            && has(&self.tree.table, node, NodeFlags::FOCUSABLE)
        {
            let shown = self.tree.entries[node.index() as usize].committed.is_some()
                || !hidden(&self.tree, node);
            if shown || (!is_restore && self.wants_frame()) {
                // Trust is for a move: an ask for the focus itself, once
                // hidden, does not renew it.
                let moves = self.tree.focus != Some(node);
                self.set_focus(Some(node), by, stamp, now);
                if !shown && moves {
                    self.input.trusted = Some(self.number as u8);
                }
            }
        }
        // A focus in a fading pop-up (one an ask that moved nothing left
        // there, or its retire's) goes to none: keys never reach its
        // content. One count when none fades.
        if self
            .tree
            .focus
            .is_some_and(|node| self.tree.in_fading_root(node))
        {
            self.set_focus(None, FocusCause::Program, stamp, now);
        }
    }

    /// The focus goes to none now: its node is about to unmount with a
    /// pop-up's root ([`Self::settle_exits`]).
    #[cold]
    #[inline(never)]
    pub(super) fn drop_focus(&mut self, stamp: Stamp, now: Instant) {
        self.set_focus(None, FocusCause::Program, stamp, now);
    }

    /// Ask for a closed pop-up's focus to go back to `to`
    /// ([`Self::restore_focus`]): the weakest ask, so one already waiting
    /// (the app's, a handler's, or an earlier close's in the same batch)
    /// stands, unless `over` (a waiting restore gone stale); a waiting
    /// [`Asked::Retire`] is weaker still.
    pub(super) const fn ask_restore(&mut self, to: NodeId, over: bool) {
        let weaker = match self.input.asked {
            Asked::No | Asked::Retire => true,
            Asked::Restore(_) => over,
            Asked::To(..) | Asked::Clear => false,
        };
        if !weaker {
            return;
        }
        self.input.asked = Asked::Restore(to);
        self.input.armed = true;
    }

    /// The node a close's restore waits to give the focus to, if one does
    /// ([`Self::open_focus`]: a pop-up opened as another closed takes over
    /// its return target).
    pub(super) const fn pending_restore(&self) -> Option<NodeId> {
        match self.input.asked {
            Asked::Restore(to) => Some(to),
            _ => None,
        }
    }

    /// The node an ask waits to give the focus to, other than a close's
    /// restore, if one does ([`Self::open_focus`]).
    pub(super) const fn pending_focus(&self) -> Option<NodeId> {
        match self.input.asked {
            Asked::To(to, _) => Some(to),
            _ => None,
        }
    }

    /// Ask for the focus to move to `to`, or to none ([`super::Lease::focus`]):
    /// the program's ask, from a handler or outside one.
    pub(super) const fn ask_focus(&mut self, to: Option<NodeId>) {
        self.input.asked = match to {
            Some(node) => Asked::To(node, FocusCause::Program),
            None => Asked::Clear,
        };
        self.input.armed = true;
    }

    /// One input's delivery, its text in `arena`.
    fn deliver_input(&mut self, input: &Input, arena: &str, stamp: Stamp, now: Instant) {
        match *input {
            Input::Move { at, .. } => {
                self.input.pointer = Some(at);
                self.drag(at, stamp, now);
                let out = self.pointer_event(&Event::Move { at }, at, stamp, now, false);
                self.settle(out, stamp, now);
            }
            Input::Down {
                button,
                at,
                modifiers,
                ..
            } => {
                // A press is pointer use; a key's is keyboard use (`key`),
                // as is the text system's input (`text_input`).
                self.input.key_modality = false;
                self.input.pointer = Some(at);
                let bit = button.bit();
                let first = self.input.buttons == 0;
                self.input.swallow &= !bit;
                self.input.buttons |= bit;
                if self.popup_rules().contains(Dismiss::OUTSIDE_PRESS) {
                    self.outside_press(at, stamp, now);
                }
                let event = Event::Down {
                    button,
                    at,
                    modifiers,
                };
                let out = self.pointer_event(&event, at, stamp, now, true);
                if self.input.press.is_none() {
                    self.input.press = out.target;
                    self.input.pressed_by = out.by;
                }
                if first {
                    self.arm(button, at, out.target, stamp);
                }
                self.settle(out, stamp, now);
            }
            Input::Up {
                button,
                at,
                modifiers,
                ..
            } => {
                self.input.pointer = Some(at);
                let bit = button.bit();
                let swallowed = self.input.swallow & bit != 0;
                self.input.swallow &= !bit;
                self.input.buttons &= !bit;
                if self.input.buttons == 0 {
                    self.input.press = None;
                    self.input.pressed_by = None;
                }
                if swallowed {
                    // The chain follows the pointer, with no up.
                    if self.input.captor.is_none() {
                        self.hover(at, stamp, now);
                    }
                    return;
                }
                let event = Event::Up {
                    button,
                    at,
                    modifiers,
                };
                let out = self.pointer_event(&event, at, stamp, now, false);
                self.settle(out, stamp, now);
                if self.input.buttons == 0 {
                    self.end_capture(stamp, now);
                }
                self.click(button, at, modifiers, stamp, now);
            }
            Input::Wheel { delta, phase, .. } => self.wheel(delta, phase, stamp, now),
            Input::Leave { .. } => {
                self.input.pointer = None;
                if self.input.captor.is_none() {
                    self.leave_all(stamp, now);
                }
            }
            // A covered window gets this Cancel as a pointer capture loss
            // only: its held keys are not cancelled, and their key-ups still
            // arrive. Ending them on a cover needs a cover cause on
            // `Input::Cancel`, which MT-25 owns (with the input contract's
            // §3.1 edit).
            Input::Cancel { .. } => {
                self.cancel(stamp, now);
                self.end_latch(stamp, now);
            }
            Input::Blur { cause, .. } => self.blur_input(cause, stamp, now),
            Input::Key { .. } => self.key_input(input, arena, stamp, now),
            Input::Text { input, entry, .. } => self.text_input(input, entry, arena, stamp, now),
            Input::Modifiers { modifiers, .. } => self.modifiers_input(modifiers, stamp, now),
            Input::MenuTook { .. } => self.input.keys.note_menu_or_cmd(stamp.os),
            Input::Command {
                command,
                text,
                seen,
                repeat,
                ..
            } => self.command_input(command, text.of(arena), seen, repeat, stamp, now),
        }
    }

    /// A modifier state change ([`Input::Modifiers`]): updates [`HeldMods`]
    /// timestamps and delivers [`Event::Modifiers`] (`Pass::Direct`) to the
    /// window's hotkey node `H`, if mounted.
    #[inline(never)]
    fn modifiers_input(&mut self, modifiers: Modifiers, stamp: Stamp, now: Instant) {
        self.input.keys.update_mods(modifiers, stamp.os);
        if let Some(h) = self.tree.table.hotkey_node() {
            let event = Event::Modifiers { modifiers };
            self.deliver_hotkey(h, &event, None, Pass::Direct, stamp, now);
        }
    }

    /// The window lost key focus: the press in progress, the keys held
    /// and the owner's composition end. Out of line, like the key's and
    /// the text's arms, so the pointer's arms keep a small frame.
    #[inline(never)]
    fn blur_input(&mut self, cause: BlurCause, stamp: Stamp, now: Instant) {
        // Its time, for a tooltip's wait (`LastInput::blur`), before its
        // handlers run. A blur is no user activity: `last_user_activity`
        // keeps its time.
        if let Some(overlay) = self.tree.overlay.as_deref_mut() {
            overlay.blurred = Some(now);
        }
        let reached = if self.input.buttons != 0 || self.input.captor.is_some() {
            self.cancel(stamp, now)
        } else {
            [None; 3]
        };
        self.cancel_keys(reached, stamp, now);
        self.unmark_owner(stamp, now);
        if self
            .popup_rules()
            .intersects(Dismiss::DEACTIVATE.with(Dismiss::KEY_ELSEWHERE))
        {
            self.blur_gate(cause, stamp, now);
        }
    }

    /// A down at `at` with a pop-up open that a press outside closes: its
    /// target (the captor, or a hit test) tested by the press gate
    /// ([`Self::press_gate`]). Out of line, so the down's arm holds no hit
    /// test of its own and the hover's stays inlined.
    #[cold]
    #[inline(never)]
    fn outside_press(&mut self, at: Point, stamp: Stamp, now: Instant) {
        let target = match self.input.captor {
            Some(captor) => Some(captor),
            None => self.hit(at),
        };
        self.press_gate(at, target, stamp, now);
        // A Dismiss handler unmounted the captor: the down is the page's.
        if self
            .input
            .captor
            .is_some_and(|captor| !self.tree.table.contains(captor))
        {
            self.end_capture(stamp, now);
        }
    }

    /// A key input ([`Input::Key`]): modifier edges take the key route
    /// with no held entry; a fresh non-modifier press runs Preempt (when
    /// `H` opts in) → Route → LastStop (when unhandled and `H` is mounted)
    /// and records its holder (or `Nobody`); repeats go directly to that
    /// holder (`H` always, route-node holders only while a fresh press
    /// would still reach them; unhandled Tab repeats still move focus);
    /// non-modifier releases always update `last_key_up` and go directly
    /// to a live recorded holder.
    #[inline(never)]
    fn key_input(&mut self, input: &Input, arena: &str, stamp: Stamp, now: Instant) {
        let Input::Key {
            key,
            code,
            pressed,
            repeat,
            modifiers,
            text,
            command,
            ..
        } = *input
        else {
            return;
        };
        // Fast release path for non-modifier keys: update `last_key_up` and
        // check `HeldKeys` before slicing `arena` or building `Event::Key`
        // (unhandled/orphan/blurred releases deliver nothing).
        if !pressed && !is_modifier(key) {
            self.input.keys.note_key_up(stamp.os);
            if self.input.keys.len != 0 {
                let id = KeyId::of(key, code);
                if let Some(i) = self.input.keys.position(id) {
                    let holder = self.input.keys.entries[i].1;
                    self.input.keys.remove(i);
                    if let Holder::Node(node) = holder
                        && self.tree.table.contains(node)
                    {
                        let event = Event::Key {
                            key,
                            pressed: false,
                            repeat: false,
                            modifiers,
                            text: "",
                            command,
                        };
                        self.deliver_held(node, &event, code, stamp, now);
                    }
                }
            }
            return;
        }
        let text = text.of(arena);
        let event = Event::Key {
            key,
            pressed,
            repeat,
            modifiers,
            text,
            command,
        };
        // Modifier keys' own edges are not presses in F-494's sense: both
        // down and up take the key route with no holder, never set key
        // modality, and never update `last_key_up` (MT-D2 §3.1).
        if is_modifier(key) {
            self.key_route(&event, code, stamp, now);
            return;
        }
        let id = KeyId::of(key, code);
        let unhandled = if !repeat {
            if self.input.keys.len != 0 {
                if let Some(i) = self.input.keys.position(id) {
                    self.input.keys.remove(i);
                }
                if self.input.keys.is_full() {
                    self.evict_held_key(stamp, now);
                }
            }
            self.input.key_modality = true;
            if self.popup_rules().contains(Dismiss::ANY_KEY) {
                self.key_gate(stamp, now);
            }
            let by = if !self.tree.table.has_hotkeys() {
                self.key_route(&event, code, stamp, now)
            } else {
                self.route_with_hotkeys(&event, code, stamp, now)
            };
            let holder = by.map_or(Holder::Nobody, Holder::Node);
            self.input.keys.push_unchecked((id, holder));
            by.is_none()
        } else if let Some(i) = self.input.keys.position(id) {
            match self.input.keys.entries[i].1 {
                Holder::Node(holder) => {
                    if self.tree.table.contains(holder)
                        && (Some(holder) == self.tree.table.hotkey_node()
                            || self.holder_takes_repeat(holder))
                    {
                        self.input.key_modality = true;
                        self.deliver_held(holder, &event, code, stamp, now);
                    }
                    false
                }
                Holder::Nobody => true,
                Holder::Blurred => false,
            }
        } else {
            true
        };
        let back = modifiers == Modifiers::SHIFT;
        if unhandled && key == Key::Named(NamedKey::Tab) && (back || modifiers.is_empty()) {
            self.input.key_modality = true;
            self.tab(back, stamp, now);
        }
    }

    /// Route a fresh non-modifier press when a `HOTKEYS` node `H` is mounted:
    /// `Pass::Preempt` (when `hotkeys_preempt`) -> `key_route` -> `Pass::LastStop`.
    #[inline(never)]
    fn route_with_hotkeys(
        &mut self,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        if self.tree.table.hotkeys_preempt()
            && let Some(h) = self.tree.table.hotkey_node()
            && self.deliver_hotkey(h, event, code, Pass::Preempt, stamp, now) == Handled::Yes
        {
            return Some(h);
        }
        self.key_route(event, code, stamp, now).or_else(|| {
            let h = self.tree.table.hotkey_node()?;
            (self.deliver_hotkey(h, event, code, Pass::LastStop, stamp, now) == Handled::Yes)
                .then_some(h)
        })
    }

    /// Evict one held key when `HeldKeys` is full and send `Event::Cancel`
    /// if a live `Node` holder was evicted (MT-D2 §3.2), with the evicted
    /// key's code when it has one: the holder can tell that press from the
    /// ones it still holds.
    #[cold]
    #[inline(never)]
    fn evict_held_key(&mut self, stamp: Stamp, now: Instant) {
        let hotkey = self.tree.table.hotkey_node();
        if let Some((evicted, id)) = self.input.keys.evict_one(hotkey)
            && self.tree.table.contains(evicted)
        {
            let code = match id {
                KeyId::Code(code) => Some(code),
                KeyId::Logical(_) => None,
            };
            self.deliver_cancel(evicted, code, stamp, now);
        }
    }

    /// Whether `holder` (a live route node holding a key's press) would
    /// still be reached by a fresh press: it is the `KEYS` captor, the
    /// focus, a `KEYS` ancestor on the focus path, or — with no focus —
    /// the key root carrying `KEYS` (MT-D2 §3.1) or the key home that may
    /// hear one ([`Lease::set_key_home`]): a node the focus left hears the
    /// release only.
    fn holder_takes_repeat(&self, holder: NodeId) -> bool {
        if self.key_captor() == Some(holder) {
            return true;
        }
        match self.tree.focus {
            Some(focus) => {
                focus == holder
                    || (has(&self.tree.table, holder, NodeFlags::KEYS)
                        && self
                            .input
                            .focus_path
                            .iter()
                            .skip(1)
                            .any(|hop| hop.node == holder))
            }
            None => {
                (self.key_root() == Some(holder) && has(&self.tree.table, holder, NodeFlags::KEYS))
                    || self.live_key_home(None) == Some(holder)
            }
        }
    }

    /// Deliver a held key's repeat or release directly to its recorded
    /// `holder` (`Pass::Direct`), honouring own-capture release if `holder`
    /// holds capture.
    ///
    /// The focus, the usual holder (typing into a field), takes its origin
    /// from the focus path's cache, refreshed if a frame moved anything
    /// (`focus_path[0]`): no ancestor walk per repeat and release. Any
    /// other holder walks its ancestors ([`Self::origin_of`]).
    pub(super) fn deliver_held(
        &mut self,
        holder: NodeId,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) {
        let cached = if self.tree.focus == Some(holder) {
            self.ensure_focus_origins();
            self.input
                .focus_path
                .first()
                .filter(|hop| hop.node == holder)
                .copied()
        } else {
            None
        };
        let hop = cached.unwrap_or_else(|| Hop {
            node: holder,
            origin: self.origin_of(holder),
        });
        let kp = KeyPass {
            pass: Pass::Direct,
            key_code: code,
        };
        let (_, ask) = self.deliver_key(hop, event, stamp, now, kp);
        if ask == Ask::Release && self.input.captor == Some(holder) {
            self.end_capture(stamp, now);
        }
    }

    /// Deliver `event` to the window's hotkey node `hotkey` on `pass`.
    fn deliver_hotkey(
        &mut self,
        hotkey: NodeId,
        event: &Event<'_>,
        code: Option<KeyCode>,
        pass: Pass,
        stamp: Stamp,
        now: Instant,
    ) -> Handled {
        // A node in a sleeping page hears none. (A hidden one still does: a
        // window's hotkeys need no layout.) The table keeps the bit, so a key
        // looks no node up for it.
        debug_assert_eq!(Some(hotkey), self.tree.table.hotkey_node());
        if self.tree.table.hotkey_asleep() {
            return Handled::No;
        }
        let hop = Hop {
            node: hotkey,
            origin: self.origin_of(hotkey),
        };
        let (handled, _) = self.deliver_key(
            hop,
            event,
            stamp,
            now,
            KeyPass {
                pass,
                key_code: code,
            },
        );
        handled
    }

    /// Deliver `Event::Cancel` directly (`Pass::Direct`) to a key holder:
    /// `code` names the one press it ends (an eviction), `None` all of the
    /// holder's presses (a blur), or one with no code.
    fn deliver_cancel(&mut self, node: NodeId, code: Option<KeyCode>, stamp: Stamp, now: Instant) {
        let hop = Hop {
            node,
            origin: self.origin_of(node),
        };
        self.deliver_key(
            hop,
            &Event::Cancel,
            stamp,
            now,
            KeyPass {
                pass: Pass::Direct,
                key_code: code,
            },
        );
    }

    /// A menu's command ([`Input::Command`]): along the key route, as a
    /// key goes. A Paste whose host read the pasteboard before a clipboard
    /// write of this window reached it (`seen` behind the window's count)
    /// carries the window's kept text in place of the read, or is refused
    /// as the host refuses a read when that text is longer than
    /// [`kui_types::PASTE_CEILING`] (a beep, not for a repeat; the text is
    /// kept; the host's commit of a composition has happened, since the
    /// host sent the Paste); one that saw the last write carries its read,
    /// and releases the kept text once the host has it ([`Event::Command`]).
    #[inline(never)]
    fn command_input(
        &mut self,
        command: Command,
        text: &str,
        seen: u32,
        repeat: bool,
        stamp: Stamp,
        now: Instant,
    ) {
        self.input.keys.note_menu_or_cmd(stamp.os);
        if command == Command::Paste {
            if seen != self.input.ime.clipboard_writes {
                if let Some(kept) = self.input.ime.clipboard.clone() {
                    if kept.len() > kui_types::PASTE_CEILING {
                        // As the host refuses it once it takes the write.
                        if !repeat {
                            self.input.flags |= INPUT_BEEP;
                        }
                        return;
                    }
                    self.route_command(command, &kept, repeat, stamp, now);
                    return;
                }
            } else if self.input.flags & INPUT_COPIED == 0 {
                // The host has the last write: the window's copy goes,
                // freed after the delivery.
                let released = self.input.ime.clipboard.take();
                self.route_command(command, text, repeat, stamp, now);
                drop(released);
                return;
            }
        }
        self.route_command(command, text, repeat, stamp, now);
    }

    /// `command` along the key route: Preempt to `H` (when `hotkeys_preempt`),
    /// then the route (Select All to a text owner, else `key_route`), then
    /// LastStop to `H`. An Undo or a Redo no node handles runs the window's
    /// app undo hub, for a held chord's repeat too ([`Self::app_undo`]),
    /// unless a modal pop-up is open over the app ([`Self::modal_open`]):
    /// the app is out of reach.
    /// One that nothing answers owes the host a beep, unless it is a
    /// repeat. A command leaves the key modality as it was, shortcut or
    /// click in the menu; a focus its handler takes is the keyboard's
    /// ([`Event::cause`]).
    fn route_command(
        &mut self,
        command: Command,
        text: &str,
        repeat: bool,
        stamp: Stamp,
        now: Instant,
    ) {
        let event = Event::Command {
            command,
            text,
            repeat,
        };
        let by = if self.tree.table.hotkeys_preempt()
            && let Some(h) = self.tree.table.hotkey_node()
            && self.deliver_hotkey(h, &event, None, Pass::Preempt, stamp, now) == Handled::Yes
        {
            Some(h)
        } else {
            let routed = match (command, self.text_owner()) {
                (Command::SelectAll, Some(owner)) => self.select_all(owner, &event, stamp, now),
                _ => self.key_route(&event, None, stamp, now),
            };
            routed.or_else(|| {
                let h = self.tree.table.hotkey_node()?;
                (self.deliver_hotkey(h, &event, None, Pass::LastStop, stamp, now) == Handled::Yes)
                    .then_some(h)
            })
        };
        if by.is_none() && (self.modal_open() || !self.app_undo(command)) && !repeat {
            self.input.flags |= INPUT_BEEP;
        }
    }

    /// Select All (`event`) at `owner`, the focus, which takes text: to the
    /// key route's captor when it takes keys and is not `owner`, then the
    /// owner's text command, then, when the owner did not handle it, the
    /// owner's ancestors with `KEYS` (passing the captor) as `event`, as
    /// the Command-A key goes on. When the captor's handler took the text
    /// away from the focus (unmounted it, or took its `TEXT_INPUT`), the
    /// rest of the key route hears `event`, as for a focus that takes none.
    /// Returns the node that handled it.
    fn select_all(
        &mut self,
        owner: NodeId,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        let captor = self.key_captor().filter(|&node| node != owner);
        // Refresh cached focus-path origins in place before the captor's
        // handler runs (it may unmount the focus; the route still walks
        // `focus_path` in place).
        self.ensure_focus_origins();
        if self.captor_handles(captor, event, None, stamp, now) {
            return captor;
        }
        if self.text_owner() != Some(owner) {
            return self.past_captor(captor, event, None, stamp, now);
        }
        self.owner_command(TextCommand::SelectAll, stamp, now)
            .or_else(|| self.keys_along(1, captor, event, None, stamp, now))
    }

    /// A pointer event at `at`: to the captor, or else to the hit target
    /// and up the hover chain, which it re-tests first.
    fn pointer_event(
        &mut self,
        event: &Event<'_>,
        at: Point,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> Outcome {
        if let Some(captor) = self.input.captor {
            if down {
                self.focus_down(Some(captor), event, stamp, now);
            }
            let hop = Hop {
                node: captor,
                origin: self.origin_of(captor),
            };
            let (handled, ask) = self.deliver(hop, event, stamp, now, down);
            return Outcome {
                target: Some(captor),
                by: (handled == Handled::Yes).then_some(captor),
                capture: None,
                release: ask == Ask::Release,
            };
        }
        self.hover(at, stamp, now);
        let target = self.input.hover.last().map(|hop| hop.node);
        if down {
            self.focus_down(target, event, stamp, now);
        }
        let mut out = Outcome {
            target,
            ..Outcome::default()
        };
        // The owner check once for the chain, not per node: a move with no
        // button held changes no text, and neither the owner nor the
        // buttons change while the handlers run (a focus they ask for
        // moves after the input). Two loops, so the one with no check pays
        // nothing per node.
        if self.input.ime_owner.is_some()
            && !(matches!(event, Event::Move { .. }) && self.input.buttons == 0)
        {
            for i in (0..self.input.hover.len()).rev() {
                let hop = self.input.hover[i];
                self.text_reached(hop.node, event);
                if self.chain_hop(hop, event, stamp, now, down, &mut out) {
                    break;
                }
            }
        } else {
            for i in (0..self.input.hover.len()).rev() {
                let hop = self.input.hover[i];
                if self.chain_hop(hop, event, stamp, now, down, &mut out) {
                    break;
                }
            }
        }
        out
    }

    /// The chain's delivery to one node, into `out`: whether the node
    /// handled the event, which ends the delivery.
    #[allow(
        clippy::inline_always,
        reason = "both chain loops in `pointer_event` keep their one call"
    )]
    #[inline(always)]
    fn chain_hop(
        &mut self,
        hop: Hop,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
        out: &mut Outcome,
    ) -> bool {
        let (handled, ask) = self.deliver_plain(hop, event, stamp, now, down);
        if ask == Ask::Capture {
            out.capture = Some(hop.node);
        }
        if handled == Handled::Yes {
            out.by = Some(hop.node);
            return true;
        }
        false
    }

    /// Apply what the handlers asked of the pointer.
    fn settle(&mut self, out: Outcome, stamp: Stamp, now: Instant) {
        if let Some(node) = out.capture
            && self.input.buttons != 0
            && self.tree.table.contains(node)
        {
            self.take_capture(node, stamp, now);
        }
        if out.release {
            self.end_capture(stamp, now);
        }
        if self.input.captor.is_some()
            && self.input.keys.passed.is_some()
            && let Some(to) = self.input.keys.passed.take()
            && self.input.buttons != 0
            && self.tree.table.contains(to)
        {
            self.take_capture(to, stamp, now);
        }
    }

    /// `from`'s handler hands the capture on to `to`
    /// ([`EventCx::pass_capture`]): kept until the event settles.
    pub(super) fn pass_capture_from(&mut self, from: NodeId, to: NodeId) -> bool {
        // A captor that unmounted (its `Leave` runs at a check that may
        // come before its capture ends) hands nothing on.
        if self.input.captor != Some(from)
            || !self.tree.table.contains(from)
            || !self.tree.table.contains(to)
        {
            return false;
        }
        self.input.keys.passed = Some(to);
        true
    }

    /// Ask for the focus to step from `from` by `step`
    /// ([`super::Lease::focus_step`]): a key's move, visible.
    pub(super) fn ask_step(&mut self, from: NodeId, step: Step) -> bool {
        let Some(to) = self.tab_pick(Some(from), step == Step::Back) else {
            return false;
        };
        self.ask_key_focus(to);
        true
    }

    /// Ask for the focus to move to `to`, as a key moves it: visible.
    pub(super) const fn ask_key_focus(&mut self, to: NodeId) {
        self.input.asked = Asked::To(to, FocusCause::Keyboard);
        self.input.armed = true;
    }

    /// `node`, mounted, asked for the capture with a button held. Out of
    /// line: a move asks for none.
    #[cold]
    #[inline(never)]
    fn take_capture(&mut self, node: NodeId, stamp: Stamp, now: Instant) {
        // A capture that begins ends the scroll in progress, whoever
        // took it; a captor that captures again begins nothing.
        let mut live = true;
        if self.input.captor != Some(node)
            && matches!(self.input.latch, Latch::To(_) | Latch::Begun { .. })
        {
            self.end_latch(stamp, now);
            // The cancel's handlers may have unmounted the node.
            live = self.tree.table.contains(node);
        }
        if live && let Some(old) = self.input.captor.replace(node).filter(|&old| old != node) {
            self.input.keys.passed = None;
            // Its up goes to the new captor: the press is over for it,
            // a later cancel of the press passes it over, and the press
            // is the new captor's (its gestures go on from there, a drag
            // after a long press starts there, and the old target's
            // unmount no longer cancels it).
            let input = &mut self.input;
            for by in [
                &mut input.pressed_by,
                &mut input.long_by,
                &mut input.drag_by,
            ] {
                if *by == Some(old) {
                    *by = None;
                }
            }
            if input.press.is_some() {
                input.press = Some(node);
            }
            if let Some(gesture) = &mut input.gesture {
                gesture.target = node;
            }
            let hop = Hop {
                node: old,
                origin: self.origin_of(old),
            };
            self.deliver(hop, &Event::Cancel, stamp, now, false);
            // The cancel's handlers may have unmounted the new captor,
            // whose press is then over: the rest of it is swallowed.
            if !self.tree.table.contains(node) {
                self.cancel(stamp, now);
            }
        }
    }

    /// The press in progress ends without its up: [`Event::Cancel`] to the
    /// captor, or else to the node that handled the press, and to the nodes
    /// that handled its long press and its drag's start; its gestures end,
    /// and the held buttons' ups are swallowed. Returns the nodes it sent
    /// the cancel to.
    fn cancel(&mut self, stamp: Stamp, now: Instant) -> [Option<NodeId>; 3] {
        // A captor that unmounted hears nothing: the node that handled the
        // press does.
        let table = &self.tree.table;
        let to = self
            .input
            .captor
            .filter(|&node| table.contains(node))
            .or(self.input.pressed_by);
        let long = self.input.long_by.take().filter(|&node| Some(node) != to);
        let drag =
            (self.input.drag_by.take()).filter(|&node| Some(node) != to && Some(node) != long);
        for node in [to, long, drag].into_iter().flatten() {
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            self.deliver(hop, &Event::Cancel, stamp, now, false);
        }
        self.input.gesture = None;
        self.input.last_click = None;
        self.input.swallow |= self.input.buttons;
        self.input.buttons = 0;
        self.input.press = None;
        self.input.pressed_by = None;
        self.end_capture(stamp, now);
        // A hovered node a `Cancel` handler unmounted hears its `Leave`
        // now.
        self.leave_gone_owed(stamp, now);
        [to, long, drag]
    }

    /// The window lost key focus: clears held modifier state, sends
    /// [`Event::Cancel`] (`Pass::Direct`) to each live node holding a key's
    /// press once (unless the pointer's cancel `reached` it), drops `Nobody`
    /// entries, and marks remaining `Node` entries `Blurred` so their repeats
    /// and release are swallowed.
    fn cancel_keys(&mut self, reached: [Option<NodeId>; 3], stamp: Stamp, now: Instant) {
        self.input.keys.clear_mods();
        // Delivering a Cancel never touches the list (only `Phases::key_input`
        // does), so it is read afresh by index around each delivery.
        for i in 0..self.input.keys.as_slice().len() {
            let held = self.input.keys.as_slice();
            let by = held[i].1;
            let first = !held[..i].iter().any(|&(_, other)| other == by);
            if let Holder::Node(node) = by
                && first
                && !reached.contains(&Some(node))
                && self.tree.table.contains(node)
            {
                self.deliver_cancel(node, None, stamp, now);
            }
        }
        self.input.keys.blur_entries();
    }

    /// End the capture, if any, and re-test the hover chain.
    fn end_capture(&mut self, stamp: Stamp, now: Instant) {
        if self.input.captor.take().is_none() {
            return;
        }
        self.input.keys.passed = None;
        match self.input.pointer {
            Some(at) => self.hover(at, stamp, now),
            None => self.leave_all(stamp, now),
        }
    }

    /// A pop-up root turning inert for its exit gives up the input it
    /// holds, as its unmount would ([`Self::check_live`]): a press or a
    /// capture in it is cancelled (its captor, else its pressed node, hears
    /// `Cancel`; a capture taken carries its press with it), a wheel
    /// sequence latched in it ends (its node hears `Cancelled`), and a
    /// focus in it goes to none when the asks are next taken
    /// ([`Asked::Retire`]), so a handler's ask, a restore and a press that
    /// focuses a node outside all win (a composition ends with the focus).
    /// A held key's up still reaches its node, and a deadline armed in it
    /// still fires.
    pub(super) fn retire_root(&mut self, root: NodeId, stamp: Stamp, now: Instant) {
        let tree = &self.tree;
        let inside = |node: NodeId| tree.logically_in(node, root);
        if self.input.press.is_some_and(inside) || self.input.captor.is_some_and(inside) {
            self.cancel(stamp, now);
        }
        let tree = &self.tree;
        if let Latch::To(node) | Latch::Begun { node, .. } = self.input.latch
            && tree.logically_in(node, root)
        {
            self.end_latch(stamp, now);
        }
        if self
            .tree
            .focus
            .is_some_and(|node| self.tree.logically_in(node, root))
            && !self.input.asked.waits()
        {
            self.input.asked = Asked::Retire;
            self.input.armed = true;
        }
    }

    /// A press whose target unmounted is cancelled; a captor that
    /// unmounted holds the pointer no longer; a focus that unmounted falls
    /// to the deepest live `FOCUSABLE` node on its last path, or to none.
    pub(super) fn check_live(&mut self, stamp: Stamp, now: Instant) {
        self.leave_gone_owed(stamp, now);
        let table = &self.tree.table;
        if self.input.press.is_some_and(|node| !table.contains(node)) {
            self.cancel(stamp, now);
        } else if self.input.captor.is_some_and(|node| !table.contains(node)) {
            self.end_capture(stamp, now);
        }
        let table = &self.tree.table;
        if self.tree.focus.is_some_and(|node| !table.contains(node)) {
            let to = self
                .input
                .focus_path
                .iter()
                .skip(1)
                .map(|hop| hop.node)
                .find(|&node| has(table, node, NodeFlags::FOCUSABLE));
            self.set_focus(to, FocusCause::Program, stamp, now);
        }
        if self.tree.table.input_sync_pending() {
            self.sync_input_table_flags(stamp, now);
        }
    }

    /// [`Self::leave_gone`] when a hovered node unmounted since the last
    /// one: two loads and a test otherwise.
    #[inline]
    pub(super) fn leave_gone_owed(&mut self, stamp: Stamp, now: Instant) {
        if self
            .tree
            .overlay
            .as_deref()
            .is_some_and(|overlay| !overlay.left_hovered.0.is_empty())
        {
            self.leave_gone(stamp, now);
        }
    }

    /// Each hovered node that unmounted since the last check hears
    /// [`Event::Leave`] from its kept body, deepest first, and the
    /// body goes back to the pool. Its node is gone: it has no size, its
    /// origin is the chain's last for it, and what it asks (a capture, the
    /// focus, a cursor, a reveal) is dropped, while what a live handler
    /// asked before the check stays; a lease call that names it is
    /// refused, and the states it made at its init are already freed, so a
    /// write to one does nothing.
    ///
    /// The `Leave` comes at the next check, not at the unmount. A check
    /// follows each delivery that can unmount: an input's whole delivery
    /// (before the focus it asked moves), each deadline, each focus move,
    /// a cancel, a wheel sequence's cancel, the dismissals and the nodes'
    /// calls (each as a group, before the focus moves), each reveal walk, each `Leave` of a hover
    /// change, and its `Enter`s (as a group); and one starts each input,
    /// each hover change, and the move of a focus asked outside any
    /// handler. A node unmounted outside any handler
    /// (by the app, or by the core at a pop-up's exit's end) hears it at
    /// the first check after: at the latest before the next input, or at
    /// the host's re-test after the next frame. A write made between the
    /// unmount and the `Leave` still sees what the node left.
    ///
    /// A `Leave` whose handler unmounts another hovered node adds it to the
    /// list, and it hears in this call; the list only takes nodes that
    /// were on the chain, which no check grows, so the call ends.
    #[cold]
    #[inline(never)]
    fn leave_gone(&mut self, stamp: Stamp, now: Instant) {
        // What the gone nodes ask through their lease (the focus) or their
        // context (a reveal) is dropped; what a live handler asked before
        // this check stays.
        let asked = self.input.asked;
        let reveal = self
            .tree
            .overlay
            .as_deref_mut()
            .and_then(|overlay| overlay.reveal.ask.take());
        let mut i = 0;
        while let Some((node, body)) = self
            .tree
            .overlay
            .as_deref_mut()
            .and_then(|overlay| overlay.left_hovered.0.get_mut(i))
        {
            let node = *node;
            let body = body.take();
            i += 1;
            // No body runs at a check: one missing went with a panic.
            let Some(mut body) = body else {
                continue;
            };
            let origin = self
                .input
                .hover
                .iter()
                .find(|hop| hop.node == node)
                .map_or(Point::ZERO, |hop| hop.origin);
            let mut cx = EventCx {
                lease: self.lease(),
                props: None,
                node,
                origin,
                size: Size::ZERO,
                stamp,
                now,
                down: false,
                ask: Ask::Nothing,
                moving_focus: false,
                focus: false,
                pass: Pass::Route,
                key_code: None,
            };
            let _ = body.event(&mut cx, &Event::Leave);
            self.tree.unseat(body);
        }
        self.input.asked = asked;
        if let Some(overlay) = self.tree.overlay.as_deref_mut() {
            overlay.left_hovered.0.clear();
            overlay.reveal.ask = reveal;
        }
    }

    /// Sync pending table-side flags affecting dispatch: `MODAL` mount focus
    /// clear and `TEXT_ENTRY`/`TEXT_INPUT` flag changes on the focused node.
    #[cold]
    #[inline(never)]
    fn sync_input_table_flags(&mut self, stamp: Stamp, now: Instant) {
        if self.tree.table.modal_clear_owed() {
            self.check_modal_focus(stamp, now);
        }
        if self.tree.table.take_text_flags_changed() {
            self.sync_focus_takes_text();
        }
    }

    /// Refresh the cached `INPUT_FOCUS_TAKES_TEXT` flag from `self.tree.focus`.
    pub(super) fn sync_focus_takes_text(&mut self) {
        let takes = self.tree.focus.is_some_and(|focus| {
            self.tree.table.node(focus).is_some_and(|node| {
                node.flags()
                    .intersects(NodeFlags::TEXT_ENTRY | NodeFlags::TEXT_INPUT)
            })
        });
        if takes {
            self.input.flags |= INPUT_FOCUS_TAKES_TEXT;
        } else {
            self.input.flags &= !INPUT_FOCUS_TAKES_TEXT;
        }
    }

    /// A [`NodeFlags::MODAL`] root mounted since the last focus check: if
    /// focus currently lies in a root below the topmost `MODAL` root, clear
    /// it (`FocusCause::Program`). A pop-up keeps the focus it took from as
    /// its return target ([`Self::restore_focus`]).
    #[cold]
    #[inline(never)]
    fn check_modal_focus(&mut self, stamp: Stamp, now: Instant) {
        self.tree.table.clear_modal_clear_owed();
        if let Some(focus) = self.tree.focus
            && self.below_modal(focus, None)
        {
            self.set_focus(None, FocusCause::Program, stamp, now);
        }
    }

    /// Whether `node` lies in a root below the topmost `MODAL` root that is
    /// not closing (inert) and not `past` (a modal pop-up closing).
    pub(super) fn below_modal(&self, node: NodeId, past: Option<NodeId>) -> bool {
        let table = &self.tree.table;
        let Some(node_root) = table.ancestors(node).last() else {
            return false;
        };
        let mut root = table.roots().last();
        while let Some(at) = root {
            if at == node_root {
                return false;
            }
            let Some(entry) = table.node(at) else {
                return false;
            };
            // A closing modal root (inert) holds nothing.
            if entry.flags().contains(NodeFlags::MODAL)
                && !entry.flags().contains(NodeFlags::INERT)
                && Some(at) != past
            {
                return true;
            }
            root = entry.prev_sibling();
        }
        false
    }

    /// After a frame that hid a node, or while the focus has no layout: a
    /// press, a capture or a wheel sequence whose node is hidden ends, and a
    /// hidden focus falls to the deepest `FOCUSABLE` ancestor that is not
    /// hidden, or to none (see the module doc). A press that became a drag
    /// (a node handled its start) goes on, and so does a wheel sequence its
    /// captor keeps: its source may hide itself while the drag lasts. A
    /// focus with no layout that awaits its first, or that an ask put on a
    /// hidden node since the last frame, is left for the re-test after the
    /// next frame. Out of line: only those re-tests reach it.
    #[cold]
    #[inline(never)]
    fn check_hidden(&mut self, stamp: Stamp, now: Instant) {
        if self.input.drag_by.is_none() {
            let tree = &self.tree;
            if self.input.press.is_some_and(|node| hidden(tree, node)) {
                self.cancel(stamp, now);
            } else if self.input.captor.is_some_and(|node| hidden(tree, node)) {
                self.end_capture(stamp, now);
            }
        }
        // The cancel's handlers may have ended the sequence, or unmounted
        // its node: an unmounted node is not hidden (`hidden` finds no
        // ancestors), and the next wheel drops it as before.
        if let Latch::To(node) | Latch::Begun { node, .. } = self.input.latch
            && (self.input.drag_by.is_none() || self.input.captor != Some(node))
            && hidden(&self.tree, node)
        {
            self.end_latch(stamp, now);
        }
        let tree = &self.tree;
        let Some(focus) = self.tree.focus else {
            return;
        };
        if tree.entries[focus.index() as usize].committed.is_some() {
            // Shown: a trust it came by is spent, or a hide in a frame
            // whose count has the same low byte would read as trusted.
            self.input.trusted = None;
            return;
        }
        if self.input.trusted == Some(self.number as u8) || !hidden(tree, focus) {
            // It awaits its first layout, or the frame that may show it:
            // the next re-test checks it again.
            self.layout.hid = true;
            return;
        }
        let to = (tree.table.ancestors(focus).skip(1))
            .find(|&node| has(&tree.table, node, NodeFlags::FOCUSABLE) && !hidden(tree, node));
        self.set_focus(to, FocusCause::Program, stamp, now);
    }

    /// A down of any button on `target` (or empty space when `None`)
    /// focuses the deepest ancestor, itself first, carrying both
    /// `FOCUSABLE` and `CLICK_FOCUS`. When none matches and the current
    /// focus carries `BLUR_OUTSIDE`, a primary down (`event`'s button)
    /// outside its subtree clears the focus (`FocusCause::Pointer`) before
    /// the down is delivered; otherwise the focus stays. Only that outside
    /// test looks at the button (MT-D2 §3.2): a secondary (two-finger) down
    /// outside opens a context menu and keeps the focus, so an entry
    /// field's draft survives it. A Control-click (primary with Control,
    /// macOS's other context-menu click) still clears it: a residual. A
    /// focus in a pop-up that this press closed is left to that close.
    fn focus_down(
        &mut self,
        target: Option<NodeId>,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
    ) {
        let table = &self.tree.table;
        let to = target.and_then(|node| {
            table
                .ancestors(node)
                .find(|&up| has(table, up, NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS))
        });
        if to.is_some() {
            self.set_focus(to, FocusCause::Pointer, stamp, now);
        } else if let Some(focused) = self.tree.focus
            && has(table, focused, NodeFlags::BLUR_OUTSIDE)
            && matches!(
                event,
                Event::Down {
                    button: Button::Primary,
                    ..
                }
            )
        {
            self.blur_outside(target, focused, stamp, now);
        }
    }

    /// Clear `focused` (`BLUR_OUTSIDE`) when `target` is empty space or lies
    /// outside `focused`'s subtree.
    #[cold]
    #[inline(never)]
    fn blur_outside(
        &mut self,
        target: Option<NodeId>,
        focused: NodeId,
        stamp: Stamp,
        now: Instant,
    ) {
        // One in a pop-up this press closed goes where that close asked.
        if self.tree.in_fading_root(focused) {
            return;
        }
        // Logical: a press in a pop-up the focus's subtree declared (a
        // combo box's list) is inside it.
        if !target.is_some_and(|node| self.tree.logically_in(node, focused)) {
            self.set_focus(None, FocusCause::Pointer, stamp, now);
            self.tree.page_focus_dropped(focused, target);
        }
    }

    /// A wheel: a wheel click by a hit test (or to the captor); a
    /// sequence's wheels to the node that took its first moving wheel, or
    /// until then by a hit test at its start, from its begun node after,
    /// or to the captor (see the module doc).
    fn wheel(&mut self, delta: Point, phase: WheelPhase, stamp: Stamp, now: Instant) {
        // The wheel's time, for a tooltip; and a blocking pop-up opened
        // since the last wheel ends the sequence in progress, as a capture
        // that begins does: a fling under a menu or a sheet stops. One
        // pointer test in a window without a cold side.
        if self.wheel_noted(now) {
            self.end_latch(stamp, now);
        }
        // A sequence in progress goes on after the pointer leaves, at the
        // last place it had: the OS sends it to the window it began in.
        let held = matches!(self.input.latch, Latch::To(_) | Latch::Begun { .. })
            && phase != WheelPhase::None
            && phase != WheelPhase::Began
            && self.input.captor.is_none();
        let Some(at) = (self.input.pointer).or(held.then_some(self.input.wheel_at)) else {
            if phase.ends() {
                self.input.latch = Latch::Open;
            } else if phase == WheelPhase::Began
                || (phase == WheelPhase::MomentumBegan && self.input.latch == Latch::Open)
            {
                // A sequence that begins with the pointer out goes
                // nowhere, though the pointer comes in during it. (Momentum
                // under a latch goes on with its sequence.)
                self.input.latch = Latch::Dropped;
            }
            return;
        };
        self.input.wheel_at = at;
        let event = Event::Wheel { at, delta, phase };
        if phase == WheelPhase::None {
            // A wheel click: hit-tested each time, or the captor's.
            let out = self.pointer_event(&event, at, stamp, now, false);
            self.settle(out, stamp, now);
            return;
        }
        let latch = if phase == WheelPhase::Began {
            Latch::Open
        } else {
            self.input.latch
        };
        if latch == Latch::Open && phase.ends() {
            // An end with no latch: no node holds its sequence, so none
            // hears it, a captor or one that comes under the pointer.
            return;
        }
        let captured = self.input.captor.is_some() && latch != Latch::Dropped;
        match latch {
            Latch::To(node) if captured => {
                // The captor's own sequence: to it, as every wheel under
                // its capture, and it may let go in its handler.
                debug_assert_eq!(self.input.captor, Some(node));
                let out = self.pointer_event(&event, at, stamp, now, false);
                self.settle(out, stamp, now);
            }
            Latch::To(node) if self.tree.table.contains(node) => {
                // To that node alone: one at its edge does not hand the
                // sequence on, and one that slides under the pointer does
                // not take it.
                let hop = Hop {
                    node,
                    origin: self.origin_of(node),
                };
                self.deliver(hop, &event, stamp, now, false);
            }
            Latch::To(_) | Latch::Dropped => {
                if !phase.ends() {
                    self.input.latch = Latch::Dropped;
                }
            }
            Latch::Open | Latch::Begun { .. } => {
                self.choose(latch, delta, phase, stamp, now);
                return;
            }
        }
        if phase.ends() {
            self.input.latch = Latch::Open;
        }
    }

    /// A wheel of a sequence that has no node yet, under `latch` (`Open`
    /// or `Begun`). It goes up from the begun node while that lives, or
    /// else to the captor or by a hit test; one that moves is cut to its
    /// dominant axis, and the node that takes it keeps the rest of the
    /// sequence, or else the innermost scroller on that axis it reached.
    /// One that does not move begins the sequence over the node it reached.
    fn choose(
        &mut self,
        latch: Latch,
        delta: Point,
        phase: WheelPhase,
        stamp: Stamp,
        now: Instant,
    ) {
        let (at, captured) = (self.input.wheel_at, self.input.captor.is_some());
        let moves = delta != Point::ZERO;
        let delta = if moves { dominant(delta) } else { delta };
        let event = Event::Wheel { at, delta, phase };
        // Where it goes: up from the node the sequence began over, to the
        // captor it began under alone (whose capture has ended), or else to
        // the captor or by a hit test.
        let reach = match latch {
            Latch::Begun { node, alone } if !captured => {
                let live = self.tree.table.contains(node);
                if !live && (alone || self.input.pointer.is_none() || phase.ends()) {
                    // The captor it began under unmounted, or the node it
                    // began over did and the pointer left: the rest goes
                    // nowhere. An end goes nowhere either, not to a node
                    // the pointer has since come over.
                    self.input.latch = if phase.ends() {
                        Latch::Open
                    } else {
                        Latch::Dropped
                    };
                    return;
                }
                // A begun node that unmounted was only the leaf under the
                // pointer: the sequence begins again by a hit test.
                match (live, alone) {
                    (false, _) => Reach::Hit,
                    (true, false) => Reach::Up(node),
                    (true, true) => Reach::Alone(node),
                }
            }
            _ => Reach::Hit,
        };
        let out = match reach {
            Reach::Up(node) => self.bubble(node, &event, stamp, now, false),
            Reach::Alone(node) => {
                let hop = Hop {
                    node,
                    origin: self.origin_of(node),
                };
                let (handled, _) = self.deliver(hop, &event, stamp, now, false);
                Outcome {
                    target: Some(node),
                    by: (handled == Handled::Yes).then_some(node),
                    ..Outcome::default()
                }
            }
            Reach::Hit => {
                let out = self.pointer_event(&event, at, stamp, now, false);
                self.settle(out, stamp, now);
                out
            }
        };
        // A captor's sequence keeps to it alone.
        let alone = captured || matches!(reach, Reach::Alone(_));
        self.input.latch = if phase.ends() {
            Latch::Open
        } else if moves {
            // No node took it: the innermost scroller on its axis that it
            // reached keeps it, every one there being at its edge. On the
            // path up from the begun node; for a captor's sequence, the
            // captor; else on the hover chain.
            let axis = if delta.x == 0.0 {
                NodeFlags::SCROLLS_Y
            } else {
                NodeFlags::SCROLLS_X
            };
            let table = &self.tree.table;
            let scrolls = |node: &NodeId| has(table, *node, NodeFlags::POINTER | axis);
            let fallback = || {
                if let Reach::Up(_) = reach {
                    self.input.path.iter().map(|hop| hop.node).find(scrolls)
                } else if alone {
                    out.target.filter(|&node| has(table, node, axis))
                } else {
                    self.input
                        .hover
                        .iter()
                        .rev()
                        .map(|hop| hop.node)
                        .find(scrolls)
                }
            };
            // With none, the rest goes nowhere.
            out.by.or_else(fallback).map_or(Latch::Dropped, Latch::To)
        } else {
            match out.target {
                Some(node) => Latch::Begun { node, alone },
                // Begun over nothing, by the fingers or as momentum of its
                // own, or over a leaf that unmounted with nothing under the
                // pointer now: no node that slides under the pointer takes
                // the rest.
                None if matches!(latch, Latch::Begun { .. })
                    || matches!(phase, WheelPhase::Began | WheelPhase::MomentumBegan) =>
                {
                    Latch::Dropped
                }
                None => Latch::Open,
            }
        };
    }

    /// The OS took the pointer, or a capture began: a sequence in progress
    /// hears `Cancelled`, its node alone, or up from the node it began
    /// over while it has none, and the rest of it goes nowhere.
    fn end_latch(&mut self, stamp: Stamp, now: Instant) {
        let (node, up) = match self.input.latch {
            Latch::To(node) => (node, false),
            Latch::Begun { node, alone } => (node, !alone),
            Latch::Open | Latch::Dropped => return,
        };
        self.input.latch = Latch::Dropped;
        if !self.tree.table.contains(node) {
            return;
        }
        let event = Event::Wheel {
            at: self.input.pointer.unwrap_or(Point::ZERO),
            delta: Point::ZERO,
            phase: WheelPhase::Cancelled,
        };
        if up {
            self.bubble(node, &event, stamp, now, false);
        } else {
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            self.deliver(hop, &event, stamp, now, false);
        }
        // A hovered node a `Cancelled` handler unmounted hears its `Leave`
        // now, in a re-test or a pop-up's exit too.
        self.leave_gone_owed(stamp, now);
    }

    /// A press's first down on `target`: its click count, and its long
    /// press armed when a node on the hover chain has `GESTURES`. Out of
    /// line: once per press, and its deadline math kept out of the
    /// dispatch loop the moves run through.
    #[inline(never)]
    fn arm(&mut self, button: Button, at: Point, target: Option<NodeId>, stamp: Stamp) {
        (self.input.long_by, self.input.drag_by) = (None, None);
        self.input.armed = true;
        if target.is_none() {
            // A press on nothing ends the click count.
            self.input.last_click = None;
        }
        self.input.gesture = target.map(|target| {
            let count = self
                .input
                .last_click
                .filter(|last| {
                    last.target == target
                        && last.button == button
                        && stamp.os.saturating_duration_since(last.up) <= CLICK_GAP
                        && !past_slop(last.at, at)
                })
                .map_or(1, |last| last.count + 1);
            let table = &self.tree.table;
            let gestures = |hop: &Hop| has(table, hop.node, NodeFlags::GESTURES);
            let long = self.input.hover.iter().any(gestures);
            Gesture {
                button,
                target,
                at,
                count,
                long_at: long.then(|| stamp.os + LONG_PRESS),
                dragging: false,
                longed: false,
            }
        });
    }

    /// A move to `at` past the press's slop starts its drag: `DragStart`
    /// to its target, then up its `POINTER` ancestors.
    fn drag(&mut self, at: Point, stamp: Stamp, now: Instant) {
        let Some(gesture) = self.input.gesture.as_mut() else {
            return;
        };
        if gesture.dragging || !past_slop(gesture.at, at) {
            return;
        }
        gesture.dragging = true;
        gesture.long_at = None;
        let (target, button, from) = (gesture.target, gesture.button, gesture.at);
        let out = self.bubble(
            target,
            &Event::DragStart { button, from, at },
            stamp,
            now,
            true,
        );
        self.input.drag_by = out.by;
        self.settle(out, stamp, now);
    }

    /// The up of the press's button at `at`: a click when the hover target
    /// is the press's and it neither dragged nor long-pressed.
    fn click(
        &mut self,
        button: Button,
        at: Point,
        modifiers: Modifiers,
        stamp: Stamp,
        now: Instant,
    ) {
        let Some(gesture) = self.input.gesture.filter(|g| g.button == button) else {
            return;
        };
        self.input.gesture = None;
        (self.input.long_by, self.input.drag_by) = (None, None);
        self.input.last_click = None;
        let target = gesture.target;
        // While a captor still holds the pointer (another button is down)
        // the hover chain is the one frozen at the capture.
        if gesture.dragging
            || gesture.longed
            || self.input.hover.last().map(|hop| hop.node) != Some(target)
        {
            return;
        }
        self.input.last_click = Some(LastClick {
            target,
            button,
            at: gesture.at,
            up: stamp.os,
            count: gesture.count,
        });
        let count = gesture.count;
        let event = Event::Click {
            button,
            at,
            count,
            modifiers,
        };
        self.bubble(target, &event, stamp, now, false);
    }

    /// `event` to `target`, then up its ancestors with `POINTER` until one
    /// handles it (`down`: a handler may capture).
    fn bubble(
        &mut self,
        target: NodeId,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> Outcome {
        fill_path(&self.tree, target, &mut self.input.path);
        self.along(NodeFlags::POINTER, event, stamp, now, down)
    }

    /// `event` along the gesture path: to its first node, then to each
    /// later one with `flag`, until one handles it.
    fn along(
        &mut self,
        flag: NodeFlags,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> Outcome {
        let mut out = Outcome {
            target: self.input.path.first().map(|hop| hop.node),
            ..Outcome::default()
        };
        for i in 0..self.input.path.len() {
            let hop = self.input.path[i];
            if i > 0 && !has(&self.tree.table, hop.node, flag) {
                continue;
            }
            let (handled, ask) = self.deliver(hop, event, stamp, now, down);
            if ask == Ask::Capture {
                out.capture = Some(hop.node);
            }
            if handled == Handled::Yes {
                out.by = Some(hop.node);
                break;
            }
        }
        out
    }

    /// Move the focus to `to`: the framework's unmark to the node that had
    /// it when it took text, `FocusLost` to it, then `FocusGained` to `to`,
    /// moved `by`, visible by its rule (see [`Event::FocusGained`]); then
    /// the text owner is followed (`ime`).
    fn set_focus(&mut self, to: Option<NodeId>, by: FocusCause, stamp: Stamp, now: Instant) {
        let from = self.tree.focus;
        // A focus scope hands the focus on to one of its members.
        let to = to.map(|node| self.tree.scope_target(node));
        if from == to {
            return;
        }
        // The modal trap: while a `MODAL` root is up, nothing below the
        // topmost one takes the focus. One count without one. A focus that
        // unmounted, whose fallback is below, goes to none instead.
        let mut to = to;
        if let Some(node) = to
            && self.tree.table.has_modal()
            && self.below_modal(node, None)
        {
            if from.is_none_or(|from| self.tree.table.contains(from)) {
                return;
            }
            to = None;
        }
        // A fading pop-up takes no focus (a restore, a lease's ask, Tab):
        // one count when none fades. A focus leaving a fading or gone node
        // for one goes to none instead.
        if let Some(node) = to
            && self.tree.in_fading_root(node)
        {
            if from.is_none_or(|from| {
                self.tree.table.contains(from) && !self.tree.in_fading_root(from)
            }) {
                return;
            }
            to = None;
        }
        // The focus moves: a close's restore still waiting is dropped (a
        // press focused a field outside the closed pop-up). A waiting
        // retire stays: it moves nothing once taken ([`Asked::Retire`]).
        if matches!(self.input.asked, Asked::Restore(_)) {
            self.input.asked = Asked::No;
        }
        // A focus on a node ends the place a close kept for Tab.
        if to.is_some() {
            self.tree.drop_tab_place();
        }
        if let (Some(from), Some(to)) = (from, to)
            && self.popup_rules().contains(Dismiss::FOCUS_OUT)
        {
            self.focus_gate(from, to);
        }
        if let Some(from) = from {
            self.unmark_owner(stamp, now);
            self.tree.scope_focus_left(from, to);
            self.tree.page_focus_left(from, to);
        }
        let visible = match by {
            FocusCause::Keyboard => true,
            FocusCause::Pointer => false,
            FocusCause::Program => self.input.key_modality,
        };
        // A focus event's handler cannot ask, through its lease either.
        let asked = self.input.asked;
        self.tree.focus = to;
        // The Builds that read the focused child, before any handler runs
        // (`BuildCx::focused_child`): one test with none.
        if self.tree.reads_focus {
            self.tree.focus_moved();
        }
        // The Edit menu follows the focused field's report (design 1.12 §3.3).
        self.marks.commands.focus_moved();
        // The focus events below read the new focus's text flags
        // (`EventCx::focus_takes_text`), as they read the new focus (F-646).
        self.sync_focus_takes_text();
        // A focus with no layout (it awaits its first, or it is hidden on
        // trust) is checked at each re-test until it has one.
        if to.is_some_and(|node| self.tree.entries[node.index() as usize].committed.is_none()) {
            self.layout.hid = true;
        }
        self.input.trusted = None;
        self.input.focus_path.clear();
        self.input.flags &= !INPUT_FOCUS_ORIGINS_STALE;
        if let Some(node) = from {
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            self.deliver(hop, &Event::FocusLost, stamp, now, false);
        }
        if let Some(node) = to {
            // `to` may have unmounted in the `FocusLost` handler: an empty
            // path, and the fallback at the next check.
            self.fill_focus_path(node);
            if let Some(&hop) = self.input.focus_path.first() {
                let gained = Event::FocusGained { by, visible };
                self.deliver(hop, &gained, stamp, now, false);
            }
        }
        // A key's move shows the new focus in what scrolls around it
        // (F-925); a pointer's is under the pointer, a program's stays
        // where it is. A reveal's handler cannot ask the focus either.
        if let Some(o) = self.tree.overlay.as_mut()
            && o.reveal.focus
        {
            o.reveal.focus = false;
        }
        if by == FocusCause::Keyboard {
            self.reveal_focus(stamp, now);
        }
        self.input.asked = asked;
        // Again after the handlers, which may have unmounted `to`.
        self.sync_focus_takes_text();
        self.follow_owner();
        // A hovered node a focus or reveal handler unmounted hears its
        // `Leave` now.
        self.leave_gone_owed(stamp, now);
    }

    /// Reveal the focus in the scrolls around it: at once on its layout, or
    /// at the re-test that gives it one. Nothing scrolls around it: one test
    /// of each ancestor's flags.
    fn reveal_focus(&mut self, stamp: Stamp, now: Instant) {
        let Some(node) = self.tree.focus else {
            return;
        };
        let scrolls = NodeFlags::SCROLLS_X | NodeFlags::SCROLLS_Y;
        let table = &self.tree.table;
        if !self.input.focus_path.iter().skip(1).any(|hop| {
            table
                .node(hop.node)
                .is_some_and(|n| n.flags().intersects(scrolls))
        }) {
            return;
        }
        let index = node.index() as usize;
        if self.tree.entries[index].committed.is_none() {
            self.tree
                .overlay
                .get_or_insert_with(Box::default)
                .reveal
                .focus = true;
            return;
        }
        self.ensure_focus_origins();
        let Some(&hop) = self.input.focus_path.first() else {
            return;
        };
        // A rect its `FocusGained` handler asked for, or the whole node.
        let own =
            (self.tree.overlay.as_mut()).and_then(|o| o.reveal.ask.take_if(|ask| ask.0 == node));
        let (at, size) = match own {
            Some((_, at, size)) => (Point::new(hop.origin.x + at.x, hop.origin.y + at.y), size),
            None => (hop.origin, rect_size(&self.tree.rects[index])),
        };
        self.reveal_walk(true, at, size, stamp, now);
    }

    /// [`Event::Reveal`] for the rect at `at` (from the window's origin),
    /// `size` big, to the ancestors that scroll on the focus path (`focus`)
    /// or on the reveal's own path, nearest first: until one answers
    /// [`Handled::Yes`] with no rect handed on. A handler that hands one on
    /// ([`EventCx::reveal`]) has the walk go on from its parent with it. An
    /// ask of another node's that waits is kept for its own walk.
    #[cold]
    #[inline(never)]
    fn reveal_walk(&mut self, focus: bool, at: Point, size: Size, stamp: Stamp, now: Instant) {
        let scrolls = NodeFlags::SCROLLS_X | NodeFlags::SCROLLS_Y;
        let held = self.tree.overlay.as_mut().and_then(|o| o.reveal.ask.take());
        let (mut at, mut size) = (at, size);
        let mut i = 1;
        while let Some(hop) = self.reveal_hop(focus, i) {
            i += 1;
            if !self
                .tree
                .table
                .node(hop.node)
                .is_some_and(|n| n.flags().intersects(scrolls))
            {
                continue;
            }
            let (handled, _) = self.deliver(hop, &Event::Reveal { at, size }, stamp, now, false);
            let on = (self.tree.overlay.as_mut())
                .and_then(|o| o.reveal.ask.take())
                .filter(|&(node, ..)| node == hop.node);
            match on {
                Some((_, a, s)) => {
                    (at, size) = (Point::new(hop.origin.x + a.x, hop.origin.y + a.y), s);
                }
                None if handled == Handled::Yes => break,
                None => {}
            }
        }
        if held.is_some()
            && let Some(o) = self.tree.overlay.as_mut()
        {
            o.reveal.ask = held;
        }
    }

    /// The `i`th hop of a reveal's walk: on the focus path (`focus`) or on
    /// the reveal's own path.
    fn reveal_hop(&self, focus: bool, i: usize) -> Option<Hop> {
        if focus {
            self.input.focus_path.get(i).copied()
        } else {
            let o = self.tree.overlay.as_ref()?;
            o.reveal.path.get(i).copied()
        }
    }

    /// Walk an [`EventCx::reveal`] asked outside a walk, from its node's
    /// parent up. Out of line: one load when none waits.
    #[inline]
    fn take_reveal_ask(&mut self, now: Instant) {
        if self
            .tree
            .overlay
            .as_ref()
            .is_some_and(|o| o.reveal.ask.is_some())
        {
            self.walk_reveal_ask(now);
        }
    }

    #[cold]
    #[inline(never)]
    fn walk_reveal_ask(&mut self, now: Instant) {
        let Some(overlay) = self.tree.overlay.as_mut() else {
            return;
        };
        let Some((node, at, size)) = overlay.reveal.ask.take() else {
            return;
        };
        // Gone, or not laid out yet: nothing to show.
        if !self.tree.table.contains(node)
            || self.tree.entries[node.index() as usize].committed.is_none()
        {
            return;
        }
        let mut path = std::mem::take(&mut overlay.reveal.path);
        fill_path(&self.tree, node, &mut path);
        // The ask is in the node's coordinates: from the window's origin now.
        let at = path.first().map_or(at, |hop| {
            Point::new(hop.origin.x + at.x, hop.origin.y + at.y)
        });
        if let Some(o) = self.tree.overlay.as_mut() {
            o.reveal.path = path;
        }
        // A reveal's handler cannot ask the focus.
        let asked = self.input.asked;
        self.reveal_walk(false, at, size, Stamp::at(now), now);
        self.input.asked = asked;
        // A hovered node a reveal's handler unmounted hears its `Leave` now.
        self.leave_gone_owed(Stamp::at(now), now);
    }

    /// A key's focus that waited for its first layout: revealed now that it
    /// has one ([`Self::reveal_focus`]).
    #[cold]
    #[inline(never)]
    fn reveal_waiting_focus(&mut self, stamp: Stamp, now: Instant) {
        let Some(node) = self.tree.focus else {
            if let Some(o) = self.tree.overlay.as_mut() {
                o.reveal.focus = false;
            }
            return;
        };
        if self.tree.entries[node.index() as usize].committed.is_none() {
            return;
        }
        if let Some(o) = self.tree.overlay.as_mut() {
            o.reveal.focus = false;
        }
        self.fill_focus_path(node);
        let asked = self.input.asked;
        self.reveal_focus(stamp, now);
        self.input.asked = asked;
        // A hovered node a `Reveal` handler unmounted hears its `Leave`
        // now, also in a re-test whose captor keeps the chain from its own
        // check.
        self.leave_gone_owed(stamp, now);
    }

    /// Rebuild the focus path from `node` and mark its origins fresh.
    fn fill_focus_path(&mut self, node: NodeId) {
        fill_path(&self.tree, node, &mut self.input.focus_path);
        self.input.flags &= !INPUT_FOCUS_ORIGINS_STALE;
    }

    /// Ensure cached `focus_path` origins reflect the latest layout/scroll.
    #[inline]
    pub(super) fn ensure_focus_origins(&mut self) {
        if self.input.flags & INPUT_FOCUS_ORIGINS_STALE != 0 {
            self.refresh_focus_origins();
        }
    }

    /// Recompute `focus_path` origins in place after a frame that moved
    /// nodes or changed child offsets. Cold: steady typing never runs this.
    #[cold]
    #[inline(never)]
    fn refresh_focus_origins(&mut self) {
        self.input.flags &= !INPUT_FOCUS_ORIGINS_STALE;
        let mut origin = Point::ZERO;
        for hop in self.input.focus_path.iter_mut().rev() {
            debug_assert!(self.tree.table.contains(hop.node));
            let [x, y, ..] = self.tree.rects[hop.node.index() as usize];
            origin = Point::new(origin.x + x, origin.y + y);
            hop.origin = origin;
            origin = child_origin(&self.tree.child_offsets, hop.node, origin);
        }
    }

    /// Re-test the hover chain at `at`: `Leave` to the nodes that left it,
    /// deepest first, then `Enter` to those that joined, shallowest first.
    fn hover(&mut self, at: Point, stamp: Stamp, now: Instant) {
        // The gone nodes leave first: a node that joins hears its `Enter`
        // after every node that left.
        self.leave_gone_owed(stamp, now);
        self.test(at);
        let common = self
            .input
            .hover
            .iter()
            .zip(&self.input.next)
            .take_while(|(old, new)| old.node == new.node)
            .count();
        // An enter and a leave change no text: no owner check. A hovered
        // node a `Leave` handler unmounts hears its own next, from the
        // chain that still holds its origin: deepest first, before any
        // `Enter`.
        for i in (common..self.input.hover.len()).rev() {
            let hop = self.input.hover[i];
            self.deliver_hover(hop, &Event::Leave, stamp, now, false);
            self.leave_gone_owed(stamp, now);
        }
        let entered = common < self.input.next.len();
        for i in common..self.input.next.len() {
            let hop = self.input.next[i];
            self.deliver_hover(hop, &Event::Enter, stamp, now, true);
        }
        std::mem::swap(&mut self.input.hover, &mut self.input.next);
        self.input.asks = self.input.next_asks;
        // A joining node an `Enter` handler unmounted hears its `Leave`
        // before the input goes on.
        if entered {
            self.leave_gone_owed(stamp, now);
        }
    }

    /// Ask for the cursor at the pointer, while it is in the window: the
    /// captor first, then the hover chain deepest first, each only with
    /// `CURSOR`, the first answer winning, and the default with none; owe
    /// it when it changed.
    fn ask_cursor(&mut self) {
        let Some(at) = self.input.pointer else {
            return;
        };
        let captor = self.input.captor.map(|node| Hop {
            node,
            origin: self.origin_of(node),
        });
        let icon = if captor.is_none() && !self.input.asks {
            CursorIcon::Default
        } else {
            captor
                .iter()
                .chain(self.input.hover.iter().rev())
                .find_map(|&hop| self.cursor_of(hop, at))
                .unwrap_or_default()
        };
        if icon != self.input.cursor {
            self.input.cursor = icon;
            self.input.cursor_owed = true;
        }
    }

    /// `hop`'s answer for the cursor at `at`, in its own coordinates, if it
    /// has `CURSOR`.
    fn cursor_of(&self, hop: Hop, at: Point) -> Option<CursorIcon> {
        if !has(&self.tree.table, hop.node, NodeFlags::CURSOR) {
            return None;
        }
        let index = hop.node.index() as usize;
        let body = self.tree.bodies[index].as_ref()?;
        let cx = CursorCx::of(
            hop.node,
            rect_size(&self.tree.rects[index]),
            at - hop.origin,
        );
        body.cursor(&cx)
    }

    /// `Leave` to the whole chain, deepest first, and empty it.
    fn leave_all(&mut self, stamp: Stamp, now: Instant) {
        self.leave_gone_owed(stamp, now);
        // A leave changes no text: no owner check. A hovered node a `Leave`
        // handler unmounts hears its own next, deepest first.
        for i in (0..self.input.hover.len()).rev() {
            let hop = self.input.hover[i];
            self.deliver_hover(hop, &Event::Leave, stamp, now, false);
            self.leave_gone_owed(stamp, now);
        }
        self.input.hover.clear();
    }

    /// The key route, which a fresh key press, modifier edge, or menu
    /// command takes: first to the captor when it has `KEYS`; unless it
    /// handled the event, to the focused node, then up its ancestors with
    /// `KEYS` in place until one handles it, passing the captor; with no
    /// focus, to the key home ([`Lease::set_key_home`]) when it may hear
    /// one, then to the last root with `KEYS` unless that is the captor. A
    /// captor that does not handle the event (a body's default) passes it
    /// on. Returns the node that handled it.
    pub(super) fn key_route(
        &mut self,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        let captor = self.key_captor();
        // Refresh cached focus-path origins in place if a frame moved or
        // scrolled anything since `set_focus` (before the captor's handler
        // runs, in case it unmounts the focus).
        self.ensure_focus_origins();
        if self.captor_handles(captor, event, code, stamp, now) {
            return captor;
        }
        self.past_captor(captor, event, code, stamp, now)
    }

    /// The captor, when it takes keys.
    fn key_captor(&self) -> Option<NodeId> {
        (self.input.captor).filter(|&node| has(&self.tree.table, node, NodeFlags::KEYS))
    }

    /// `event` to `captor`, when there is one, at its origin: whether it
    /// handled it. Honours own-capture release (`EventCx::release`) if
    /// `captor` still holds the capture.
    fn captor_handles(
        &mut self,
        captor: Option<NodeId>,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> bool {
        captor.is_some_and(|node| {
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            let kp = KeyPass {
                pass: Pass::Route,
                key_code: code,
            };
            let (handled, ask) = self.deliver_key(hop, event, stamp, now, kp);
            if ask == Ask::Release && self.input.captor == Some(node) {
                self.end_capture(stamp, now);
            }
            handled == Handled::Yes
        })
    }

    /// The key route after the captor (`heard`, which passed `event` on):
    /// the focus path walked in place, or with no focus the key home
    /// ([`Lease::set_key_home`]) when it may hear one, then the last root
    /// with `KEYS` or `MODAL` (delivering only when it carries `KEYS`, and
    /// not when it is the captor or the key home). Returns the node that
    /// handled it.
    fn past_captor(
        &mut self,
        heard: Option<NodeId>,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        if self.tree.focus.is_some() {
            return self.keys_along(0, heard, event, code, stamp, now);
        }
        self.unfocused_route(heard, event, code, stamp, now)
    }

    /// [`Self::past_captor`] with no focus: the key home, then the last
    /// root with `KEYS`. Out of line, so the focused route keeps its own
    /// size.
    #[inline(never)]
    fn unfocused_route(
        &mut self,
        heard: Option<NodeId>,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        let kp = KeyPass {
            pass: Pass::Route,
            key_code: code,
        };
        // With no focus the key home hears it first (F-932), then the last
        // root with `KEYS`.
        let home = self.live_key_home(heard);
        if let Some(node) = home {
            // Not a root, as the key root is: its origin is walked.
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            let (handled, _) = self.deliver_key(hop, event, stamp, now, kp);
            if handled == Handled::Yes {
                return Some(node);
            }
        }
        let node = self.key_root().filter(|&node| {
            Some(node) != heard
                && Some(node) != home
                && has(&self.tree.table, node, NodeFlags::KEYS)
        })?;
        let hop = Hop {
            node,
            origin: Point::ZERO,
        };
        let (handled, _) = self.deliver_key(hop, event, stamp, now, kp);
        (handled == Handled::Yes).then_some(node)
    }

    /// An event on the key route along `focus_path` in place from index
    /// `from`: to its first node (when `from` is 0), then to each later one
    /// with `KEYS`, until one handles it, passing `heard` (the captor,
    /// which heard it first). Returns the node that handled it.
    fn keys_along(
        &mut self,
        from: usize,
        heard: Option<NodeId>,
        event: &Event<'_>,
        code: Option<KeyCode>,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        let kp = KeyPass {
            pass: Pass::Route,
            key_code: code,
        };
        // By index, read again each turn: a handler may move the focus,
        // which refills the path, so a shorter one ends the walk.
        for i in from.. {
            let Some(&hop) = self.input.focus_path.get(i) else {
                break;
            };
            if Some(hop.node) == heard
                || (i > 0 && !has(&self.tree.table, hop.node, NodeFlags::KEYS))
            {
                continue;
            }
            let (handled, ask) = self.deliver_key(hop, event, stamp, now, kp);
            if ask == Ask::Release && self.input.captor == Some(hop.node) {
                self.end_capture(stamp, now);
            }
            if handled == Handled::Yes {
                return Some(hop.node);
            }
        }
        None
    }

    /// How many keys are held, and the room their list has (inline, so
    /// always [`KEYS_HELD`]).
    #[cfg(test)]
    pub(in crate::phase) fn keys_held(&self) -> (usize, usize) {
        (
            self.input.keys.as_slice().len(),
            self.input.keys.entries.len(),
        )
    }

    /// Exact byte size of `HeldKeys` (boxed in `InputState`).
    #[cfg(test)]
    pub(in crate::phase) const fn held_keys_size() -> usize {
        size_of::<HeldKeys>()
    }

    /// The key home that hears a key with no focus ([`Lease::set_key_home`]):
    /// the newest named that may hear one, unless that is `heard` (the
    /// captor, which heard it first): then none, and no older one either, so
    /// a press and its repeats name the same node. One load when none is
    /// named, two once the window's cold side exists; it runs only on the
    /// no-focus branch.
    pub(super) fn live_key_home(&self, heard: Option<NodeId>) -> Option<NodeId> {
        let homes = self.tree.key_homes()?;
        homes
            .newest_first()
            .find(|&node| self.may_hear_keys(node))
            .filter(|&node| Some(node) != heard)
    }

    /// Whether the key home `node` may hear a key: mounted with `KEYS`, its
    /// root taking keys ([`Self::root_refuses_keys`]), and shown (not
    /// hidden or asleep).
    fn may_hear_keys(&self, node: NodeId) -> bool {
        has(&self.tree.table, node, NodeFlags::KEYS)
            && !self.root_refuses_keys(node)
            && !hidden(&self.tree, node)
    }

    /// Whether `node`'s root is closing (inert), or lies below a root that
    /// is not closing and carries `KEYS` or `MODAL`: a modal root, or a
    /// pop-up root that takes keys, which hears a key first, as it does
    /// with no key home. A walk down the roots above it.
    fn root_refuses_keys(&self, node: NodeId) -> bool {
        let table = &self.tree.table;
        let Some(own) = table.ancestors(node).last() else {
            return true;
        };
        let mut root = table.roots().last();
        while let Some(at) = root {
            let Some(entry) = table.node(at) else {
                return true;
            };
            let closing = entry.flags().contains(NodeFlags::INERT);
            if at == own {
                return closing;
            }
            if !closing && entry.flags().intersects(NodeFlags::KEYS | NodeFlags::MODAL) {
                return true;
            }
            root = entry.prev_sibling();
        }
        true
    }

    /// The last root with `KEYS` or `MODAL`.
    fn key_root(&self) -> Option<NodeId> {
        let table = &self.tree.table;
        let mut root = table.roots().last();
        while let Some(node) = root {
            let entry = table.node(node)?;
            if entry.flags().intersects(NodeFlags::KEYS | NodeFlags::MODAL)
                && !entry.flags().contains(NodeFlags::INERT)
            {
                return Some(node);
            }
            root = entry.prev_sibling();
        }
        None
    }

    /// Tab: the focus to the next `FOCUSABLE` node in tree order within
    /// the focused node's root, or the previous one when `back`, passing
    /// nodes laid out at zero size and hidden ones, wrapping once. With no
    /// focus: the first, or last, in the last root with `KEYS`, or else in
    /// the window's first root.
    ///
    /// The scan takes every node with no layout as a stop ([`tab_stop`]),
    /// as it did before hidden nodes were passed, so its loop tests no more
    /// than that (a test for hidden in the loop cost the `core/focus_1k`
    /// workload 8 % more instructions a frame, F-619). Only its pick is
    /// tested ([`Self::tab_settle`]): a hidden pick (one a parent's run
    /// passed over, or one under such a node: Tab into a tab's hidden page)
    /// asks for a second scan that passes every hidden node. Both pick the
    /// same node whenever the pick stands (`scope`'s `tab_settle`), since
    /// the second scan's stops are the first's less the hidden ones and the
    /// scopes with no member, in another order only under a container with
    /// an order of its own.
    ///
    /// From a focus scope's member that takes text, Tab steps among the
    /// scope's members first ([`Self::tab_in_scope`]): the text keeps the
    /// arrows the scope steps with.
    ///
    /// With no focus after a pop-up's close that gave it to no node, Tab
    /// counts from the place that close kept ([`Self::kept_tab_from`]).
    #[inline(never)]
    fn tab(&mut self, back: bool, stamp: Stamp, now: Instant) {
        let focus = self.tree.focus;
        // From a scope's member that takes text, the scope's next member
        // first: the arrows are the text's (F-969).
        let step = match focus {
            Some(focus)
                if self.input.flags & INPUT_FOCUS_TAKES_TEXT != 0
                    && (self.tree.table.node(focus))
                        .is_some_and(|node| node.flags().contains(NodeFlags::IN_SCOPE)) =>
            {
                self.tab_in_scope(focus, back)
            }
            _ => None,
        };
        let from = focus.or_else(|| self.kept_tab_from(back));
        let to = step.or_else(|| self.tab_pick(from, back));
        if to.is_some() {
            self.set_focus(to, FocusCause::Keyboard, stamp, now);
        }
    }

    /// The node Tab counts from with no focus, `back` or not, when a
    /// pop-up's close kept a place ([`Tree::keep_tab_place`]) in the root
    /// Tab starts in: none otherwise (a pop-up that takes keys opened
    /// since, a modal root, a place gone), and Tab starts at the first
    /// stop, or the last. The place's nearest level still mounted counts:
    /// its node itself; else, under it, the gap the level below left,
    /// before that level's next sibling: forward from the node before the
    /// gap (that sibling's previous one's last descendant, or the parent),
    /// back from the node after it (that sibling, or what follows the
    /// parent's subtree; none at the root's end, the last stop's place
    /// too).
    #[cold]
    #[inline(never)]
    fn kept_tab_from(&self, back: bool) -> Option<NodeId> {
        let place = self.tree.tab_from()?;
        let table = &self.tree.table;
        let start = self.key_root().unwrap_or(self.root);
        let parent_of = |node: NodeId| table.node(node).and_then(NodeRef::parent);
        let last_of = |node: NodeId| {
            table
                .preorder(node)
                .and_then(Iterator::last)
                .unwrap_or(node)
        };
        // The next sibling of the level below, once that level is gone.
        let mut gone_next = None;
        for (k, level) in place.levels.iter().enumerate() {
            let (node, next) = (*level)?;
            if !table.contains(node) {
                gone_next = next;
                continue;
            }
            if table.ancestors(node).last() != Some(start) {
                return None;
            }
            if k == 0 {
                return Some(node);
            }
            let next = gone_next.filter(|&next| parent_of(next) == Some(node));
            return if back {
                next.or_else(|| {
                    table
                        .ancestors(node)
                        .take_while(|&up| up != start)
                        .find_map(|up| table.node(up).and_then(NodeRef::next_sibling))
                })
            } else {
                Some(match next {
                    Some(next) => table
                        .node(next)
                        .and_then(NodeRef::prev_sibling)
                        .map_or(node, last_of),
                    None => last_of(node),
                })
            };
        }
        None
    }

    /// Tab's pick from `focus` (see [`Self::tab`]).
    fn tab_pick(&self, focus: Option<NodeId>, back: bool) -> Option<NodeId> {
        let table = &self.tree.table;
        let root = match focus {
            Some(node) => table.ancestors(node).last()?,
            None => self.key_root().unwrap_or(self.root),
        };
        let order = table.preorder(root)?;
        // From inside a focus scope, Tab counts from the scope.
        let focus = focus.map(|node| self.tree.tab_place(node));
        let skip = self.tab_skip();
        let to = if back {
            // The last stop before the focus; with none before it (or no
            // focus), the last of all.
            let mut order = order;
            let (mut before, mut past) = (None, false);
            for node in order.by_ref() {
                if Some(node) == focus {
                    past = true;
                    break;
                }
                if stops(table, node, skip) && tab_stop(&self.tree, node) {
                    before = Some(node);
                }
            }
            if past && before.is_none() {
                for node in order {
                    if stops(table, node, skip) && tab_stop(&self.tree, node) {
                        before = Some(node);
                    }
                }
            }
            before
        } else {
            let mut first = None;
            // With no focus, the first stop is the pick: the scan ends there.
            let mut past = focus.is_none();
            let mut after = None;
            for node in order {
                if Some(node) == focus {
                    past = true;
                } else if (past || first.is_none())
                    // Before the focus only the first stop counts: the
                    // others are passed untested.
                    && stops(table, node, skip)
                    && tab_stop(&self.tree, node)
                {
                    if past {
                        after = Some(node);
                        break;
                    }
                    first = Some(node);
                }
            }
            after.or(first)
        };
        self.tab_settle(to?, (root, focus), back)
    }

    /// A hit test at `at` into the next chain: the roots in turn (see the
    /// module doc) until one yields a target, on hit indexes kept against
    /// the last frame. Always inlined, so the hover's copy keeps the code
    /// it had before the press gate's call (`press_gate`) was added.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn test(&mut self, at: Point) {
        self.keep_hits();
        self.visits.hit_test();
        self.input.next.clear();
        self.input.next_asks = false;
        for overlay in [true, false] {
            let mut root = self.tree.table.roots().last();
            while let Some(node) = root {
                let Some(entry) = self.tree.table.node(node) else {
                    break;
                };
                root = entry.prev_sibling();
                // A dismissed pop-up's root, inert, is skipped. Only a
                // pop-up's root turns inert, and it is an overlay root, so
                // the test is in the overlay pass alone, on its roots.
                if entry.flags().contains(NodeFlags::OVERLAY) == overlay
                    && !(overlay && self.inert_root(entry.flags()))
                    && self.scan(node, at)
                {
                    return;
                }
            }
        }
    }

    /// Whether a root with `flags` is a dismissed pop-up's, which no hit
    /// reaches.
    #[inline]
    fn inert_root(&self, flags: NodeFlags) -> bool {
        flags.contains(NodeFlags::INERT) && !self.popup_planted(Planted::ClosingTakesHits)
    }

    /// Search `root`'s subtree for the target at `at`, each level by its
    /// index or by the scan: true, with the chain in `next`, when it yields
    /// one.
    fn scan(&mut self, root: NodeId, at: Point) -> bool {
        let Self {
            tree,
            input,
            visits,
            ..
        } = self;
        let Tree {
            table,
            rects,
            child_offsets,
            hits,
            ..
        } = &*tree;
        let InputState {
            levels,
            next,
            next_asks,
            stack,
            ..
        } = input;
        levels.clear();
        stack.clear();
        let Some(origin) = inside(rects, visits, root, Point::ZERO, at) else {
            return false;
        };
        let Some(entry) = table.node(root) else {
            return false;
        };
        let children_origin = child_origin(child_offsets, root, origin);
        let cursor = hits.cursor(root, entry.children().last(), children_origin, at, stack);
        levels.push(Level {
            node: root,
            origin,
            children_origin,
            cursor,
        });
        loop {
            let Some(top) = levels.last_mut() else {
                return false;
            };
            let found = hits.next_hit(
                &mut top.cursor,
                top.children_origin,
                at,
                table,
                rects,
                visits,
                stack,
            );
            let Some((child, origin)) = found else {
                // Every child passed: the node is the target, or the hit
                // falls through to the sibling below it.
                if has(table, top.node, NodeFlags::POINTER) {
                    break;
                }
                levels.pop();
                continue;
            };
            let entry = table.node(child).expect("a child is mounted");
            let last = entry.children().last();
            if last.is_some() || entry.flags().contains(NodeFlags::POINTER) {
                let children_origin = child_origin(child_offsets, child, origin);
                let cursor = hits.cursor(child, last, children_origin, at, stack);
                levels.push(Level {
                    node: child,
                    origin,
                    children_origin,
                    cursor,
                });
            }
        }
        // A node mounted under an OVERLAY node is one too, so in an overlay
        // root every level is; under a plain root, an OVERLAY level is a
        // nested one.
        debug_assert!(
            has(table, root, NodeFlags::OVERLAY)
                || levels[1..]
                    .iter()
                    .all(|level| !has(table, level.node, NodeFlags::OVERLAY)),
            "a hit under a nested OVERLAY node: a node it draws above would take it (no POINTER \
             under a nested OVERLAY node)"
        );
        for level in levels.iter() {
            let flags = table.node(level.node).map(|node| node.flags());
            if let Some(flags) = flags.filter(|flags| flags.contains(NodeFlags::POINTER)) {
                next.push(Hop {
                    node: level.node,
                    origin: level.origin,
                });
                *next_asks |= flags.contains(NodeFlags::CURSOR);
            }
        }
        true
    }

    /// `node`'s origin in the window, in the last frame's layout plus strict
    /// ancestors' child offsets (the origin when it is not mounted).
    fn origin_of(&self, node: NodeId) -> Point {
        self.tree
            .table
            .ancestors(node)
            .fold(Point::ZERO, |origin, id| {
                let [x, y, ..] = self.tree.rects[id.index() as usize];
                let [dx, dy] = if id == node {
                    [0.0, 0.0]
                } else {
                    self.tree.child_offsets[id.index() as usize]
                };
                Point::new(origin.x + x + dx, origin.y + y + dy)
            })
    }

    /// [`Self::deliver_plain`], noting first when `event` reaches the text
    /// owner (`ime`'s `text_reached`).
    #[allow(
        clippy::inline_always,
        reason = "one caller, the latched wheel's delivery: a call there costs each scroll event"
    )]
    #[inline(always)]
    fn deliver(
        &mut self,
        hop: Hop,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> (Handled, Ask) {
        self.text_reached(hop.node, event);
        self.deliver_plain(hop, event, stamp, now, down)
    }

    /// Run `hop`'s handler for a coordinate-free key, command, modifier, or
    /// cancel event with `kp` (`Pass` + optional `KeyCode`), skipping
    /// `Event::relative_to` and keeping all arguments in registers.
    fn deliver_key(
        &mut self,
        hop: Hop,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        kp: KeyPass,
    ) -> (Handled, Ask) {
        self.text_reached(hop.node, event);
        if !self.tree.table.contains(hop.node) {
            return (Handled::No, Ask::Nothing);
        }
        let index = hop.node.index() as usize;
        let Some(mut body) = self.tree.bodies[index].take() else {
            return (Handled::No, Ask::Nothing);
        };
        let size = rect_size(&self.tree.rects[index]);
        let mut cx = EventCx {
            lease: self.lease(),
            props: None,
            node: hop.node,
            origin: hop.origin,
            size,
            stamp,
            now,
            down: false,
            ask: Ask::Nothing,
            moving_focus: false,
            focus: false,
            pass: kp.pass,
            key_code: kp.key_code,
        };
        let handled = body.event(&mut cx, event);
        let ask = cx.ask;
        if cx.focus && has(&self.tree.table, hop.node, NodeFlags::FOCUSABLE) {
            self.input.asked = Asked::To(hop.node, event.cause());
            self.input.armed = true;
        }
        if self.tree.table.contains(hop.node) {
            self.tree.bodies[index] = Some(body);
        } else {
            self.drop_gone_now(hop.node, body);
        }
        (handled, ask)
    }

    /// Run `hop`'s handler for `event`, moved to its origin: whether it
    /// handled it and what it asked. A node not mounted, or whose body is
    /// running, gets nothing. With no check for the text owner: for an
    /// event that changes no text (a pointer's enter and leave), or when
    /// the caller checked ([`Self::deliver`]).
    fn deliver_plain(
        &mut self,
        hop: Hop,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> (Handled, Ask) {
        if !self.tree.table.contains(hop.node) {
            return (Handled::No, Ask::Nothing);
        }
        let event = event.relative_to(hop.origin);
        self.deliver_mounted(hop, &event, stamp, now, down)
    }

    /// A hover chain's `Enter` (`on`) or `Leave` to `hop`: its `HOVERED`
    /// flag set or cleared first (so a handler that unmounts the node is
    /// heard right), then [`Self::deliver_mounted`], one lookup for both. The
    /// two carry no position: nothing is moved to the origin.
    fn deliver_hover(&mut self, hop: Hop, event: &Event<'_>, stamp: Stamp, now: Instant, on: bool) {
        debug_assert!(matches!(event, Event::Enter | Event::Leave));
        if !self.tree.table.contains(hop.node) {
            return;
        }
        self.tree
            .table
            .set_core_flags_at(hop.node.index(), NodeFlags::HOVERED, on);
        let _ = self.deliver_mounted(hop, event, stamp, now, false);
    }

    /// [`Self::deliver_plain`] past its lookup and the move to the origin:
    /// `hop`'s node is mounted, and `event` is in its coordinates.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn deliver_mounted(
        &mut self,
        hop: Hop,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
        down: bool,
    ) -> (Handled, Ask) {
        let index = hop.node.index() as usize;
        let Some(mut body) = self.tree.bodies[index].take() else {
            return (Handled::No, Ask::Nothing);
        };
        let size = rect_size(&self.tree.rects[index]);
        let mut cx = EventCx {
            lease: self.lease(),
            props: None,
            node: hop.node,
            origin: hop.origin,
            size,
            stamp,
            now,
            down,
            ask: Ask::Nothing,
            moving_focus: matches!(event, Event::FocusGained { .. } | Event::FocusLost),
            focus: false,
            pass: Pass::Route,
            key_code: None,
        };
        let handled = body.event(&mut cx, event);
        let ask = cx.ask;
        if cx.focus && has(&self.tree.table, hop.node, NodeFlags::FOCUSABLE) {
            self.input.asked = Asked::To(hop.node, event.cause());
            self.input.armed = true;
        }
        if self.tree.table.contains(hop.node) {
            self.tree.bodies[index] = Some(body);
        } else {
            self.drop_gone_now(hop.node, body);
        }
        (handled, ask)
    }
}
