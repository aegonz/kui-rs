//! Dispatch: the hit rule (fall-through, `POINTER` blocking, roots and
//! layers, the rect rule), bubbling, hover, capture, cancel, the swallowed
//! up, the hover re-test, stale targets and keys. Its window and nodes
//! serve the focus, gesture and cursor tests too.

use std::slice;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_records::DeltaCapacity;

use super::*;
use crate::input::{
    BlurCause, Button, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, ScopeStep,
    Stamp, Text, WheelPhase,
};

pub(super) type Log = Arc<Mutex<Vec<String>>>;

/// A test node: its own size, its children's offsets by order, and a
/// handler that logs every event as "name event" in the window's log (an
/// event with no position with the node's origin, "@x y").
pub(super) struct Pad {
    name: &'static str,
    size: Size,
    pub(super) kids: Vec<[f32; 2]>,
    /// It handles every event but Enter and Leave.
    pub(super) handles: bool,
    /// It captures on a down.
    captures: bool,
    /// It gives the pointer back on a move.
    releases: bool,
    /// When not empty, it gives the pointer back on the events whose log
    /// line (after its name) starts with this.
    pub(super) releases_on: &'static str,
    /// It takes the focus on a key, on a long press and in a focus event's
    /// handler.
    pub(super) focuses: bool,
    /// It captures on a drag's start.
    pub(super) drags: bool,
    /// When not empty, it captures on the events whose log line (after
    /// its name) starts with this.
    pub(super) captures_on: &'static str,
    /// When not empty, it takes the focus on the events whose log line
    /// (after its name) starts with this.
    pub(super) asks_on: &'static str,
    /// On the events whose log line (after its name) starts with `.0`, it
    /// asks its lease to move the focus to `.1` ([`Lease::focus`]).
    pub(super) leases_focus: (&'static str, Option<NodeId>),
    /// On the events whose log line (after its name) starts with `.0`, it
    /// unmounts `.1` through its lease (an Esc that closes a popup).
    pub(super) unmounts_on: (&'static str, Option<NodeId>),
    /// When not empty, it handles only the events whose log line (after
    /// its name) starts with this, and `handles` is passed over.
    pub(super) only: &'static str,
    /// When not empty, it handles none of the events whose log line (after
    /// its name) starts with this.
    pub(super) passes: &'static str,
    /// When set, the arrows, Home and End step the focus in its scope,
    /// going round or not, logged as "name steps true" when it moved.
    pub(super) steps: Option<bool>,
    /// Its cursor.
    pub(super) cursor: Option<CursorIcon>,
    /// Its cursor within 4 points of its right edge, when it has one.
    pub(super) edge: Option<CursorIcon>,
    /// When set, the axes (`x`, `y`) it can scroll now: it handles a wheel
    /// that moves on one of them and passes on any other, a still one too
    /// (it has nothing to scroll). `[false, false]` is a scroller at its
    /// edge both ways.
    pub(super) scrolls: Option<[bool; 2]>,
    /// The children it does not measure, by order (bit `k`: child `k`):
    /// a container that hides them, as a tab pane does ([`Win::hide`]).
    pub(super) skips: u64,
    /// How it answers [`Event::Reveal`] (F-925).
    pub(super) on_reveal: OnReveal,
    /// When not empty, it asks [`EventCx::reveal`] for its rect `[1, 2, 3,
    /// 4]` on the events whose log line (after its name) starts with this.
    pub(super) reveals_on: &'static str,
    /// Its `Enter` and `Leave` lines carry its origin.
    pub(super) origins: bool,
    /// On the events whose log line (after its name) starts with `.0`, it
    /// hands its capture on to `.1` ([`EventCx::pass_capture`]).
    pub(super) passes_on: (&'static str, Option<NodeId>),
    log: Log,
}

/// How a [`Pad`] answers [`Event::Reveal`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum OnReveal {
    /// No: the next scroll hears it.
    Pass,
    /// Yes, with nothing handed on: the walk ends.
    Stop,
    /// Yes, handing on the rect moved by `-d`, as a scroll that moved by
    /// `d` does.
    HandOn([f32; 2]),
}

/// A wheel's delta in a log line: its `y`, or `x,y` when it moves across.
fn wheel_delta(delta: Point) -> String {
    if delta.x == 0.0 {
        format!("{}", delta.y)
    } else {
        format!("{},{}", delta.x, delta.y)
    }
}

fn short(event: &Event<'_>) -> String {
    match *event {
        Event::Move { at } => format!("move {} {}", at.x, at.y),
        Event::Down { at, .. } => format!("down {} {}", at.x, at.y),
        Event::Up { at, .. } => format!("up {} {}", at.x, at.y),
        Event::Wheel {
            at,
            delta,
            phase: WheelPhase::None,
        } => format!("wheel {} at {} {}", wheel_delta(delta), at.x, at.y),
        Event::Wheel { at, delta, phase } => {
            format!(
                "wheel {} at {} {} {phase:?}",
                wheel_delta(delta),
                at.x,
                at.y
            )
        }
        Event::Click { at, count, .. } => format!("click {} {} x{count}", at.x, at.y),
        Event::DragStart { from, at, .. } => {
            format!("drag {} {} to {} {}", from.x, from.y, at.x, at.y)
        }
        Event::LongPress { at, .. } => format!("long {} {}", at.x, at.y),
        Event::Enter => "enter".to_owned(),
        Event::Leave => "leave".to_owned(),
        Event::Cancel => "cancel".to_owned(),
        Event::FocusGained { by, visible } => {
            format!(
                "gained {by:?} {}",
                if visible { "visible" } else { "hidden" }
            )
        }
        Event::FocusLost => "lost".to_owned(),
        Event::Key {
            key,
            text,
            command: None,
            ..
        } => format!("key {key:?} {text:?}"),
        Event::Key {
            key,
            text,
            command: Some(command),
            ..
        } => format!("key {key:?} {text:?} {command:?}"),
        Event::Text(text) => format!("text {text:?}"),
        Event::Command {
            command,
            text: "",
            repeat: false,
        } => format!("command {command:?}"),
        Event::Command {
            command,
            text,
            repeat: false,
        } => format!("command {command:?} {text:?}"),
        Event::Command { command, text, .. } => format!("command {command:?} {text:?} repeat"),
        Event::Modifiers { modifiers } => format!("modifiers {modifiers:?}"),
        Event::Deadline { .. } => "deadline".to_owned(),
        Event::Dismiss { reason } => format!("dismiss {reason:?}"),
        Event::Reveal { at, size } => {
            format!("reveal {} {} {}x{}", at.x, at.y, size.width, size.height)
        }
    }
}

impl Body for Pad {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            if self.skips & 1 << k == 0 {
                cx.measure(
                    at,
                    Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
                );
            }
            k += 1;
            child = cx.next_sibling(at);
        }
        self.size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let [x, y] = self.kids.get(k).copied().unwrap_or([0.0; 2]);
            cx.place(at, x, y);
            k += 1;
            child = cx.next_sibling(at);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let line = match event {
            Event::Key { .. }
            | Event::Text(_)
            | Event::Command { .. }
            | Event::FocusGained { .. }
            | Event::FocusLost => {
                let at = cx.origin();
                format!("{} {} @{} {}", self.name, short(event), at.x, at.y)
            }
            Event::Enter | Event::Leave if self.origins => {
                let at = cx.origin();
                format!("{} {} @{} {}", self.name, short(event), at.x, at.y)
            }
            _ => format!("{} {}", self.name, short(event)),
        };
        self.log.lock().unwrap().push(line);
        if !self.reveals_on.is_empty() && short(event).starts_with(self.reveals_on) {
            cx.reveal(Point::new(1.0, 2.0), Size::new(3.0, 4.0));
        }
        if self.drags && matches!(event, Event::DragStart { .. }) {
            cx.capture();
        }
        if !self.captures_on.is_empty() && short(event).starts_with(self.captures_on) {
            cx.capture();
        }
        if !self.asks_on.is_empty() && short(event).starts_with(self.asks_on) {
            cx.focus();
        }
        let (on, to) = self.leases_focus;
        if !on.is_empty() && short(event).starts_with(on) {
            cx.lease().focus(to);
        }
        if let (on, Some(node)) = self.unmounts_on
            && !on.is_empty()
            && short(event).starts_with(on)
        {
            cx.lease().unmount(node).unwrap();
        }
        if let (on, Some(to)) = self.passes_on
            && !on.is_empty()
            && short(event).starts_with(on)
        {
            let _ = cx.pass_capture(to);
        }
        if let Event::Reveal { at, size } = *event {
            return match self.on_reveal {
                OnReveal::Pass => Handled::No,
                OnReveal::Stop => Handled::Yes,
                OnReveal::HandOn([dx, dy]) => {
                    cx.reveal(Point::new(at.x - dx, at.y - dy), size);
                    Handled::Yes
                }
            };
        }
        if let (
            Some(wrap),
            Event::Key {
                key, pressed: true, ..
            },
        ) = (self.steps, event)
        {
            let step = match key {
                Key::Named(NamedKey::ArrowRight) => Some(ScopeStep::Next),
                Key::Named(NamedKey::ArrowLeft) => Some(ScopeStep::Back),
                Key::Named(NamedKey::Home) => Some(ScopeStep::First),
                Key::Named(NamedKey::End) => Some(ScopeStep::Last),
                _ => None,
            };
            if let Some(step) = step {
                let moved = cx.focus_step_in_scope(step, wrap);
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{} steps {moved}", self.name));
                return Handled::Yes;
            }
        }
        if !self.only.is_empty() {
            return if short(event).starts_with(self.only) {
                Handled::Yes
            } else {
                Handled::No
            };
        }
        if let (Some([x, y]), Event::Wheel { delta, .. }) = (self.scrolls, event) {
            let takes = (x && delta.x != 0.0) || (y && delta.y != 0.0);
            return if takes { Handled::Yes } else { Handled::No };
        }
        if self.focuses
            && matches!(
                event,
                Event::Key { .. }
                    | Event::FocusGained { .. }
                    | Event::FocusLost
                    | Event::LongPress { .. }
            )
        {
            cx.focus();
        }
        if self.captures && matches!(event, Event::Down { .. }) {
            cx.capture();
        }
        if self.releases && matches!(event, Event::Move { .. }) {
            cx.release();
        }
        if !self.releases_on.is_empty() && short(event).starts_with(self.releases_on) {
            cx.release();
        }
        if !self.passes.is_empty() && short(event).starts_with(self.passes) {
            return Handled::No;
        }
        if self.handles && !matches!(event, Event::Enter | Event::Leave) {
            Handled::Yes
        } else {
            Handled::No
        }
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        if cx.local().x >= cx.size().width - 4.0 {
            self.edge.or(self.cursor)
        } else {
            self.cursor
        }
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

/// A 1000 × 1000 window whose root is a [`Pad`] named "root".
pub(super) struct Win {
    pub(super) phases: Phases,
    delta: FrameDelta,
    pub(super) pending: Pending,
    pub(super) log: Log,
    pub(super) now: Instant,
}

/// What a node is mounted as: handling, capturing, releasing, flags.
#[derive(Clone, Copy, Default)]
pub(super) struct As {
    pub(super) flags: NodeFlags,
    pub(super) handles: bool,
    pub(super) captures: bool,
    pub(super) releases: bool,
}

pub(super) const PLAIN: As = As {
    flags: NodeFlags::NONE,
    handles: false,
    captures: false,
    releases: false,
};
pub(super) const TAKES: As = As {
    flags: NodeFlags::POINTER,
    ..PLAIN
};
pub(super) const HANDLES: As = As {
    handles: true,
    ..TAKES
};
pub(super) const CAPTURES: As = As {
    captures: true,
    ..HANDLES
};

impl Win {
    pub(super) fn new() -> Self {
        let log = Log::default();
        let config = Config {
            cells: 64,
            nodes: 64,
            rows: 64,
            ..Config::default()
        };
        let mut phases = Phases::new(config, || {}, Self::pad(&log, "root", 0.0, 0.0, PLAIN));
        phases.set_viewport(1000, 1000, 1.0);
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            log,
            now: Instant::now(),
        };
        win.frame();
        win
    }

    fn pad(log: &Log, name: &'static str, width: f32, height: f32, how: As) -> Pad {
        Pad {
            name,
            size: Size::new(width, height),
            kids: Vec::new(),
            handles: how.handles,
            captures: how.captures,
            releases: how.releases,
            releases_on: "",
            focuses: false,
            drags: false,
            asks_on: "",
            leases_focus: ("", None),
            unmounts_on: ("", None),
            only: "",
            passes: "",
            steps: None,
            captures_on: "",
            cursor: None,
            edge: None,
            scrolls: None,
            skips: 0,
            on_reveal: OnReveal::Pass,
            reveals_on: "",
            origins: false,
            passes_on: ("", None),
            log: Arc::clone(log),
        }
    }

    pub(super) fn root(&self) -> NodeId {
        self.phases.root()
    }

    /// Mount a [`Pad`] under `parent` at `[x, y, width, height]`.
    pub(super) fn add(
        &mut self,
        parent: NodeId,
        name: &'static str,
        rect: [f32; 4],
        how: As,
    ) -> NodeId {
        self.try_add(parent, name, rect, how).unwrap()
    }

    /// [`Win::add`], or the table's refusal.
    fn try_add(
        &mut self,
        parent: NodeId,
        name: &'static str,
        rect: [f32; 4],
        how: As,
    ) -> Result<NodeId, NodeError> {
        let pad = Self::pad(&self.log, name, rect[2], rect[3], how);
        let mut lease = self.phases.lease();
        let spec = MountSpec {
            flags: how.flags,
            ..MountSpec::new(NodeKind::new(1))
        };
        let node = lease.mount(Some(parent), At::End, spec, pad)?;
        lease
            .body_mut::<Pad>(parent)
            .unwrap()
            .kids
            .push([rect[0], rect[1]]);
        Ok(node)
    }

    /// Hide `parent`'s child `k` (by order), or show it: `parent` stops
    /// measuring it, or measures it again, from the next frame.
    pub(super) fn hide(&mut self, parent: NodeId, k: u32, hidden: bool) {
        let mut lease = self.phases.lease();
        let pad = lease.body_mut::<Pad>(parent).unwrap();
        if hidden {
            pad.skips |= 1 << k;
        } else {
            pad.skips &= !(1 << k);
        }
        lease.dirty(parent, LaneBits::from_bits(1 << MEASURE));
    }

    /// Mount another root.
    pub(super) fn add_root(&mut self, name: &'static str, how: As) -> NodeId {
        let pad = Self::pad(&self.log, name, 0.0, 0.0, how);
        let spec = MountSpec {
            flags: how.flags,
            ..MountSpec::new(NodeKind::new(1))
        };
        self.phases.lease().mount(None, At::End, spec, pad).unwrap()
    }

    pub(super) fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    /// Dispatch `inputs`; returns the log since the last call.
    pub(super) fn send(&mut self, inputs: &[Input]) -> Vec<String> {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, self.now);
        self.take()
    }

