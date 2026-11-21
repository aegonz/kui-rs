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
//! `POINTER` itself. A node nested under an `OVERLAY` node draws above its
//! later siblings but would be hit in sibling order, so it must not take
//! pointer input (a debug build stops at such a hit).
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
//! node unmounts. The hover chain is frozen while it lasts, and re-tested
//! when it ends.
//!
//! **Cancel.** [`Event::Cancel`] goes to the captor, or else to the node
//! that handled the press: when the OS takes the pointer
//! ([`Input::Cancel`]), when the window loses key focus with a button down
//! ([`Input::Blur`]), and when the press's target unmounts. It ends the
//! capture, and the ups of the buttons held then are swallowed.
//!
//! **Keys.** Until focus lands, a key goes to the last root with
//! [`NodeFlags::KEYS`], so a modal root takes the keys by carrying it.
//!
//! **Cost.** A frame with no input dispatches nothing. Nothing here
//! allocates once the chain, the scan's path and the index's stack have
//! held as many entries as they hold now; the chain and the path hold 64
//! from the start, and the stack 256.

use std::time::Instant;

use super::hit::{Cursor, STACK};
use super::measure::rect_size;
use super::{Lease, Marks, Phases, StateId, Tree};
use crate::input::{Event, Handled, Input, Pending, Point, Stamp};
use crate::layout::Size;
use crate::node::{NodeFlags, NodeId, NodeTable};
use crate::visits::Visits;

/// Nodes the hover chain and the scan's path hold before they allocate.
const DEPTH: usize = 64;

/// A node on the hover chain, and its origin in the window.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hop {
    node: NodeId,
    origin: Point,
}

/// A node on the scan's path, its origin in the window, and where it
/// stands in its children (the scan's or the index's cursor).
#[derive(Debug, Clone, Copy)]
struct Level {
    node: NodeId,
    origin: Point,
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

/// The pointer's state between dispatches.
#[derive(Debug)]
pub(super) struct InputState {
    /// Its last position, while it is in the window.
    pointer: Option<Point>,
    /// The hover chain, root first.
    hover: Vec<Hop>,
    /// The chain a hit test found: the next hover chain.
    next: Vec<Hop>,
    /// The scan's path.
    levels: Vec<Level>,
    /// The indexed levels' boxes still to test.
    stack: Vec<u32>,
    captor: Option<NodeId>,
    /// The buttons held, by [`crate::input::Button`]'s bits.
    buttons: u8,
    /// The buttons whose next up is swallowed: held through a cancel.
    swallow: u8,
    /// The first down's target, while a button is held.
    press: Option<NodeId>,
    /// The node that handled that down.
    pressed_by: Option<NodeId>,
    /// The frame the chain was last kept against ([`Phases::rehover`]).
    kept: u32,
    /// The tree's restructure count at that keep.
    restructures: u64,
}

impl InputState {
    pub(super) fn new() -> Self {
        Self {
            pointer: None,
            hover: Vec::with_capacity(DEPTH),
            next: Vec::with_capacity(DEPTH),
            levels: Vec::with_capacity(DEPTH),
            stack: Vec::with_capacity(STACK),
            captor: None,
            buttons: 0,
            swallow: 0,
            press: None,
            pressed_by: None,
            kept: 0,
            restructures: 0,
        }
    }
}

/// A handler's context ([`super::Body::event`]): the window, as a lease,
/// and the pointer's verbs.
pub struct EventCx<'a> {
    lease: Lease<'a>,
    node: NodeId,
    origin: Point,
    size: Size,
    stamp: Stamp,
    now: Instant,
    down: bool,
    ask: Ask,
}

impl<'a> EventCx<'a> {
    /// The node this call runs for.
    pub const fn node(&self) -> NodeId {
        self.node
    }

    /// Its size in the last frame's layout.
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Its origin in the window, in the last frame's layout.
    pub const fn origin(&self) -> Point {
        self.origin
    }

    /// The input's stamps.
    pub const fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// The dispatch's clock sample: the frame's.
    pub const fn now(&self) -> Instant {
        self.now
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
    /// node unmounts. Only a down's handler takes it; elsewhere it does
    /// nothing.
    pub const fn capture(&mut self) {
        if self.down {
            self.ask = Ask::Capture;
        }
    }

    /// Give the pointer back, when this node holds it.
    pub const fn release(&mut self) {
        self.ask = Ask::Release;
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

fn has(table: &NodeTable, node: NodeId, flag: NodeFlags) -> bool {
    table
        .node(node)
        .is_some_and(|node| node.flags().contains(flag))
}

impl Phases {
    /// Deliver `pending`'s input in order at `now` (the frame's clock
    /// sample), on the last frame's layout, and empty it. Call it before
    /// [`Self::frame`]: a handler's writes show in that frame. Nothing
    /// waiting costs nothing. See `dispatch`'s module doc.
    pub fn dispatch(&mut self, pending: &mut Pending, now: Instant) {
        if pending.is_empty() {
            return;
        }
        pending.drain(|input, text| self.one(input, text, now));
    }

    /// Keep the hover chain against the last frame: once per frame, when
    /// it moved, resized or restructured anything (a mount, an unmount, an
    /// order-changing move, a `POINTER` or `OVERLAY` change), re-test the
    /// chain at the pointer's last position, while it is in the window and
    /// no captor holds it; `Leave` and `Enter` go out only if it changed. A
    /// restructure between frames waits for the frame it asks for, on
    /// fresh rects; one that asks for none (a flags change) is re-tested at
    /// once. A press whose target unmounted is cancelled here too. Call it
    /// after the frame's present, or before the next dispatch when it had
    /// none; a second call with nothing new does nothing.
    pub fn rehover(&mut self, now: Instant) {
        self.keep_hits();
        let restructured = self.tree.restructures != self.input.restructures;
        if self.input.kept == self.number && (!restructured || self.wants_frame()) {
            return;
        }
        self.input.kept = self.number;
        self.input.restructures = self.tree.restructures;
        if !restructured && self.layout.moved.is_empty() && self.layout.resized.is_empty() {
            return;
        }
        let stamp = Stamp::at(now);
        self.check_live(stamp, now);
        if self.input.captor.is_some() {
            return;
        }
        if let Some(at) = self.input.pointer {
            self.hover(at, stamp, now);
        }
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

    /// The target a hit at `at` finds now, on the last frame's layout (a
    /// hit test, counted; the hover chain is left as it is).
    pub fn hit(&mut self, at: Point) -> Option<NodeId> {
        self.test(at);
        self.input.next.last().map(|hop| hop.node)
    }

    /// One input.
    fn one(&mut self, input: &Input, text: &str, now: Instant) {
        self.visits.dispatch();
        let stamp = input.stamp();
        self.check_live(stamp, now);
        match *input {
            Input::Move { at, .. } => {
                self.input.pointer = Some(at);
                let out = self.pointer_event(&Event::Move { at }, at, stamp, now, false);
                self.settle(out, stamp, now);
            }
            Input::Down {
                button,
                at,
                modifiers,
                ..
            } => {
                self.input.pointer = Some(at);
                let bit = button.bit();
                self.input.swallow &= !bit;
                self.input.buttons |= bit;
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
            }
            Input::Wheel { delta, phase, .. } => {
                if let Some(at) = self.input.pointer {
                    let event = Event::Wheel { at, delta, phase };
                    let out = self.pointer_event(&event, at, stamp, now, false);
                    self.settle(out, stamp, now);
                }
            }
            Input::Leave { .. } => {
                self.input.pointer = None;
                if self.input.captor.is_none() {
                    self.leave_all(stamp, now);
                }
            }
            Input::Cancel { .. } => self.cancel(stamp, now),
            Input::Blur { .. } => {
                if self.input.buttons != 0 || self.input.captor.is_some() {
                    self.cancel(stamp, now);
                }
            }
            Input::Key {
                key,
                pressed,
                repeat,
                modifiers,
                ..
            } => {
                let event = Event::Key {
                    key,
                    pressed,
                    repeat,
                    modifiers,
                    text,
                };
                self.key(&event, stamp, now);
            }
            Input::Modifiers { .. } => {}
        }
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
        let mut out = Outcome {
            target: self.input.hover.last().map(|hop| hop.node),
            ..Outcome::default()
        };
        for i in (0..self.input.hover.len()).rev() {
            let hop = self.input.hover[i];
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

    /// Apply what the handlers asked of the pointer.
    fn settle(&mut self, out: Outcome, stamp: Stamp, now: Instant) {
        if let Some(node) = out.capture
            && self.input.buttons != 0
            && self.tree.table.contains(node)
        {
            self.input.captor = Some(node);
        }
        if out.release {
            self.end_capture(stamp, now);
        }
    }

    /// The press in progress ends without its up: [`Event::Cancel`] to the
    /// captor, or else to the node that handled the press; the held
    /// buttons' ups are swallowed.
    fn cancel(&mut self, stamp: Stamp, now: Instant) {
        // A captor that unmounted hears nothing: the node that handled the
        // press does.
        let table = &self.tree.table;
        let to = self
            .input
            .captor
            .filter(|&node| table.contains(node))
            .or(self.input.pressed_by);
        if let Some(node) = to {
            let hop = Hop {
                node,
                origin: self.origin_of(node),
            };
            self.deliver(hop, &Event::Cancel, stamp, now, false);
        }
        self.input.swallow |= self.input.buttons;
        self.input.buttons = 0;
        self.input.press = None;
        self.input.pressed_by = None;
        self.end_capture(stamp, now);
    }

    /// End the capture, if any, and re-test the hover chain.
    fn end_capture(&mut self, stamp: Stamp, now: Instant) {
        if self.input.captor.take().is_none() {
            return;
        }
        match self.input.pointer {
            Some(at) => self.hover(at, stamp, now),
            None => self.leave_all(stamp, now),
        }
    }

    /// A press whose target unmounted is cancelled; a captor that
    /// unmounted holds the pointer no longer.
    fn check_live(&mut self, stamp: Stamp, now: Instant) {
        let table = &self.tree.table;
        if self.input.press.is_some_and(|node| !table.contains(node)) {
            self.cancel(stamp, now);
        } else if self.input.captor.is_some_and(|node| !table.contains(node)) {
            self.end_capture(stamp, now);
        }
    }

    /// Re-test the hover chain at `at`: `Leave` to the nodes that left it,
    /// deepest first, then `Enter` to those that joined, shallowest first.
    fn hover(&mut self, at: Point, stamp: Stamp, now: Instant) {
        self.test(at);
        let common = self
            .input
            .hover
            .iter()
            .zip(&self.input.next)
            .take_while(|(old, new)| old.node == new.node)
            .count();
        for i in (common..self.input.hover.len()).rev() {
            let hop = self.input.hover[i];
            self.deliver(hop, &Event::Leave, stamp, now, false);
        }
        for i in common..self.input.next.len() {
            let hop = self.input.next[i];
            self.deliver(hop, &Event::Enter, stamp, now, false);
        }
        std::mem::swap(&mut self.input.hover, &mut self.input.next);
    }

    /// `Leave` to the whole chain, deepest first, and empty it.
    fn leave_all(&mut self, stamp: Stamp, now: Instant) {
        for i in (0..self.input.hover.len()).rev() {
            let hop = self.input.hover[i];
            self.deliver(hop, &Event::Leave, stamp, now, false);
        }
        self.input.hover.clear();
    }

    /// A key, to the last root with `KEYS`.
    fn key(&mut self, event: &Event<'_>, stamp: Stamp, now: Instant) {
        let mut root = self.tree.table.roots().last();
        while let Some(node) = root {
            let Some(entry) = self.tree.table.node(node) else {
                return;
            };
            root = entry.prev_sibling();
            if entry.flags().contains(NodeFlags::KEYS) {
                let hop = Hop {
                    node,
                    origin: Point::ZERO,
                };
                self.deliver(hop, event, stamp, now, false);
                return;
            }
        }
    }

    /// A hit test at `at` into the next chain: the roots in turn (see the
    /// module doc) until one yields a target, on hit indexes kept against
    /// the last frame.
    fn test(&mut self, at: Point) {
        self.keep_hits();
        self.visits.hit_test();
        self.input.next.clear();
        for overlay in [true, false] {
            let mut root = self.tree.table.roots().last();
            while let Some(node) = root {
                let Some(entry) = self.tree.table.node(node) else {
                    break;
                };
                root = entry.prev_sibling();
                if entry.flags().contains(NodeFlags::OVERLAY) == overlay && self.scan(node, at) {
                    return;
                }
            }
        }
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
            table, rects, hits, ..
        } = &*tree;
        let InputState {
            levels,
            next,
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
        let cursor = hits.cursor(root, entry.children().last(), origin, at, stack);
        levels.push(Level {
            node: root,
            origin,
            cursor,
        });
        loop {
            let Some(top) = levels.last_mut() else {
                return false;
            };
            let found = hits.next_hit(&mut top.cursor, top.origin, at, table, rects, visits, stack);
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
                let cursor = hits.cursor(child, last, origin, at, stack);
                levels.push(Level {
                    node: child,
                    origin,
                    cursor,
                });
            }
        }
        debug_assert!(
            levels[1..]
                .iter()
                .all(|level| !has(table, level.node, NodeFlags::OVERLAY)),
            "a hit under a nested OVERLAY node: a node it draws above would take it (no POINTER \
             under a nested OVERLAY node)"
        );
        for level in levels.iter() {
            if has(table, level.node, NodeFlags::POINTER) {
                next.push(Hop {
                    node: level.node,
                    origin: level.origin,
                });
            }
        }
        true
    }

    /// `node`'s origin in the window, in the last frame's layout: a walk
    /// up its parents (the origin when it is not mounted).
    fn origin_of(&self, node: NodeId) -> Point {
        self.tree
            .table
            .ancestors(node)
            .fold(Point::ZERO, |origin, node| {
                let [x, y, ..] = self.tree.rects[node.index() as usize];
                Point::new(origin.x + x, origin.y + y)
            })
    }

    /// Run `hop`'s handler for `event`, moved to its origin: whether it
    /// handled it and what it asked. A node not mounted, or whose body is
    /// running, gets nothing.
    fn deliver(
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
        let index = hop.node.index() as usize;
        let Some(mut body) = self.tree.bodies[index].take() else {
            return (Handled::No, Ask::Nothing);
        };
        let size = rect_size(&self.tree.rects[index]);
        let event = event.relative_to(hop.origin);
        let mut cx = EventCx {
            lease: self.lease(),
            node: hop.node,
            origin: hop.origin,
            size,
            stamp,
            now,
            down,
            ask: Ask::Nothing,
        };
        let handled = body.event(&mut cx, &event);
        let ask = cx.ask;
        if self.tree.table.contains(hop.node) {
            self.tree.bodies[index] = Some(body);
        }
        (handled, ask)
    }
}