    pub(super) fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    /// The log's lines that mention `what`.
    pub(super) fn only(log: &[String], what: &str) -> Vec<String> {
        log.iter()
            .filter(|line| line.contains(what))
            .cloned()
            .collect()
    }
}

pub(super) fn stamp() -> Stamp {
    Stamp::at(Instant::now())
}

pub(super) fn mv(x: f32, y: f32) -> Input {
    Input::Move {
        at: Point::new(x, y),
        stamp: stamp(),
    }
}

pub(super) fn down(x: f32, y: f32) -> Input {
    Input::Down {
        button: Button::Primary,
        at: Point::new(x, y),
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    }
}

pub(super) fn up(x: f32, y: f32) -> Input {
    Input::Up {
        button: Button::Primary,
        at: Point::new(x, y),
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    }
}

pub(super) fn wheel(dy: f32) -> Input {
    Input::Wheel {
        delta: Point::new(0.0, dy),
        phase: WheelPhase::None,
        stamp: stamp(),
    }
}

/// A foreground child without `POINTER` (a border over a button, and its
/// ring) blocks nothing: the hit falls through to the button below it.
/// Control: the same border with `POINTER` takes the hit.
#[test]
fn a_hit_falls_through_a_border_without_pointer() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [10.0, 10.0, 100.0, 50.0], HANDLES);
    let border = w.add(root, "border", [0.0, 0.0, 200.0, 200.0], PLAIN);
    w.add(border, "ring", [5.0, 5.0, 190.0, 190.0], PLAIN);
    w.frame();
    assert_eq!(
        w.send(&[down(20.0, 20.0), up(20.0, 20.0)]),
        [
            "button enter",
            "button down 10 10",
            "button up 10 10",
            "button click 10 10 x1"
        ]
    );
    w.phases
        .lease()
        .set_flags(border, NodeFlags::POINTER)
        .unwrap();
    let log = w.send(&[down(20.0, 20.0)]);
    assert_eq!(Win::only(&log, "down"), ["border down 20 20"]);
}

/// A panel with `POINTER` over a button blocks it although it handles
/// nothing: the down bubbles to the panel's ancestors, not to the button
/// below. Control: without `POINTER` the panel passes the down.
#[test]
fn a_pointer_panel_blocks_the_button_under_it() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [10.0, 10.0, 100.0, 50.0], HANDLES);
    let panel = w.add(root, "panel", [0.0, 0.0, 300.0, 300.0], TAKES);
    w.frame();
    assert_eq!(
        w.send(&[down(20.0, 20.0), up(20.0, 20.0)]),
        [
            "panel enter",
            "panel down 20 20",
            "panel up 20 20",
            "panel click 20 20 x1"
        ]
    );
    w.phases.lease().set_flags(panel, NodeFlags::NONE).unwrap();
    let log = w.send(&[down(20.0, 20.0)]);
    assert_eq!(Win::only(&log, "down"), ["button down 10 10"]);
}

/// A second root (a tooltip's) fills the viewport, but with a small child
/// it passes a click elsewhere to the first root. Control: a second root
/// with `POINTER` blocks the window.
#[test]
fn a_second_root_passes_a_click_to_the_first() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [10.0, 10.0, 100.0, 50.0], HANDLES);
    let tip = w.add_root("tip", PLAIN);
    w.add(tip, "tipkid", [500.0, 500.0, 10.0, 10.0], HANDLES);
    w.frame();
    let log = w.send(&[down(20.0, 20.0), up(20.0, 20.0), down(505.0, 505.0)]);
    assert_eq!(
        Win::only(&log, "down"),
        ["button down 10 10", "tipkid down 5 5"]
    );
    w.send(&[up(505.0, 505.0)]);
    w.phases.lease().set_flags(tip, NodeFlags::POINTER).unwrap();
    let log = w.send(&[down(20.0, 20.0)]);
    assert_eq!(Win::only(&log, "down"), ["tip down 20 20"]);
}

/// `OVERLAY` roots are tried first, last to first, then the others: an
/// overlay root mounted before a plain one still takes the hit first.
#[test]
fn overlay_roots_are_hit_first() {
    let mut w = Win::new();
    let overlay = w.add_root(
        "overlay",
        As {
            flags: NodeFlags::OVERLAY,
            ..PLAIN
        },
    );
    w.add(overlay, "menu", [0.0, 0.0, 50.0, 50.0], HANDLES);
    let later = w.add_root("later", PLAIN);
    w.add(later, "card", [0.0, 0.0, 50.0, 50.0], HANDLES);
    w.frame();
    let log = w.send(&[down(10.0, 10.0)]);
    assert_eq!(Win::only(&log, "down"), ["menu down 10 10"]);
    let log = w.send(&[up(10.0, 10.0), down(60.0, 60.0)]);
    assert!(Win::only(&log, "down").is_empty(), "{log:?}");
}

/// A hit takes only nodes whose rect holds it, and so does their subtree:
/// a child overflowing its parent takes none there, and an unmeasured
/// (size 0) node takes none.
#[test]
fn the_rect_rule_bounds_hits() {
    let mut w = Win::new();
    let root = w.root();
    let parent = w.add(root, "parent", [0.0, 0.0, 100.0, 100.0], TAKES);
    let over = w.add(parent, "over", [50.0, 0.0, 100.0, 50.0], TAKES);
    let none = w.add(root, "none", [400.0, 400.0, 0.0, 0.0], TAKES);
    w.frame();
    assert_eq!(w.phases.hit(Point::new(75.0, 25.0)), Some(over));
    assert_eq!(w.phases.hit(Point::new(125.0, 25.0)), None, "overflow");
    assert_eq!(w.phases.hit(Point::new(400.0, 400.0)), None);
    assert_ne!(w.phases.hit(Point::new(400.0, 400.0)), Some(none));
    assert_eq!(w.phases.hit(Point::new(100.0, 50.0)), None, "half open");
}

/// An unhandled event (a down, a wheel click) bubbles up the chain until a
/// node handles it; a handled one stops.
#[test]
fn an_unhandled_event_bubbles_up_the_chain() {
    let mut w = Win::new();
    let root = w.root();
    let card = w.add(root, "card", [100.0, 100.0, 200.0, 200.0], HANDLES);
    let label = w.add(card, "label", [10.0, 10.0, 50.0, 20.0], TAKES);
    w.frame();
    assert_eq!(
        w.send(&[down(115.0, 115.0)]),
        [
            "card enter",
            "label enter",
            "label down 5 5",
            "card down 15 15"
        ]
    );
    w.send(&[up(115.0, 115.0)]);
    assert_eq!(
        w.send(&[wheel(1.0)]),
        ["label wheel 1 at 5 5", "card wheel 1 at 15 15"],
        "a wheel click bubbles as a down does"
    );
    w.phases.lease().body_mut::<Pad>(label).unwrap().handles = true;
    assert_eq!(w.send(&[down(115.0, 115.0)]), ["label down 5 5"]);
    assert_eq!(w.send(&[wheel(1.0)]), ["label wheel 1 at 5 5"]);
}

/// Hover: the nodes leaving the chain get Leave deepest first, those
/// joining get Enter shallowest first; the pointer leaving the window
/// sends Leave to the whole chain.
#[test]
fn hover_sends_leave_then_enter_in_depth_order() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 500.0, 500.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 200.0, 200.0], TAKES);
    w.add(b, "c", [10.0, 10.0, 50.0, 50.0], TAKES);
    w.add(a, "d", [300.0, 300.0, 100.0, 100.0], HANDLES);
    w.frame();
    assert_eq!(
        w.send(&[mv(25.0, 25.0)]),
        [
            "a enter",
            "b enter",
            "c enter",
            "c move 5 5",
            "b move 15 15",
            "a move 25 25"
        ]
    );
    assert_eq!(
        w.send(&[mv(350.0, 350.0)]),
        ["c leave", "b leave", "d enter", "d move 50 50"]
    );
    assert_eq!(
        w.send(&[Input::Leave { stamp: stamp() }]),
        ["d leave", "a leave"]
    );
    assert_eq!(w.phases.hovered().count(), 0);
    assert_eq!(w.phases.pointer(), None);
}

/// A captor gets the moves and the up outside its rect, in its own
/// coordinates, with no hit test and the hover frozen; the last up ends the
/// capture and re-tests the hover.
#[test]
fn a_captor_gets_moves_and_the_up_outside_its_rect() {
    let mut w = Win::new();
    let root = w.root();
    let knob = w.add(root, "knob", [100.0, 100.0, 50.0, 50.0], CAPTURES);
    w.add(root, "other", [400.0, 400.0, 50.0, 50.0], HANDLES);
    w.frame();
    assert_eq!(
        w.send(&[down(110.0, 110.0)]),
        ["knob enter", "knob down 10 10"]
    );
    assert_eq!(w.phases.captor(), Some(knob));
    let tests = w.phases.visits().hit_tests();
    assert_eq!(
        w.send(&[mv(420.0, 420.0)]),
        ["knob drag 10 10 to 320 320", "knob move 320 320"]
    );
    assert_eq!(w.phases.visits().hit_tests(), tests, "no hit test");
    assert_eq!(
        w.send(&[up(420.0, 420.0)]),
        ["knob up 320 320", "knob leave", "other enter"]
    );
    assert_eq!(w.phases.captor(), None);
}

/// The OS taking the pointer cancels the capture: Cancel to the captor,
/// and the later up is swallowed. A new press works.
#[test]
fn capture_loss_cancels_and_swallows_the_up() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "card", [0.0, 0.0, 300.0, 300.0], HANDLES);
    let knob = w.add(root, "knob", [100.0, 100.0, 50.0, 50.0], CAPTURES);
    w.frame();
    w.send(&[down(110.0, 110.0)]);
    assert_eq!(w.phases.captor(), Some(knob));
    assert_eq!(w.send(&[Input::Cancel { stamp: stamp() }]), ["knob cancel"]);
    assert_eq!(w.phases.captor(), None);
    let log = w.send(&[mv(120.0, 120.0), up(120.0, 120.0)]);
    assert!(Win::only(&log, "up").is_empty(), "swallowed: {log:?}");
    let log = w.send(&[down(120.0, 120.0)]);
    assert_eq!(Win::only(&log, "down"), ["knob down 20 20"]);
}

/// The window losing key focus with a button down cancels the press, to
/// the node that handled it when nothing captured; with no button down it
/// does nothing.
#[test]
fn focus_loss_with_a_button_down_cancels() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "button", [0.0, 0.0, 100.0, 100.0], HANDLES);
    w.frame();
    assert!(
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }])
        .is_empty()
    );
    w.send(&[down(10.0, 10.0)]);
    assert_eq!(
        w.send(&[Input::Blur {
            stamp: stamp(),
            cause: BlurCause::Elsewhere,
        }]),
        ["button cancel"]
    );
    assert!(w.send(&[up(10.0, 10.0)]).is_empty(), "swallowed");
}

/// The hover chain is re-tested once after a frame that moved what is
/// under the pointer; a frame that changes nothing re-tests nothing.
#[test]
fn a_layout_move_re_tests_the_hover() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "back", [0.0, 0.0, 1000.0, 1000.0], TAKES);
    w.add(root, "chip", [100.0, 100.0, 50.0, 50.0], TAKES);
    w.frame();
    w.send(&[mv(110.0, 110.0)]);
    w.phases.rehover(w.now);
    let tests = w.phases.visits().hit_tests();
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.visits().hit_tests(), tests, "nothing changed");
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[1] = [300.0, 300.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["chip leave", "back enter"]);
    w.phases.rehover(w.now);
    assert_eq!(
        w.phases.visits().hit_tests(),
        tests + 1,
        "one re-test for the frame"
    );
}

/// A lease's mount between frames waits for its frame to be re-tested:
/// none on the last frame's rects, one after the frame.
#[test]
fn a_lease_mount_is_re_tested_after_its_frame() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "back", [0.0, 0.0, 1000.0, 1000.0], TAKES);
    w.frame();
    w.send(&[mv(110.0, 110.0)]);
    w.phases.rehover(w.now);
    let tests = w.phases.visits().hit_tests();
    w.add(root, "chip", [100.0, 100.0, 50.0, 50.0], TAKES);
    w.phases.rehover(w.now);
    assert_eq!(
        w.phases.visits().hit_tests(),
        tests,
        "it waits for the frame"
    );
    w.frame();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["back leave", "chip enter"]);
    assert_eq!(w.phases.visits().hit_tests(), tests + 1);
}

/// The up a cancel swallows still moves the hover chain: no node gets the
/// up, and the chain follows the pointer.
#[test]
fn a_swallowed_up_still_moves_the_hover() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "left", [0.0, 0.0, 100.0, 100.0], HANDLES);
    w.add(root, "right", [200.0, 0.0, 100.0, 100.0], HANDLES);
    w.frame();
    w.send(&[down(10.0, 10.0), Input::Cancel { stamp: stamp() }]);
    assert_eq!(
        w.send(&[up(210.0, 10.0)]),
        ["left leave", "right enter"],
        "no up"
    );
}

/// No re-test while a captor holds the pointer: the hover stays frozen
/// until the capture ends.
#[test]
fn no_re_test_during_capture() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "knob", [100.0, 100.0, 50.0, 50.0], CAPTURES);
    w.frame();
    w.send(&[down(110.0, 110.0)]);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(root).unwrap().kids[0] = [300.0, 300.0];
        lease.dirty(root, LaneBits::from_bits(1 << PLACE));
    }
    w.frame();
    let tests = w.phases.visits().hit_tests();
    w.phases.rehover(w.now);
    assert_eq!(w.phases.visits().hit_tests(), tests);
    assert!(w.take().is_empty());
    assert_eq!(
        w.send(&[up(110.0, 110.0)]),
        ["knob up -190 -190", "knob leave"]
    );
}

/// A captor that unmounts mid-press leaves the cancel to the node that
/// handled the press: a child that captured but passed the down on, under
/// a parent that handled it, unmounts, and the parent hears Cancel; the up
/// is swallowed. Control: a parent that did not handle the down hears
/// nothing.
#[test]
fn a_dead_captor_leaves_the_cancel_to_the_press_handler() {
    for handles in [true, false] {
        let mut w = Win::new();
        let root = w.root();
        let card = w.add(root, "card", [0.0, 0.0, 300.0, 300.0], TAKES);
        w.phases.lease().body_mut::<Pad>(card).unwrap().handles = handles;
        let grip = w.add(
            card,
            "grip",
            [10.0, 10.0, 50.0, 50.0],
            As {
                captures: true,
                ..TAKES
            },
        );
        w.frame();
        w.send(&[down(20.0, 20.0)]);
        assert_eq!(w.phases.captor(), Some(grip));
        w.phases.lease().unmount(grip).unwrap();
        let log = w.send(&[mv(21.0, 21.0), up(21.0, 21.0)]);
        let cancels = Win::only(&log, "cancel");
        if handles {
            assert_eq!(cancels, ["card cancel"], "{log:?}");
        } else {
            assert!(cancels.is_empty(), "{log:?}");
        }
        assert!(Win::only(&log, "up").is_empty(), "swallowed: {log:?}");
    }
}

/// A captor gets the wheel; the pointer leaving the window during the
/// capture sends nothing; `release` ends the capture and re-tests the
/// hover.
#[test]
fn a_captor_gets_the_wheel_and_can_release() {
    let mut w = Win::new();
    let root = w.root();
    w.add(
        root,
        "knob",
        [100.0, 100.0, 50.0, 50.0],
        As {
            releases: true,
            ..CAPTURES
        },
    );
    w.add(root, "other", [400.0, 400.0, 50.0, 50.0], HANDLES);
    w.frame();
    w.send(&[down(110.0, 110.0)]);
    assert_eq!(w.send(&[wheel(1.0)]), ["knob wheel 1 at 10 10"]);
    assert!(w.send(&[Input::Leave { stamp: stamp() }]).is_empty());
    assert_eq!(
        w.send(&[mv(420.0, 420.0)]),
        [
            "knob drag 10 10 to 320 320",
            "knob move 320 320",
            "knob leave",
            "other enter"
        ]
    );
    assert_eq!(w.phases.captor(), None);
}

/// `OVERLAY` is fixed at mount: setting it on a mounted root keeps the
/// root's band and re-tests nothing. A `POINTER` change re-tests the
/// hover with no frame: the node that answers changes.
#[test]
fn a_pointer_change_re_tests_the_hover_without_a_frame() {
    let mut w = Win::new();
    let first = w.add_root("first", PLAIN);
    w.add(first, "under", [0.0, 0.0, 100.0, 100.0], TAKES);
    let second = w.add_root("second", PLAIN);
    let over = w.add(second, "over", [0.0, 0.0, 100.0, 100.0], TAKES);
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    w.phases.rehover(w.now);
    assert_eq!(w.phases.hovered().count(), 1);
    w.phases
        .lease()
        .set_flags(first, NodeFlags::OVERLAY)
        .unwrap();
    w.phases.rehover(w.now);
    assert!(w.take().is_empty(), "OVERLAY is fixed at mount");
    w.phases.lease().set_flags(over, NodeFlags::NONE).unwrap();
    w.phases.rehover(w.now);
    assert_eq!(w.take(), ["over leave", "under enter"]);
}

/// A press whose target unmounts before its up is cancelled, and the up
/// is swallowed: nothing under the pointer gets it.
#[test]
fn a_press_whose_target_unmounts_is_cancelled() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "card", [0.0, 0.0, 300.0, 300.0], HANDLES);
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], HANDLES);
    w.frame();
    w.send(&[down(10.0, 10.0)]);
    w.phases.lease().unmount(row).unwrap();
    let log = w.send(&[up(10.0, 10.0)]);
    assert!(Win::only(&log, "up").is_empty(), "swallowed: {log:?}");
}

/// A stale id on the hover chain reaches nothing, even when its slot
/// holds a new node: the node that left hears its `Leave` from its own kept
/// body (F-819), and the new node in its slot hears nothing until the
/// pointer enters it.
#[test]
fn a_stale_hover_target_reaches_nothing() {
    let mut w = Win::new();
    let root = w.root();
    let old = w.add(root, "old", [0.0, 0.0, 100.0, 100.0], TAKES);
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    w.phases.lease().unmount(old).unwrap();
    w.phases.lease().body_mut::<Pad>(root).unwrap().kids.clear();
    let new = w.add(root, "new", [500.0, 500.0, 100.0, 100.0], TAKES);
    assert_eq!(new.index(), old.index(), "the slot is reused");
    w.frame();
    assert_eq!(w.send(&[mv(900.0, 900.0)]), ["old leave"]);
    assert_eq!(w.send(&[mv(550.0, 550.0)]), ["new enter", "new move 50 50"]);
}

/// F-819: a hovered subtree that unmounts hears `Leave` once, deepest
/// first, before the next input, from its kept bodies; the rest of the
/// chain hears nothing new.
#[test]
fn a_hovered_node_that_unmounts_hears_leave_once() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 500.0, 500.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 200.0, 200.0], TAKES);
    w.add(b, "c", [10.0, 10.0, 50.0, 50.0], TAKES);
    w.frame();
    w.send(&[mv(25.0, 25.0)]);
    w.phases.lease().unmount(b).unwrap();
    w.phases.lease().body_mut::<Pad>(a).unwrap().kids.clear();
    w.frame();
    assert_eq!(
        w.send(&[mv(400.0, 400.0)]),
        ["c leave", "b leave", "a move 400 400"]
    );
    assert_eq!(w.send(&[mv(401.0, 401.0)]), ["a move 401 401"]);
    assert_eq!(w.phases.hovered().collect::<Vec<_>>(), [a]);
}

/// F-819: a node whose own handler unmounts it while hovered hears its
/// `Leave` after that input, in the same dispatch, once.
#[test]
fn a_node_that_unmounts_itself_hears_leave() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], HANDLES);
    w.phases.lease().body_mut::<Pad>(row).unwrap().unmounts_on = ("down", Some(row));
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    assert_eq!(w.send(&[down(10.0, 10.0)]), ["row down 10 10", "row leave"]);
    assert!(w.send(&[up(10.0, 10.0)]).is_empty(), "once");
    assert!(w.send(&[mv(20.0, 20.0)]).is_empty(), "once");
}

/// F-819: the flag is set before `Enter` runs: a node whose `Enter` handler
/// unmounts it hears its `Leave` after that input.
#[test]
fn a_node_that_unmounts_itself_on_enter_hears_leave() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    w.phases.lease().body_mut::<Pad>(row).unwrap().unmounts_on = ("enter", Some(row));
    w.frame();
    assert_eq!(w.send(&[mv(10.0, 10.0)]), ["row enter", "row leave"]);
    assert!(w.send(&[mv(20.0, 20.0)]).is_empty(), "once");
}

/// F-819: the flag is cleared before `Leave` runs: a node whose `Leave`
/// handler unmounts it hears no second one.
#[test]
fn a_node_that_unmounts_itself_on_leave_hears_one() {
    let mut w = Win::new();
    let root = w.root();
    let d = w.add(root, "d", [300.0, 300.0, 100.0, 100.0], TAKES);
    w.add(root, "e", [0.0, 0.0, 100.0, 100.0], TAKES);
    w.phases.lease().body_mut::<Pad>(d).unwrap().unmounts_on = ("leave", Some(d));
    w.frame();
    w.send(&[mv(350.0, 350.0)]);
    assert_eq!(
        w.send(&[mv(50.0, 50.0)]),
        ["d leave", "e enter", "e move 50 50"]
    );
}

/// F-819: an unmount the hover chain never reached delivers nothing, and a
/// node the pointer left before its unmount hears no second `Leave`.
#[test]
fn an_unmount_off_the_chain_delivers_nothing() {
    let mut w = Win::new();
    let root = w.root();
    let d = w.add(root, "d", [300.0, 300.0, 100.0, 100.0], TAKES);
    w.add(root, "e", [0.0, 0.0, 100.0, 100.0], TAKES);
    w.frame();
    w.send(&[mv(350.0, 350.0)]);
    assert_eq!(
        w.send(&[mv(50.0, 50.0)]),
        ["d leave", "e enter", "e move 50 50"]
    );
    w.phases.lease().unmount(d).unwrap();
    // The root places its children by order: e keeps its place.
    w.phases
        .lease()
        .body_mut::<Pad>(root)
        .unwrap()
        .kids
        .remove(0);
    w.frame();
    assert_eq!(w.send(&[mv(51.0, 51.0)]), ["e move 51 51"]);
}

/// F-819: what a gone node asks while it hears its `Leave` is dropped: it
/// takes no capture (the node under the pointer hears the move), and its
/// lease's focus ask lands nowhere.
#[test]
fn a_gone_nodes_asks_are_dropped() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    let focusable = As {
        flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let other = w.add(root, "other", [400.0, 400.0, 200.0, 200.0], focusable);
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(row).unwrap();
        pad.captures_on = "leave";
        pad.leases_focus = ("leave", Some(other));
    }
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    w.phases.lease().unmount(row).unwrap();
    // The root places its children by order: other keeps its place.
    w.phases
        .lease()
        .body_mut::<Pad>(root)
        .unwrap()
        .kids
        .remove(0);
    w.frame();
    assert_eq!(
        w.send(&[mv(500.0, 500.0)]),
        ["row leave", "other enter", "other move 100 100"]
    );
    assert_eq!(w.phases.captor(), None);
    assert_eq!(w.phases.focused(), None);
}

/// F-819: a kept body's `Leave` handler that unmounts another hovered node
/// adds it to the list, and it hears in the same check.
#[test]
fn a_leave_that_unmounts_another_hovered_node_is_heard_at_once() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 500.0, 500.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 200.0, 200.0], TAKES);
    let c = w.add(b, "c", [10.0, 10.0, 50.0, 50.0], TAKES);
    w.phases.lease().body_mut::<Pad>(c).unwrap().unmounts_on = ("leave", Some(a));
    w.frame();
    w.send(&[mv(25.0, 25.0)]);
    w.phases.lease().unmount(b).unwrap();
    assert_eq!(w.send(&[mv(26.0, 26.0)]), ["c leave", "b leave", "a leave"]);
    assert_eq!(w.phases.hovered().count(), 0);
}

/// F-819: a `Leave` a hover change sends, whose handler unmounts a hovered
/// ancestor: the ancestor hears its own after that input, and the node
/// that was joining under it hears nothing.
#[test]
fn a_leave_in_a_hover_change_that_unmounts_a_hovered_ancestor() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 500.0, 500.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 100.0, 100.0], TAKES);
    w.add(a, "d", [300.0, 300.0, 100.0, 100.0], TAKES);
    w.phases.lease().body_mut::<Pad>(b).unwrap().unmounts_on = ("leave", Some(a));
    w.frame();
    w.send(&[mv(20.0, 20.0)]);
    assert_eq!(w.send(&[mv(350.0, 350.0)]), ["b leave", "a leave"]);
    assert!(w.send(&[mv(351.0, 351.0)]).is_empty(), "once");
}

/// F-819: a hovered ancestor a hover change's `Leave` unmounts hears its own
/// next, deepest first, from its origin on the old chain, before the node
/// that joins beside it hears its `Enter`.
#[test]
fn a_leave_that_unmounts_an_ancestor_beside_the_new_chain() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [20.0, 30.0, 200.0, 200.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 50.0, 50.0], TAKES);
    w.add(root, "d", [300.0, 300.0, 100.0, 100.0], TAKES);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(a).unwrap().origins = true;
        lease.body_mut::<Pad>(b).unwrap().unmounts_on = ("leave", Some(a));
    }
    w.frame();
    w.send(&[mv(40.0, 50.0)]);
    assert_eq!(
        w.send(&[mv(350.0, 350.0)]),
        ["b leave", "a leave @20 30", "d enter", "d move 50 50"]
    );
}

/// F-819: as the pointer leaves the window, a hovered ancestor a `Leave`
/// unmounts hears its own next, from its origin, before the live node above
/// it.
#[test]
fn a_leave_with_the_window_that_unmounts_an_ancestor() {
    let mut w = Win::new();
    let root = w.root();
    let top = w.add(root, "top", [0.0, 0.0, 500.0, 500.0], TAKES);
    let a = w.add(top, "a", [20.0, 30.0, 200.0, 200.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 50.0, 50.0], TAKES);
    {
        let mut lease = w.phases.lease();
        lease.body_mut::<Pad>(a).unwrap().origins = true;
        lease.body_mut::<Pad>(b).unwrap().unmounts_on = ("leave", Some(a));
    }
    w.frame();
    w.send(&[mv(40.0, 50.0)]);
    assert_eq!(
        w.send(&[Input::Leave { stamp: stamp() }]),
        ["b leave", "a leave @20 30", "top leave"]
    );
}

/// F-819: a joining node whose `Enter` unmounts it hears its `Leave` before
/// the move goes on to its parent.
#[test]
fn a_node_that_unmounts_itself_on_enter_hears_leave_before_the_move() {
    let mut w = Win::new();
    let root = w.root();
    let p = w.add(root, "p", [0.0, 0.0, 300.0, 300.0], HANDLES);
    let row = w.add(p, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    w.phases.lease().body_mut::<Pad>(row).unwrap().unmounts_on = ("enter", Some(row));
    w.frame();
    assert_eq!(
        w.send(&[mv(10.0, 10.0)]),
        ["p enter", "row enter", "row leave", "p move 10 10"]
    );
}

/// F-819: a hovered node a deadline's handler unmounts hears its `Leave`
/// before the input the deadline fired ahead of.
#[test]
fn a_hovered_node_a_deadline_unmounts_hears_leave_before_the_input() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    let keys = As {
        flags: NodeFlags::KEYS | NodeFlags::FOCUSABLE,
        handles: true,
        ..PLAIN
    };
    let timer = w.add(root, "timer", [400.0, 400.0, 10.0, 10.0], keys);
    w.phases.lease().body_mut::<Pad>(timer).unwrap().unmounts_on = ("deadline", Some(row));
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    w.phases.lease().focus(Some(timer));
    w.phases.rehover(w.now);
    w.take();
    assert!(w.phases.lease().arm_deadline(timer, Some(w.now)));
    let log = w.send(&[Input::Key {
        key: Key::Named(NamedKey::Enter),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }]);
    assert_eq!(log[..2], ["timer deadline", "row leave"], "{log:?}");
    assert!(log[2].starts_with("timer key"), "{log:?}");
}

/// F-819: a hovered node a `Cancel` handler unmounts (the press's target
/// went) hears its `Leave` before the input that follows.
#[test]
fn a_hovered_node_a_cancel_unmounts_hears_leave_before_the_input() {
    let mut w = Win::new();
    let root = w.root();
    let p = w.add(root, "p", [0.0, 0.0, 300.0, 300.0], HANDLES);
    let row = w.add(p, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    let keys = As {
        flags: NodeFlags::KEYS | NodeFlags::FOCUSABLE,
        handles: true,
        ..PLAIN
    };
    let k = w.add(root, "k", [400.0, 400.0, 10.0, 10.0], keys);
    w.phases.lease().body_mut::<Pad>(p).unwrap().unmounts_on = ("cancel", Some(p));
    w.frame();
    w.send(&[mv(10.0, 10.0), down(10.0, 10.0)]);
    w.phases.lease().focus(Some(k));
    w.phases.rehover(w.now);
    w.phases.lease().unmount(row).unwrap();
    w.take();
    let log = w.send(&[Input::Key {
        key: Key::Named(NamedKey::Enter),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: stamp(),
    }]);
    assert_eq!(log[..3], ["row leave", "p cancel", "p leave"], "{log:?}");
    assert!(log[3].starts_with("k key"), "{log:?}");
}

/// F-819: a down's handler that unmounts its hovered node and asks the
/// focus for another: the gone node hears its `Leave` before the focus
/// moves.
#[test]
fn a_gone_nodes_leave_comes_before_the_focus_its_input_asked() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], HANDLES);
    let focusable = As {
        flags: NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let other = w.add(root, "other", [400.0, 400.0, 20.0, 20.0], focusable);
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(row).unwrap();
        pad.leases_focus = ("down", Some(other));
        pad.unmounts_on = ("down", Some(row));
    }
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    let log = w.send(&[down(10.0, 10.0)]);
    assert_eq!(log[..2], ["row down 10 10", "row leave"], "{log:?}");
    assert!(log[2].starts_with("other gained"), "{log:?}");
    assert_eq!(w.phases.focused(), Some(other));
}

/// F-819: what a node a handler unmounted asks in its `Leave` (a capture,
/// a focus through its lease) is dropped at once, not held by the gone node
/// until the next input's check; the same lease ask from a live node's
/// `Leave` lands.
#[test]
fn a_gone_nodes_lease_focus_is_dropped() {
    fn win() -> (Win, NodeId) {
        let mut w = Win::new();
        let root = w.root();
        let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], HANDLES);
        let focusable = As {
            flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE,
            ..PLAIN
        };
        let other = w.add(root, "other", [400.0, 400.0, 200.0, 200.0], focusable);
        {
            let mut lease = w.phases.lease();
            let pad = lease.body_mut::<Pad>(row).unwrap();
            pad.unmounts_on = ("down", Some(row));
            pad.captures_on = "leave";
            pad.leases_focus = ("leave", Some(other));
        }
        w.frame();
        w.send(&[mv(10.0, 10.0)]);
        (w, other)
    }
    let (mut w, other) = win();
    w.send(&[mv(500.0, 500.0)]);
    assert_eq!(w.phases.focused(), Some(other), "a live node's ask lands");
    let (mut w, _) = win();
    assert_eq!(w.send(&[down(10.0, 10.0)]), ["row down 10 10", "row leave"]);
    assert_eq!(w.phases.captor(), None);
    w.send(&[up(10.0, 10.0)]);
    assert_eq!(w.phases.focused(), None, "the gone node's ask is dropped");
}

/// F-819: a focus a live `Leave` handler asks through its lease, still
/// waiting when a hovered node it unmounted hears its own `Leave` and asks
/// another, lands; the gone node's does not.
#[test]
fn a_live_focus_ask_outlives_a_gone_nodes() {
    let mut w = Win::new();
    let root = w.root();
    let a = w.add(root, "a", [0.0, 0.0, 200.0, 200.0], TAKES);
    let b = w.add(a, "b", [10.0, 10.0, 50.0, 50.0], TAKES);
    w.add(root, "d", [300.0, 300.0, 100.0, 100.0], TAKES);
    let focusable = As {
        flags: NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let live_pick = w.add(root, "g", [600.0, 0.0, 10.0, 10.0], focusable);
    let gone_pick = w.add(root, "h", [700.0, 0.0, 10.0, 10.0], focusable);
    {
        let mut lease = w.phases.lease();
        let pad = lease.body_mut::<Pad>(b).unwrap();
        pad.leases_focus = ("leave", Some(live_pick));
        pad.unmounts_on = ("leave", Some(a));
        lease.body_mut::<Pad>(a).unwrap().leases_focus = ("leave", Some(gone_pick));
    }
    w.frame();
    w.send(&[mv(20.0, 20.0)]);
    assert_eq!(
        Win::only(&w.send(&[mv(350.0, 350.0)]), "leave"),
        ["b leave", "a leave"]
    );
    assert_eq!(w.phases.focused(), Some(live_pick));
}

/// F-819: a captor that unmounts while it holds the pointer, and hears its
/// `Leave` before its capture ends (a second button's focus move, whose
/// `FocusLost` handler unmounts it), cannot hand its capture on there.
#[test]
fn a_gone_captors_leave_cannot_pass_its_capture() {
    let mut w = Win::new();
    let root = w.root();
    let holds = As {
        flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS,
        ..CAPTURES
    };
    let c = w.add(root, "c", [0.0, 0.0, 300.0, 50.0], holds);
    let other = w.add(root, "other", [400.0, 400.0, 100.0, 100.0], TAKES);
    let focusable = As {
        flags: NodeFlags::FOCUSABLE,
        ..PLAIN
    };
    let f = w.add(root, "f", [600.0, 0.0, 50.0, 50.0], focusable);
    w.phases.lease().body_mut::<Pad>(c).unwrap().passes_on = ("leave", Some(other));
    w.frame();
    w.send(&[mv(10.0, 10.0), down(10.0, 10.0)]);
    assert_eq!(w.phases.captor(), Some(c), "control: it holds the pointer");
    w.phases.lease().focus(Some(f));
    w.send(&[]);
    assert_eq!(w.phases.focused(), Some(f));
    w.phases.lease().body_mut::<Pad>(f).unwrap().unmounts_on = ("lost", Some(c));
    let log = w.send(&[Input::Down {
        button: Button::Secondary,
        at: Point::new(10.0, 10.0),
        modifiers: Modifiers::NONE,
        stamp: stamp(),
    }]);
    assert!(log.iter().any(|line| line == "c leave"), "{log:?}");
    assert_ne!(w.phases.captor(), Some(other), "{log:?}");
}

/// F-819: a node the pointer left with the window hears no second `Leave`
/// at its unmount.
#[test]
fn a_node_left_with_the_window_hears_no_second_leave() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], TAKES);
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    assert_eq!(w.send(&[Input::Leave { stamp: stamp() }]), ["row leave"]);
    w.phases.lease().unmount(row).unwrap();
    w.frame();
    assert!(w.send(&[mv(500.0, 500.0)]).is_empty());
}

/// F-819: a hovered captor that unmounts hears `Leave` once, and its
/// capture ends.
#[test]
fn a_hovered_captor_that_unmounts_hears_leave_once() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], CAPTURES);
    w.frame();
    w.send(&[mv(10.0, 10.0), down(10.0, 10.0)]);
    assert_eq!(w.phases.captor(), Some(row), "positive control");
    w.phases.lease().unmount(row).unwrap();
    w.frame();
    let log = w.send(&[up(10.0, 10.0)]);
    assert_eq!(Win::only(&log, "row"), ["row leave"]);
    assert_eq!(w.phases.captor(), None);
    assert!(w.send(&[mv(20.0, 20.0)]).is_empty(), "once");
}

/// F-819: a node that unmounts itself with a hovered child: both hear
/// `Leave` after that input, the child first.
#[test]
fn a_self_unmount_with_a_hovered_child_leaves_deepest_first() {
    let mut w = Win::new();
    let root = w.root();
    let row = w.add(root, "row", [0.0, 0.0, 300.0, 50.0], HANDLES);
    w.add(row, "cell", [0.0, 0.0, 100.0, 50.0], TAKES);
    w.phases.lease().body_mut::<Pad>(row).unwrap().unmounts_on = ("down", Some(row));
    w.frame();
    w.send(&[mv(10.0, 10.0)]);
    let log = w.send(&[down(10.0, 10.0)]);
    assert_eq!(Win::only(&log, "leave"), ["cell leave", "row leave"]);
    assert!(w.send(&[up(10.0, 10.0)]).is_empty(), "once");
}

/// A 300 x 50 row that makes one state at its init and writes to it on its
/// `Leave`, logging whether the write landed; with `own` it unmounts itself
/// on a down.
struct Owning {
    st: Option<StateId<u32>>,
    own: bool,
    log: Log,
}

impl Body for Owning {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        self.st = cx.state(|_| 0);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(300.0, 50.0)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match event {
            Event::Leave => {
                let landed = self
                    .st
                    .and_then(|st| cx.update(st, |n, _| *n += 1))
                    .is_some();
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("row leave landed {landed}"));
            }
            Event::Down { .. } if self.own => {
                let node = cx.node();
                cx.lease().unmount(node).unwrap();
            }
            _ => {}
        }
        Handled::No
    }
}

/// F-819: a gone node hears its `Leave` after its own states are freed:
/// its write to one does nothing, nothing panics, and the window's states
/// go back to their count, whether a lease or its own handler unmounted it.
#[test]
fn a_gone_nodes_write_to_its_freed_state_does_nothing() {
    for own in [false, true] {
        let mut w = Win::new();
        let root = w.root();
        let base = w.phases.state_count();
        let spec = MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(1)).init()
        };
        let body = Owning {
            st: None,
            own,
            log: Arc::clone(&w.log),
        };
        let row = w
            .phases
            .lease()
            .mount(Some(root), At::End, spec, body)
            .unwrap();
        w.frame();
        assert_eq!(w.phases.state_count(), base + 1, "own {own}: made at init");
        w.send(&[mv(10.0, 10.0)]);
        let log = if own {
            // Heard after the down that unmounted it.
            w.send(&[down(10.0, 10.0)])
        } else {
            // Heard at the next input's check.
            w.phases.lease().unmount(row).unwrap();
            w.frame();
            w.send(&[mv(11.0, 11.0)])
        };
        assert_eq!(
            Win::only(&log, "leave"),
            ["row leave landed false"],
            "own {own}"
        );
        assert_eq!(w.phases.state_count(), base, "own {own}: freed");
    }
}

/// With no focus, a key goes to the last root with `KEYS`: a tooltip root
/// without it does not silence the main root, and a modal root with it
/// takes the key.
#[test]
fn a_key_goes_to_the_last_root_with_keys() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let tip = w.add_root("tip", PLAIN);
    w.frame();
    let mut pending = Pending::new();
    let key = |pending: &mut Pending| {
        let text = pending.text("a");
        pending.push(Input::Key {
            key: Key::Character('a'),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text,
            command: None,
            stamp: stamp(),
        });
    };
    key(&mut pending);
    w.phases.dispatch(&mut pending, w.now);
    assert_eq!(w.take(), [r#"root key Character('a') "a" @0 0"#]);
    w.phases.lease().set_flags(tip, NodeFlags::KEYS).unwrap();
    key(&mut pending);
    w.phases.dispatch(&mut pending, w.now);
    assert_eq!(w.take(), [r#"tip key Character('a') "a" @0 0"#]);
}

/// Between barriers a dispatch delivers one move and one wheel sum, the
/// wheel at the newest position; an empty queue costs nothing.
#[test]
fn a_span_dispatches_one_move_and_one_wheel() {
    let mut w = Win::new();
    let root = w.root();
    w.add(root, "list", [0.0, 0.0, 500.0, 500.0], HANDLES);
    w.frame();
    let before = w.phases.visits();
    w.phases.dispatch(&mut w.pending, w.now);
    assert_eq!(w.phases.visits(), before, "nothing waiting, nothing done");
    let log = w.send(&[
        mv(10.0, 10.0),
        wheel(1.0),
        mv(20.0, 20.0),
        wheel(2.0),
        mv(30.0, 30.0),
    ]);
    assert_eq!(
        log,
        ["list enter", "list move 30 30", "list wheel 3 at 30 30"]
    );
    let step = w.phases.visits().since(before);
    assert_eq!((step.dispatches(), step.hit_tests()), (2, 2));
    assert_eq!(step.total(), 0, "input is counted apart");
}

const OVERLAY: As = As {
    flags: NodeFlags::OVERLAY,
    ..PLAIN
};

/// Under a plain root, `POINTER` in a nested overlay (the `OVERLAY` node
/// or a node under it) is refused at mount and in `set_flags`, in every
/// build, and the flags stay. In an overlay root every node may take
/// pointer input, an `OVERLAY` node under it too.
#[test]
fn pointer_in_a_nested_overlay_is_refused_under_a_plain_root() {
    let mut w = Win::new();
    let root = w.root();
    let at = [0.0, 0.0, 100.0, 100.0];
    let crosshair = w.add(root, "crosshair", at, OVERLAY);
    let refused = NodeError::PointerInNestedOverlay;
    assert_eq!(w.try_add(crosshair, "dot", at, TAKES), Err(refused));
    let pointer_overlay = As {
        flags: NodeFlags::OVERLAY | NodeFlags::POINTER,
        ..PLAIN
    };
    assert_eq!(
        w.try_add(root, "pointer overlay", at, pointer_overlay),
        Err(refused)
    );
    let deep = w.add(crosshair, "group", at, PLAIN);
    assert_eq!(w.try_add(deep, "deep dot", at, TAKES), Err(refused));
    {
        let mut lease = w.phases.lease();
        assert_eq!(lease.set_flags(deep, NodeFlags::POINTER), Err(refused));
        assert_eq!(
            lease.set_flags(crosshair, pointer_overlay.flags),
            Err(refused)
        );
    }
    let flags = |w: &Win, node| w.phases.tree.table.node(node).map(NodeRef::flags);
    assert_eq!(
        flags(&w, deep),
        Some(NodeFlags::OVERLAY),
        "mounted under an OVERLAY node it is one; a refused change keeps the flags"
    );
    assert_eq!(flags(&w, crosshair), Some(NodeFlags::OVERLAY));

    // A plain node and an overlay root's nodes take pointer input.
    assert!(w.try_add(root, "button", at, TAKES).is_ok());
    let overlay = w.add_root("menu", OVERLAY);
    assert!(w.try_add(overlay, "item", at, TAKES).is_ok());
    let band = w.add(overlay, "band", at, OVERLAY);
    assert!(w.try_add(band, "band item", at, TAKES).is_ok());
}

/// An overlay segment ([`SegmentSpec::overlay`]) is an `OVERLAY` node,
/// though its spec's flags do not say so. Under a plain root, one that
/// would take `POINTER` is refused, at mount and in `set_flags`, and so is
/// a `POINTER` node under it. A table root with that segment is an overlay
/// root: there all three are taken.
#[test]
fn a_pointer_overlay_segment_is_refused_under_a_plain_root() {
    let mut w = Win::new();
    let root = w.root();
    let segment = |flags| {
        MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(1))
        }
        .segment(SegmentSpec {
            overlay: true,
            root: false,
        })
    };
    let mount = |w: &mut Win, parent, spec| {
        let pad = Win::pad(&w.log, "popup", 100.0, 100.0, TAKES);
        w.phases.lease().mount(parent, At::End, spec, pad)
    };
    let refused = NodeError::PointerInNestedOverlay;
    let at = [0.0, 0.0, 100.0, 100.0];
    assert_eq!(
        mount(&mut w, Some(root), segment(NodeFlags::POINTER)),
        Err(refused)
    );
    let popup = mount(&mut w, Some(root), segment(NodeFlags::NONE)).expect("no POINTER");
    assert_eq!(w.try_add(popup, "item", at, TAKES), Err(refused));
    assert_eq!(
        w.phases.lease().set_flags(popup, NodeFlags::POINTER),
        Err(refused)
    );
    let flags = |w: &Win, node| w.phases.tree.table.node(node).map(NodeRef::flags);
    assert_eq!(
        flags(&w, popup).map(|flags| flags.contains(NodeFlags::POINTER)),
        Some(false),
        "a refused change keeps the flags"
    );

    // In an overlay root.
    let menu = mount(&mut w, None, segment(NodeFlags::NONE)).expect("a root");
    let both = NodeFlags::OVERLAY | NodeFlags::POINTER;
    let popup = mount(&mut w, Some(menu), segment(NodeFlags::POINTER)).expect("taken");
    assert!(flags(&w, popup).is_some_and(|flags| flags.contains(both)));
    let item = w.add(menu, "item", at, TAKES);
    assert!(flags(&w, item).is_some_and(|flags| flags.contains(both)));
    let plain = mount(&mut w, Some(menu), segment(NodeFlags::NONE)).expect("taken");
    assert_eq!(
        w.phases.lease().set_flags(plain, NodeFlags::POINTER),
        Ok(NodeFlags::OVERLAY | NodeFlags::PAINTS | NodeFlags::ORIGIN)
    );
    assert!(flags(&w, plain).is_some_and(|flags| flags.contains(both)));
}

/// A hit inside an overlay root reaches a node under an `OVERLAY` node
/// there: in an overlay root sibling order is draw order, so the debug hit
/// check lets it through.
#[test]
fn a_hit_under_an_overlay_node_in_an_overlay_root_reaches_it() {
    let mut w = Win::new();
    let menu = w.add_root("menu", OVERLAY);
    let band = w.add(menu, "band", [0.0, 0.0, 100.0, 100.0], OVERLAY);
    w.add(band, "item", [0.0, 0.0, 50.0, 50.0], HANDLES);
    w.frame();
    let log = w.send(&[down(10.0, 10.0)]);
    assert_eq!(Win::only(&log, "down"), ["item down 10 10"]);
}

/// `OVERLAY` is fixed at mount, so `set_flags` keeps it and no flags change
/// can nest a `POINTER` node. A node below a plain root asked to gain
/// `OVERLAY` over one keeps its flags, and so does an overlay root asked to
/// lose it over one under a nested `OVERLAY` node. Only a `POINTER` change
/// is checked, as `pointer_in_a_nested_overlay_is_refused_under_a_plain_root`
/// shows.
#[test]
fn an_overlay_change_keeps_the_overlay_fixed_at_mount() {
    let mut w = Win::new();
    let root = w.root();
    let at = [0.0, 0.0, 100.0, 100.0];
    let overlay = |w: &Win, node| {
        w.phases
            .tree
            .table
            .node(node)
            .map(|node| node.flags().contains(NodeFlags::OVERLAY))
    };
    let set = |w: &mut Win, node, to| w.phases.lease().set_flags(node, to);

    // Below a plain root: OVERLAY asked for over a POINTER grandchild.
    let crosshair = w.add(root, "crosshair", at, PLAIN);
    let group = w.add(crosshair, "group", at, PLAIN);
    let dot = w.add(group, "dot", at, TAKES);
    assert_eq!(
        set(&mut w, crosshair, NodeFlags::OVERLAY),
        Ok(NodeFlags::NONE)
    );
    assert_eq!(
        overlay(&w, crosshair),
        Some(false),
        "OVERLAY is fixed at mount"
    );
    assert_eq!(overlay(&w, dot), Some(false));

    // An overlay root asked to lose OVERLAY over a POINTER node under a
    // nested OVERLAY node.
    let menu = w.add_root("menu", OVERLAY);
    let band = w.add(menu, "band", at, OVERLAY);
    let inner = w.add(band, "inner", at, PLAIN);
    w.add(inner, "band item", at, TAKES);
    let old = set(&mut w, menu, NodeFlags::NONE).expect("kept, not refused");
    assert!(old.contains(NodeFlags::OVERLAY));
    assert_eq!(overlay(&w, menu), Some(true), "OVERLAY is fixed at mount");
}

/// Every input flag is one bit, and no two share one.
#[test]
fn every_input_flag_is_its_own_bit() {
    let mut seen = 0_u8;
    for flag in super::dispatch::INPUT_FLAGS {
        assert_eq!(flag.count_ones(), 1, "{flag:#010b} is one bit");
        assert_eq!(seen & flag, 0, "{flag:#010b} is taken twice");
        seen |= flag;
    }
}
/// A press of `a`, its repeat (`repeat`), or its release (`!pressed`),
/// with no text.
fn key_a_as(pressed: bool, repeat: bool) -> Input {
    Input::Key {
        key: Key::Character('a'),
        code: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
        text: crate::input::Text::EMPTY,
        command: None,
        stamp: stamp(),
    }
}

/// A press of `a`, or its repeat.
fn key_a(repeat: bool) -> Input {
    key_a_as(true, repeat)
}

/// `name` heard the key `a`, at the origin `at`.
fn heard_a(name: &str, at: &str) -> String {
    format!(r#"{name} key Character('a') "" @{at}"#)
}

/// What a press of `a` reached, its key lines only.
fn press_a(w: &mut Win) -> Vec<String> {
    Win::only(&w.send(&[key_a(false)]), "key")
}

const KEYS_ONLY: As = As {
    flags: NodeFlags::KEYS,
    ..PLAIN
};

/// With no focus a key goes to the key home first (F-932), then to the
/// last root with `KEYS` when it passes; it takes its repeat as it takes
/// its press. Named as the root, the root hears a key once; without
/// `KEYS` it hears none; a node not mounted is not named.
#[test]
fn with_no_focus_a_key_goes_to_the_key_home_first() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let home = w.add(root, "home", [10.0, 20.0, 100.0, 100.0], KEYS_ONLY);
    w.frame();
    let (root_a, home_a) = (heard_a("root", "0 0"), heard_a("home", "10 20"));
    assert_eq!(
        w.send(&[key_a(false)]),
        slice::from_ref(&root_a),
        "none named"
    );
    w.phases.lease().set_key_home(home, true);
    assert_eq!(w.phases.lease().key_home(), Some(home));
    assert_eq!(
        w.send(&[key_a(false)]),
        [home_a.clone(), root_a.clone()],
        "it passed it on"
    );
    w.phases.lease().body_mut::<Pad>(home).unwrap().handles = true;
    assert_eq!(
        w.send(&[key_a(false), key_a(true)]),
        [home_a.clone(), home_a.clone()],
        "it took the press and its repeat"
    );
    w.phases.lease().set_key_home(root, true);
    assert_eq!(w.send(&[key_a(false)]), slice::from_ref(&root_a), "once");
    w.phases.lease().set_key_home(root, false);
    assert_eq!(w.send(&[key_a(false)]), [home_a], "the root dropped");
    w.phases.lease().set_flags(home, NodeFlags::NONE).unwrap();
    assert_eq!(w.send(&[key_a(false)]), [root_a], "no KEYS");
    w.phases.lease().set_key_home(home, false);
    let gone = w.add(root, "gone", [0.0, 0.0, 10.0, 10.0], KEYS_ONLY);
    w.phases.lease().unmount(gone).unwrap();
    w.phases.lease().set_key_home(gone, true);
    assert!(w.phases.tree.key_homes().is_none(), "none named");
}

/// A window keeps four key homes, the newest first: naming one again makes
/// it the newest, a fifth drops the oldest, and an unmounted one gives up
/// its place when a naming needs it, so homes that come and go (sheets)
/// never push out the first.
#[test]
fn a_window_keeps_four_key_homes_the_newest_first() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let names = ["a", "b", "c", "d", "e"];
    let homes = names.map(|name| w.add(root, name, [0.0, 0.0, 10.0, 10.0], KEYS_ONLY));
    w.frame();
    for &home in &homes[..4] {
        w.phases.lease().set_key_home(home, true);
    }
    assert_eq!(
        press_a(&mut w),
        [heard_a("d", "0 0"), heard_a("root", "0 0")]
    );
    w.phases.lease().set_key_home(homes[1], true);
    assert_eq!(press_a(&mut w)[0], heard_a("b", "0 0"), "named again");
    w.phases.lease().set_key_home(homes[4], true);
    assert_eq!(press_a(&mut w)[0], heard_a("e", "0 0"));
    // The four left are c, d, b and e: without KEYS each is passed over,
    // and a, the oldest, was dropped.
    for &home in &homes[1..] {
        w.phases.lease().set_flags(home, NodeFlags::NONE).unwrap();
    }
    assert_eq!(press_a(&mut w), [heard_a("root", "0 0")], "a was dropped");

    // Four homes that mount, are named and unmount leave the first one.
    let first = homes[0];
    w.phases.lease().set_key_home(first, true);
    for name in ["s1", "s2", "s3", "s4"] {
        let sheet = w.add(root, name, [0.0, 0.0, 10.0, 10.0], KEYS_ONLY);
        w.frame();
        w.phases.lease().set_key_home(sheet, true);
        assert_eq!(press_a(&mut w)[0], heard_a(name, "0 0"));
        w.phases.lease().unmount(sheet).unwrap();
        w.frame();
    }
    assert_eq!(
        press_a(&mut w),
        [heard_a("a", "0 0"), heard_a("root", "0 0")],
        "the first is still named"
    );
}

/// Unmounted key homes hear nothing and keep their places until a naming
/// needs one: four named and unmounted pass every key to the root, the
/// stale ids naming no node that took their slots, and a fifth named after
/// them frees all four and hears. The mounted ones keep their order when
/// the places of unmounted ones between them are freed.
#[test]
fn unmounted_key_homes_hear_nothing_and_a_fifth_takes_their_places() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let gone =
        ["g1", "g2", "g3", "g4"].map(|name| w.add(root, name, [0.0, 0.0, 10.0, 10.0], KEYS_ONLY));
    w.frame();
    for &home in &gone {
        w.phases.lease().set_key_home(home, true);
    }
    assert_eq!(press_a(&mut w)[0], heard_a("g4", "0 0"));
    for &home in &gone {
        w.phases.lease().unmount(home).unwrap();
    }
    w.frame();
    let root_a = heard_a("root", "0 0");
    assert_eq!(press_a(&mut w), slice::from_ref(&root_a), "stale homes");
    assert_eq!(w.phases.lease().key_home(), None);
    let named = |w: &Win| -> Vec<NodeId> {
        w.phases
            .tree
            .key_homes()
            .map(|homes| homes.newest_first().collect())
            .unwrap_or_default()
    };
    assert_eq!(
        named(&w).len(),
        4,
        "an unmount pays nothing: the places stay"
    );

    // A new node takes a gone one's slot; the stale id does not name it.
    let fifth = w.add(root, "fifth", [0.0, 0.0, 10.0, 10.0], KEYS_ONLY);
    w.frame();
    assert!(
        gone.iter().any(|home| home.index() == fifth.index()),
        "a slot is reused"
    );
    assert_eq!(press_a(&mut w), slice::from_ref(&root_a), "a reused slot");
    w.phases.lease().set_key_home(fifth, true);
    assert_eq!(named(&w), [fifth], "the four places freed");
    assert_eq!(press_a(&mut w), [heard_a("fifth", "0 0"), root_a]);

    // Live, gone, live, gone, then a new one: the live keep their order.
    let [l1, x1, l2, x2, l3] = ["l1", "x1", "l2", "x2", "l3"]
        .map(|name| w.add(root, name, [0.0, 0.0, 10.0, 10.0], KEYS_ONLY));
    w.frame();
    for home in [l1, x1, l2, x2] {
        w.phases.lease().set_key_home(home, true);
    }
    assert_eq!(
        named(&w),
        [x2, l2, x1, l1],
        "the fifth dropped as the oldest"
    );
    for home in [x1, x2] {
        w.phases.lease().unmount(home).unwrap();
    }
    w.frame();
    w.phases.lease().set_key_home(l3, true);
    assert_eq!(named(&w), [l3, l2, l1], "the live in their order");
}

/// The key home hears no key while a node has the focus, while it is
/// hidden, below a modal root, in a closing (inert) root, or while it holds
/// the key as its captor (it heard it first), and no older one hears it
/// then, so its press and repeats name one node. One inside the modal root
/// hears; each time the newest may not hear, the one before it does, and
/// an unmounted one hears nothing.
#[test]
fn the_key_home_hears_no_key_from_a_focus_hidden_under_a_modal_or_inert() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let home = w.add(root, "home", [0.0, 0.0, 100.0, 100.0], KEYS_ONLY);
    let field = w.add(
        root,
        "field",
        [0.0, 100.0, 50.0, 50.0],
        As {
            flags: NodeFlags::FOCUSABLE,
            ..PLAIN
        },
    );
    w.frame();
    w.phases.lease().set_key_home(home, true);
    let (root_a, home_a) = (heard_a("root", "0 0"), heard_a("home", "0 0"));
    assert_eq!(press_a(&mut w), [home_a.clone(), root_a.clone()]);

    w.phases.lease().focus(Some(field));
    assert_eq!(
        press_a(&mut w),
        [heard_a("field", "0 100"), root_a.clone()],
        "the focus's route"
    );
    w.phases.lease().focus(None);
    assert_eq!(press_a(&mut w), [home_a.clone(), root_a.clone()]);

    w.hide(root, 0, true);
    w.frame();
    assert_eq!(press_a(&mut w), slice::from_ref(&root_a), "hidden");
    w.hide(root, 0, false);
    w.frame();
    assert_eq!(press_a(&mut w), [home_a.clone(), root_a.clone()]);

    let sheet = w.add_root(
        "sheet",
        As {
            flags: NodeFlags::MODAL | NodeFlags::POINTER | NodeFlags::KEYS,
            ..PLAIN
        },
    );
    let inside = w.add(sheet, "inside", [0.0, 0.0, 100.0, 100.0], KEYS_ONLY);
    w.frame();
    let sheet_a = heard_a("sheet", "0 0");
    assert_eq!(
        press_a(&mut w),
        slice::from_ref(&sheet_a),
        "below a modal root"
    );
    w.phases.lease().set_key_home(inside, true);
    assert_eq!(
        press_a(&mut w),
        [heard_a("inside", "0 0"), sheet_a],
        "inside the modal root"
    );
    w.phases.lease().unmount(sheet).unwrap();
    w.frame();
    assert_eq!(
        press_a(&mut w),
        [home_a.clone(), root_a.clone()],
        "the sheet's gone: the one before"
    );

    let pop = w.add_root("pop", PLAIN);
    let inner = w.add(pop, "inner", [0.0, 0.0, 100.0, 100.0], KEYS_ONLY);
    w.frame();
    w.phases.lease().set_key_home(inner, true);
    assert_eq!(press_a(&mut w), [heard_a("inner", "0 0"), root_a.clone()]);
    let closing = w
        .phases
        .tree
        .table
        .set_core_flags(pop, NodeFlags::INERT, true);
    assert!(closing, "mounted");
    assert_eq!(
        press_a(&mut w),
        [home_a.clone(), root_a.clone()],
        "in a closing root: the one before"
    );
    w.phases.lease().unmount(pop).unwrap();
    assert_eq!(w.phases.lease().key_home(), Some(home));

    // A pop-up root that takes keys, above the home, hears first.
    let menu = w.add_root("menu", KEYS_ONLY);
    w.frame();
    assert_eq!(
        press_a(&mut w),
        [heard_a("menu", "0 0")],
        "below a KEYS root"
    );
    w.phases.lease().unmount(menu).unwrap();
    w.frame();

    // Its captor heard it first: it does not hear it again, and an older
    // home does not hear it either.
    let older = w.add(root, "older", [100.0, 0.0, 50.0, 50.0], KEYS_ONLY);
    w.frame();
    w.phases.lease().set_key_home(older, true);
    w.phases.lease().set_key_home(home, true);
    assert_eq!(press_a(&mut w), [home_a.clone(), root_a.clone()]);
    w.phases
        .lease()
        .set_flags(home, NodeFlags::KEYS | NodeFlags::POINTER)
        .unwrap();
    w.phases.lease().body_mut::<Pad>(home).unwrap().captures_on = "down";
    w.frame();
    let _ = w.send(&[mv(5.0, 5.0), down(5.0, 5.0)]);
    assert_eq!(press_a(&mut w), [home_a, root_a], "once, as its captor");
}

/// A held key's repeats go to the key home that took its press while it
/// may hear one; once a focus arrives they stop, and its release still
/// reaches it.
#[test]
fn a_key_homes_repeats_stop_when_a_focus_arrives() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let home = w.add(
        root,
        "home",
        [0.0, 0.0, 100.0, 100.0],
        As {
            flags: NodeFlags::KEYS,
            handles: true,
            ..PLAIN
        },
    );
    let field = w.add(
        root,
        "field",
        [0.0, 100.0, 50.0, 50.0],
        As {
            flags: NodeFlags::FOCUSABLE,
            ..PLAIN
        },
    );
    w.frame();
    w.phases.lease().set_key_home(home, true);
    let home_a = heard_a("home", "0 0");
    assert_eq!(press_a(&mut w), slice::from_ref(&home_a));
    w.phases.lease().focus(Some(field));
    let log = w.send(&[key_a(true), key_a_as(false, false)]);
    assert_eq!(Win::only(&log, "key"), [home_a], "the release only");
}

/// Shows its child `shown` and puts the others to sleep, as a tab view
/// does.
struct Deck {
    shown: usize,
}

impl Body for Deck {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let pages: Vec<_> = cx
            .nodes()
            .children(cx.node())
            .into_iter()
            .flatten()
            .collect();
        for (i, &page) in pages.iter().enumerate() {
            cx.set_child_awake(page, i == self.shown);
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut page = cx.first_child();
        let mut i = 0;
        while let Some(at) = page {
            if i == self.shown {
                cx.measure(
                    at,
                    Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY)),
                );
            }
            i += 1;
            page = cx.next_sibling(at);
        }
        Size::new(100.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut page = cx.first_child();
        let mut i = 0;
        while let Some(at) = page {
            if i == self.shown {
                cx.place(at, 0.0, 0.0);
            }
            i += 1;
            page = cx.next_sibling(at);
        }
    }
}

/// Two pages of a tab view, each with a key home named when it was first
/// shown: switched away and back, the first page's home hears again with
/// nothing named anew, the second's asleep.
#[test]
fn a_tab_views_first_page_takes_the_keys_back_with_no_rebuild() {
    let mut w = Win::new();
    let root = w.root();
    w.phases.lease().set_flags(root, NodeFlags::KEYS).unwrap();
    let deck = w
        .phases
        .lease()
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            Deck { shown: 0 },
        )
        .unwrap();
    w.phases
        .lease()
        .body_mut::<Pad>(root)
        .unwrap()
        .kids
        .push([0.0, 0.0]);
    let pages = ["page1", "page2"].map(|name| {
        let pad = Win::pad(&w.log, name, 100.0, 100.0, PLAIN);
        let spec = MountSpec::new(NodeKind::new(1));
        w.phases
            .lease()
            .mount(Some(deck), At::End, spec, pad)
            .unwrap()
    });
    let home1 = w.add(pages[0], "home1", [0.0, 0.0, 50.0, 50.0], KEYS_ONLY);
    let home2 = w.add(pages[1], "home2", [0.0, 0.0, 50.0, 50.0], KEYS_ONLY);
    let show = |w: &mut Win, shown: usize| {
        {
            let mut lease = w.phases.lease();
            lease.body_mut::<Deck>(deck).unwrap().shown = shown;
            lease.dirty(deck, LaneBits::from_bits(1 << BUILD));
        }
        w.frame();
    };
    let root_a = heard_a("root", "0 0");
    w.frame();
    w.phases.lease().set_key_home(home1, true);
    assert_eq!(press_a(&mut w), [heard_a("home1", "0 0"), root_a.clone()]);
    show(&mut w, 1);
    w.phases.lease().set_key_home(home2, true);
    assert_eq!(press_a(&mut w), [heard_a("home2", "0 0"), root_a.clone()]);
    show(&mut w, 0);
    assert_eq!(
        press_a(&mut w),
        [heard_a("home1", "0 0"), root_a],
        "the first page's, the second asleep"
    );
    assert_eq!(w.phases.lease().key_home(), Some(home1));
}
