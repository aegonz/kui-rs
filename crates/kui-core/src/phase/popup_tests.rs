//! The pop-up table: `Kids::portal`'s roots at build depth
//! owner + 1 in the overlay band, the sweep at an owner's Build's end, the
//! tiers' root order, the placement in the opening frame and the anchor
//! pass after Props, dismissals found inside a frame and delivered at the
//! next dispatch, the latch, the owner's and the anchor's unmounts, and
//! inert roots in hits.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui_records::{DeltaCapacity, FrameDelta, RowIndex, RowKind, RowLocal};
use kui_types::Rect;

use super::overlay::Planted;
use super::*;
use crate::anim::{Curve, MotionMode};
use crate::cells::Local;
use crate::input::{
    BlurCause, Button, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Step, Text, WheelPhase,
};
use crate::layout::Constraints;
use crate::node::{MountSpec, NodeFlags, NodeKind, SegmentSpec};
use crate::overlay::{
    Anchor, Dismiss, Edge, Focus, Hits, MAX_POPUPS, Motion, Place, PopupSpec, PopupStats, Reason,
    Side, Tier,
};

type Log = Arc<Mutex<Vec<String>>>;

fn push(log: &Log, line: String) {
    log.lock().unwrap().push(line);
}

/// What a pop-up the holder declares is.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pop {
    key: u64,
    tier: Tier,
    hits: Hits,
    dismiss: Dismiss,
    aim: Aim,
    place: Place,
    panel: [f32; 2],
    /// A sheet or an alert.
    modal: bool,
    /// Its panel declares a pop-up of this tier beside itself (a submenu).
    sub: Option<Tier>,
    /// Its declarer also declares, in the content it names, a pop-up of
    /// this tier beside its panel.
    inner: Option<Tier>,
    /// That pop-up is declared in a node of its content, keyed 4, not
    /// beside its panel.
    wrap: bool,
    /// That pop-up is anchored to this window edge, not to its panel.
    inner_edge: Option<Edge>,
    /// A press on its panel unmounts its anchor node.
    drops_anchor: bool,
    /// Its root's body tells the holder of a dismissal: the pop-up leaves
    /// the state.
    hears: bool,
    /// Where the focus goes at its opening.
    focus: Focus,
    /// Its content names two more nodes after its panel, keyed 2 and 3.
    second: bool,
    /// Its content names this one of the two, by its key, for the focus.
    first: Option<u64>,
    /// Its root takes the keys with no focus ([`NodeFlags::KEYS`]).
    keys: bool,
    /// Its exit in milliseconds, a fade ([`PopupSpec::exit`]), and its
    /// inner pop-up's and submenu's.
    exit: u16,
    /// Its enter ([`PopupSpec::enter`]); none for its inner pop-up and
    /// submenu.
    enter: Motion,
    /// Its own exit in place of the fade of `exit`.
    exit_as: Option<Motion>,
}

/// What a pop-up is anchored to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Aim {
    /// The anchor node.
    Anchor,
    /// A point in the anchor node.
    Point([f32; 2]),
    /// A rect in the anchor node (a table cell).
    Rect([f32; 4]),
    /// The window.
    Window(Edge),
}

impl Pop {
    const fn new(key: u64) -> Self {
        Self {
            key,
            tier: Tier::Float,
            hits: Hits::Pass,
            dismiss: Dismiss::NONE,
            aim: Aim::Anchor,
            place: Place::new(Side::Below),
            panel: [100.0, 60.0],
            modal: false,
            sub: None,
            inner: None,
            wrap: false,
            inner_edge: None,
            drops_anchor: false,
            hears: true,
            focus: Focus::Keep,
            second: false,
            first: None,
            keys: false,
            exit: 0,
            enter: Motion::NONE,
            exit_as: None,
        }
    }
}

crate::state! {
    /// What the window shows.
    struct Ui {
        pops: Local<Vec<Pop>>,
        /// The port's scroll, down, in points.
        scroll: Local<f32>,
        /// The anchor's place in the port; `None`: not named.
        anchor: Local<Option<[f32; 2]>>,
        /// Read by the holder's Build and its panels': one write that
        /// marks both.
        tick: Local<u32>,
    }
}

const PORT: NodeKind = NodeKind::new(4);
const LEAF: NodeKind = NodeKind::new(5);
const HOST: NodeKind = NodeKind::new(6);
const HOLDER: NodeKind = NodeKind::new(7);
/// The port's place in the window, and its size.
const PORT_AT: [f32; 4] = [100.0, 100.0, 400.0, 400.0];
/// The anchor's size.
const ANCHOR: [f32; 2] = [40.0, 20.0];

/// The window's root: a port with the anchor and the holder in it.
#[derive(Default)]
struct Root {
    st: Option<StateId<Ui>>,
    log: Log,
    /// The holder and the anchor it named last.
    holder: Option<NodeId>,
    anchor: Option<NodeId>,
    /// The leaves either side of the anchor ([`Acts::flank`]).
    flanks: Option<(NodeId, NodeId)>,
}

impl Body for Root {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let at = *rd.local(&rd.state(st).anchor);
        let log = Arc::clone(&self.log);
        let flank = ACTS.with(std::cell::Cell::get).flank;
        let (mut holder, mut named, mut flanks) = (None, None, None);
        cx.children(|kids| {
            let props = PortProps {
                at: at.unwrap_or_default(),
                st,
            };
            let port = kids
                .child_with(1, port_spec(), props, || Port)
                .expect("the port");
            let mut inner = kids.nest(port);
            let before = flank.then(|| {
                let made = Arc::clone(&log);
                inner
                    .child_with(8, leaf_spec(), Panel::sized(ANCHOR), || {
                        Leaf::new("before", &made)
                    })
                    .expect("a flank")
            });
            let mut anchor = None;
            if at.is_some() {
                let made = Arc::clone(&log);
                anchor = Some(
                    inner
                        .child_with(2, anchor_spec(), Panel::sized(ANCHOR), || {
                            Leaf::new("anchor", &made)
                        })
                        .expect("the anchor"),
                );
            }
            named = anchor;
            if let Some(before) = before {
                let made = Arc::clone(&log);
                let after = inner
                    .child_with(9, leaf_spec(), Panel::sized(ANCHOR), || {
                        Leaf::new("after", &made)
                    })
                    .expect("a flank");
                flanks = Some((before, after));
            }
            let made = Arc::clone(&log);
            let props = HolderProps { anchor, st };
            holder = Some(
                inner
                    .child_with(3, holder_spec(), props, || Holder { log: made })
                    .expect("the holder"),
            );
        });
        self.holder = holder;
        self.anchor = named;
        self.flanks = flanks;
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        if let Some(port) = cx.first_child() {
            cx.measure(port, Constraints::loose(max));
        }
        max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(port) = cx.first_child() {
            cx.place(port, PORT_AT[0], PORT_AT[1]);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct HolderProps {
    anchor: Option<NodeId>,
    st: StateId<Ui>,
}

/// The pop-ups' owner, at build depth 2: declares the state's pop-ups,
/// anchored to the anchor (to itself while there is none).
struct Holder {
    log: Log,
}

impl Body for Holder {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let HolderProps { anchor, st } = *rd.props::<HolderProps>();
        let ui = rd.state(st);
        let tick = *rd.local(&ui.tick);
        let pops = rd.local(&ui.pops).clone();
        let node = anchor.unwrap_or_else(|| cx.node());
        let log = Arc::clone(&self.log);
        cx.children(|kids| {
            for pop in pops {
                let anchor = match pop.aim {
                    Aim::Anchor => Anchor::node(node),
                    Aim::Point([x, y]) => Anchor::rect(node, [x, y, 0.0, 0.0]),
                    Aim::Rect(rect) => Anchor::rect(node, rect),
                    Aim::Window(edge) => Anchor::Window(edge),
                };
                declare(kids, &log, (st, tick), pop, anchor);
            }
        });
    }
}

/// Declare `pop` from a reconcile, anchored at `anchor`, its panel named
/// with the tick read.
fn declare(
    kids: &mut Kids<'_>,
    log: &Log,
    (st, tick): (StateId<Ui>, u32),
    pop: Pop,
    anchor: Anchor,
) {
    let spec = PopupSpec {
        tier: pop.tier,
        hits: pop.hits,
        modal: pop.modal,
        focus: pop.focus,
        dismiss: pop.dismiss,
        anchor,
        place: pop.place,
        enter: pop.enter,
        exit: pop.exit_as.unwrap_or(Motion::fade(pop.exit)),
        dim: 0.0,
    };
    let host = HostProps {
        hears: pop.hears,
        st,
    };
    let made = Arc::clone(log);
    let key = pop.key;
    let mount = MountSpec {
        flags: if pop.keys {
            NodeFlags::KEYS
        } else {
            NodeFlags::NONE
        },
        ..MountSpec::new(HOST)
    };
    match kids.portal(key, spec, mount, host, || Host { key, log: made }) {
        Ok(Some((_, mut content))) => {
            let made = Arc::clone(log);
            let panel = Panel {
                size: pop.panel,
                key,
                sub: pop.sub,
                exit: pop.exit,
                drops: anchor.anchor_node().filter(|_| pop.drops_anchor),
                st: Some(st),
                tick,
            };
            let acts = ACTS.with(std::cell::Cell::get);
            let spec = match (acts.plain, acts.entry) {
                (true, _) => MountSpec {
                    flags: NodeFlags::POINTER,
                    ..MountSpec::new(LEAF)
                },
                (false, true) => MountSpec {
                    flags: leaf_spec().flags | NodeFlags::BLUR_OUTSIDE,
                    ..leaf_spec()
                },
                (false, false) => leaf_spec(),
            };
            let panel = content
                .child_with(1, spec, panel, || Leaf::new("panel", &made))
                .expect("the panel");
            if pop.second {
                for (key, name) in [(2, "second"), (3, "third")] {
                    let made = Arc::clone(log);
                    let node = content
                        .child_with(key, leaf_spec(), Panel::sized([40.0, 20.0]), || {
                            Leaf::new(name, &made)
                        })
                        .expect("a node");
                    if pop.first == Some(key) {
                        content.initial_focus(node);
                    }
                }
            }
            if let Some(tier) = pop.inner {
                let at = pop.inner_edge.map_or(Anchor::node(panel), Anchor::Window);
                let inner = Pop {
                    tier,
                    modal: tier == Tier::Modal,
                    place: Place::new(Side::Right),
                    panel: [50.0, 50.0],
                    exit: pop.exit,
                    ..Pop::new(key + 200)
                };
                if pop.wrap {
                    let made = Arc::clone(log);
                    let wrap = content
                        .child_with(4, leaf_spec(), Panel::sized([10.0, 10.0]), || {
                            Leaf::new("wrap", &made)
                        })
                        .expect("the wrapper");
                    let mut wrapped = content.nest(wrap);
                    declare(&mut wrapped, log, (st, tick), inner, at);
                } else {
                    declare(&mut content, log, (st, tick), inner, at);
                }
            }
        }
        Ok(None) => push(log, format!("latched {key}")),
        Err(error) => push(log, format!("refused {key} {error:?}")),
    }
}

fn port_spec() -> MountSpec {
    MountSpec {
        rows: 1,
        ..MountSpec::new(PORT)
            .segment(SegmentSpec {
                overlay: false,
                root: true,
            })
            .child_row(0)
    }
}

fn leaf_spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::CLICK_FOCUS,
        ..MountSpec::new(LEAF)
    }
}

/// The anchor's: a leaf, or a button, which a click does not focus.
fn anchor_spec() -> MountSpec {
    if ACTS.with(std::cell::Cell::get).button {
        MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE,
            ..MountSpec::new(LEAF)
        }
    } else {
        leaf_spec()
    }
}

thread_local! {
    /// What the test's leaves do beyond logging their presses: per test,
    /// since each runs on its own thread.
    static ACTS: std::cell::Cell<Acts> = const { std::cell::Cell::new(Acts::NONE) };
}

/// What the leaves do beyond logging their presses, releases and hover.
#[derive(Debug, Clone, Copy)]
struct Acts {
    /// Log key presses, wheels and moves too, and take them.
    more: bool,
    /// A panel's down dismisses its pop-up for this reason, logging
    /// whether it closed one.
    choose: Option<Reason>,
    /// The anchor's down captures the pointer.
    capture: bool,
    /// The anchor's move, while it holds the capture, hands it to this
    /// node.
    pass: Option<NodeId>,
    /// Pop-up panels take no focus (a list driven by its field).
    plain: bool,
    /// The holder is a field: `FOCUSABLE` and `BLUR_OUTSIDE`.
    field: bool,
    /// A pop-up's root, hearing its dismissal, asks for the focus to go
    /// to this node.
    asks: Option<NodeId>,
    /// A pop-up's root, hearing its dismissal, unmounts this node.
    unmounts: Option<NodeId>,
    /// A panel logs the cause of a focus it gains.
    gains: bool,
    /// A leaf logs a focus it loses.
    loses: bool,
    /// The anchor takes the focus, but not by a click: a button.
    button: bool,
    /// Pop-up panels are entry fields: `BLUR_OUTSIDE` too.
    entry: bool,
    /// An `Enter` or a `Leave` is logged with whether the pointer's own
    /// input brought it ([`EventCx::hover_by_move`]).
    by_move: bool,
    /// The anchor's Build asks for a call at the next dispatch
    /// ([`BuildCx::hear_next`]).
    hears_next: bool,
    /// The port holds a leaf before the anchor and one after it, both
    /// Tab stops ([`Win::flanks`]).
    flank: bool,
    /// A pop-up's root, hearing its dismissal, disables this node
    /// (`NodeFlags::POINTER`).
    disables: Option<NodeId>,
    /// `Port::measure` skips measuring this child (hides it in Layout).
    hide_node: Option<NodeId>,
    /// Focus rule for a submenu declared by a panel.
    sub_focus: Focus,
    /// Dismissal rules for a submenu declared by a panel.
    sub_dismiss: Dismiss,
}

impl Acts {
    const NONE: Self = Self {
        more: false,
        choose: None,
        capture: false,
        pass: None,
        plain: false,
        field: false,
        asks: None,
        unmounts: None,
        gains: false,
        loses: false,
        button: false,
        entry: false,
        by_move: false,
        hears_next: false,
        flank: false,
        disables: None,
        hide_node: None,
        sub_focus: Focus::Keep,
        sub_dismiss: Dismiss::NONE,
    };
}

fn holder_spec() -> MountSpec {
    let field = ACTS.with(std::cell::Cell::get).field;
    MountSpec {
        flags: if field {
            NodeFlags::FOCUSABLE | NodeFlags::BLUR_OUTSIDE
        } else {
            NodeFlags::NONE
        },
        ..MountSpec::new(HOLDER)
    }
}

fn acts(change: impl FnOnce(&mut Acts)) {
    ACTS.with(|cell| {
        let mut acts = cell.get();
        change(&mut acts);
        cell.set(acts);
    });
}

#[derive(Clone, Copy, PartialEq)]
struct PortProps {
    at: [f32; 2],
    st: StateId<Ui>,
}

/// A scroll port: its children at the anchor's place, its Props
/// scrolling them by the state's scroll (its row and its child offset).
struct Port;

impl Body for Port {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let hide = ACTS.with(std::cell::Cell::get).hide_node;
        let mut child = cx.first_child();
        while let Some(at) = child {
            if hide != Some(at) {
                cx.measure(at, Constraints::loose(Size::new(PORT_AT[2], PORT_AT[3])));
            }
            child = cx.next_sibling(at);
        }
        Size::new(PORT_AT[2], PORT_AT[3])
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let [x, y] = rd.props::<PortProps>().at;
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, x, y);
            child = cx.next_sibling(at);
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let st = rd.props::<PortProps>().st;
        let scroll = *rd.local(&rd.state(st).scroll);
        if let Some(row) = cx.row(0) {
            let parent = cx
                .origin_row()
                .and_then(|origin| RowIndex::new(origin.index()).ok());
            cx.delta().write_row(
                row,
                RowLocal::new(parent, RowKind::Scroll).with_translation(0.0, -scroll),
            );
        }
        cx.set_child_offset(0.0, -scroll);
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Panel {
    size: [f32; 2],
    key: u64,
    sub: Option<Tier>,
    /// Its submenu's exit.
    exit: u16,
    /// A press on it unmounts this node.
    drops: Option<NodeId>,
    st: Option<StateId<Ui>>,
    /// The tick its declarer read: an unequal rebind at each tick.
    tick: u32,
}

impl Panel {
    const fn sized(size: [f32; 2]) -> Self {
        Self {
            size,
            key: 0,
            sub: None,
            exit: 0,
            drops: None,
            st: None,
            tick: 0,
        }
    }
}

/// A sized node that logs its presses, releases, hover and calls; a panel
/// reads the tick, may declare a pop-up beside itself, and may unmount a
/// node when pressed.
struct Leaf {
    name: &'static str,
    log: Log,
}

impl Leaf {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: Arc::clone(log),
        }
    }
}

impl Body for Leaf {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if self.name == "anchor" && ACTS.with(std::cell::Cell::get).hears_next {
            assert!(cx.hear_next(), "the list has room");
        }
        let panel = *rd.props::<Panel>();
        let Some(st) = panel.st else {
            return;
        };
        let tick = *rd.local(&rd.state(st).tick);
        let Some(tier) = panel.sub else {
            return;
        };
        let me = cx.node();
        let log = Arc::clone(&self.log);
        let acts = ACTS.with(std::cell::Cell::get);
        let pop = Pop {
            tier,
            place: Place::new(Side::Right),
            panel: [50.0, 50.0],
            focus: acts.sub_focus,
            dismiss: acts.sub_dismiss,
            exit: panel.exit,
            ..Pop::new(panel.key + 100)
        };
        cx.children(|kids| declare(kids, &log, (st, tick), pop, Anchor::node(me)));
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            cx.measure(child, Constraints::loose(Size::new(1e4, 1e4)));
        }
        let [width, height] = rd.props::<Panel>().size;
        Size::new(width, height)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let acts = ACTS.with(std::cell::Cell::get);
        if let (true, Event::FocusGained { by, .. }) = (acts.gains, event) {
            push(&self.log, format!("{} gained {by:?}", self.name));
        }
        if acts.loses && matches!(event, Event::FocusLost) {
            push(&self.log, format!("{} lost", self.name));
        }
        let what = match event {
            Event::Down { .. } => "down",
            Event::Up { .. } => "up",
            Event::Enter => "enter",
            Event::Leave => "leave",
            Event::Deadline { .. } => "deadline",
            Event::Key { pressed: true, .. } if acts.more => "key",
            Event::Wheel { phase, .. } if acts.more => {
                push(&self.log, format!("{} wheel {phase:?}", self.name));
                return Handled::Yes;
            }
            Event::Move { .. } if acts.more => "move",
            Event::Cancel if acts.more => "cancel",
            _ => return Handled::No,
        };
        let how = match (acts.by_move, event) {
            (true, Event::Enter | Event::Leave) if cx.hover_by_move() => " by move",
            (true, Event::Enter | Event::Leave) => " by re-test",
            _ => "",
        };
        push(&self.log, format!("{} {what}{how}", self.name));
        let down = matches!(event, Event::Down { .. });
        if let (true, "panel", Some(reason)) = (down, self.name, acts.choose) {
            let closed = cx.dismiss(reason);
            push(&self.log, format!("panel chose {closed}"));
        }
        if down && self.name == "anchor" && acts.capture {
            cx.capture();
        }
        if let (Event::Move { .. }, "anchor", Some(to)) = (event, self.name, acts.pass) {
            let passed = cx.pass_capture(to);
            push(&self.log, format!("anchor passed {passed}"));
        }
        let drops = cx.props::<Panel>().and_then(|panel| panel.drops);
        if let (Event::Down { .. }, Some(node)) = (event, drops) {
            cx.lease().unmount(node).expect("the anchor unmounts");
        }
        Handled::Yes
    }
}

#[derive(Clone, Copy, PartialEq)]
struct HostProps {
    hears: bool,
    st: StateId<Ui>,
}

/// A pop-up's root body: its content (its panel, and a second node when
/// it names one) measured loose to the window, none of its rows written
/// (the core writes its placement row), a dismissal logged and, when it
/// hears, handed to the holder (the pop-up leaves the state).
struct Host {
    key: u64,
    log: Log,
}

impl Body for Host {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(max));
            child = cx.next_sibling(at);
        }
        max
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let host = *cx.props::<HostProps>().expect("its props");
        let key = self.key;
        match event {
            Event::Dismiss { reason } => {
                push(&self.log, format!("dismiss {key} {reason:?}"));
                let acts = ACTS.with(std::cell::Cell::get);
                if let Some(node) = acts.asks {
                    cx.lease().focus(Some(node));
                }
                if let Some(node) = acts.unmounts {
                    cx.lease().unmount(node).expect("the node unmounts");
                }
                if let Some(node) = acts.disables {
                    cx.lease()
                        .set_flags(node, NodeFlags::POINTER)
                        .expect("the node stays mounted");
                }
                if host.hears {
                    cx.lease().update(host.st, |ui, marks| {
                        ui.pops
                            .edit(marks, |pops| pops.retain(|pop| pop.key != key));
                    });
                }
                Handled::Yes
            }
            Event::Down { .. } => {
                push(&self.log, format!("scrim {key} down"));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 8 << 10,
    segments: 32,
    runs: 32,
    edits: 32,
    ids: 32,
};

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Ui>,
    log: Log,
}

impl Win {
    /// A 1000 × 800 window with the anchor at `anchor` in the port (none:
    /// not named), past its first frame, then `pops` declared and framed.
    fn new(anchor: Option<[f32; 2]>, pops: Vec<Pop>) -> Self {
        Self::planted(anchor, pops, |_| {})
    }

    /// [`Self::new`], with `plant` run on the window before its pop-ups
    /// open.
    fn planted(anchor: Option<[f32; 2]>, pops: Vec<Pop>, plant: impl FnOnce(&mut Phases)) -> Self {
        let config = Config {
            cells: 64,
            nodes: 128,
            rows: 128,
            ..Config::default()
        };
        let log = Log::default();
        let mut phases = Phases::new(config, || {}, Root::default());
        phases.set_viewport(1000, 800, 1.0);
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Ui {
            pops: cx.local(Vec::new()),
            scroll: cx.local(0.0),
            anchor: cx.local(anchor),
            tick: cx.local(0),
        });
        let root = lease.root();
        let body = lease.body_mut::<Root>(root).expect("the root");
        body.st = Some(st);
        body.log = Arc::clone(&log);
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            log,
        };
        win.frame();
        plant(&mut win.phases);
        win.set_pops(pops);
        win.frame();
        win
    }

    /// A frame (FULL with `full`); its delta is kept for [`Self::row0`]
    /// until the next.
    fn frame_with(&mut self, full: bool) -> Frame {
        self.delta.reset();
        self.phases.frame(full, &mut self.delta)
    }

    fn frame(&mut self) -> bool {
        self.frame_with(false).shown
    }

    /// A sampled frame at `at` (FULL with `full`).
    fn frame_at(&mut self, full: bool, at: Instant) -> Frame {
        self.delta.reset();
        self.phases.frame_sampled(full, at, &mut self.delta)
    }

    /// `inputs` dispatched at `at`.
    fn send_at(&mut self, inputs: &[Input], at: Instant) {
        let mut pending = Pending::new();
        for &input in inputs {
            pending.push(input);
        }
        self.phases.dispatch(&mut pending, at);
    }

    /// A frame and the re-test after it, where a focus asked in the frame
    /// lands.
    fn settle(&mut self) {
        self.frame();
        self.phases.rehover(Instant::now());
    }

    fn focused(&self) -> Option<NodeId> {
        self.phases.focused()
    }

    fn edit(&mut self, write: impl FnOnce(&mut Ui, &mut Marks)) {
        let st = self.st;
        self.phases.lease().update(st, write);
    }

    fn set_pops(&mut self, pops: Vec<Pop>) {
        self.edit(|ui, marks| {
            ui.pops.set(marks, pops);
        });
    }

    fn scroll(&mut self, by: f32) {
        self.edit(|ui, marks| ui.scroll.edit(marks, |scroll| *scroll += by));
    }

    fn set_anchor(&mut self, at: Option<[f32; 2]>) {
        self.edit(|ui, marks| {
            ui.anchor.set(marks, at);
        });
    }

    fn tick(&mut self) {
        self.edit(|ui, marks| ui.tick.edit(marks, |tick| *tick += 1));
    }

    /// A dispatch of `inputs` at now.
    fn send(&mut self, inputs: &[Input]) {
        let mut pending = Pending::new();
        for &input in inputs {
            pending.push(input);
        }
        self.phases.dispatch(&mut pending, Instant::now());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    /// The pop-up roots, in root order (the window's own root is first).
    fn popup_roots(&self) -> Vec<NodeId> {
        self.phases.nodes().roots().iter().skip(1).collect()
    }

    /// The one pop-up root.
    fn only_root(&self) -> NodeId {
        let roots = self.popup_roots();
        let [root] = roots[..] else {
            panic!("one pop-up root: {roots:?}");
        };
        root
    }

    /// The root of the pop-up keyed `key`.
    fn root_of(&self, key: u64) -> NodeId {
        self.popup_roots()
            .into_iter()
            .find(|&root| {
                self.phases
                    .body::<Host>(root)
                    .is_some_and(|host| host.key == key)
            })
            .expect("a root with that key")
    }

    /// The keys of the pop-up roots, in root order.
    fn keys(&self) -> Vec<u64> {
        self.popup_roots()
            .into_iter()
            .map(|root| self.phases.body::<Host>(root).expect("a host").key)
            .collect()
    }

    fn holder(&self) -> NodeId {
        let root = self
            .phases
            .body::<Root>(self.phases.root())
            .expect("the root");
        root.holder.expect("a holder")
    }

    /// The leaves before and after the anchor ([`Acts::flank`]).
    fn flanks(&self) -> (NodeId, NodeId) {
        let root = self
            .phases
            .body::<Root>(self.phases.root())
            .expect("the root");
        root.flanks.expect("flanked")
    }

    fn anchor(&self) -> NodeId {
        let root = self
            .phases
            .body::<Root>(self.phases.root())
            .expect("the root");
        root.anchor.expect("an anchor")
    }

    /// The root's panel.
    fn panel(&self, root: NodeId) -> NodeId {
        self.phases
            .nodes()
            .children(root)
            .and_then(|kids| kids.first())
            .expect("a panel")
    }

    /// `root`'s placement row as the last frame's delta wrote it, if it
    /// did (a delta keeps a row's last write).
    fn row0_local(&self, root: NodeId) -> Option<RowLocal> {
        let row = self.phases.nodes().node(root)?.rows().get(0)?;
        self.delta
            .rows()
            .iter()
            .find(|write| write.id == row)
            .map(|write| write.row)
    }

    /// The translation written to `root`'s placement row in the last
    /// frame's delta, if it was written.
    fn row0(&self, root: NodeId) -> Option<[f32; 2]> {
        self.row0_local(root).map(|row| row.affine[2])
    }

    /// The opacity written to `root`'s placement row in the last frame's
    /// delta, if it was written.
    fn row0_opacity(&self, root: NodeId) -> Option<f32> {
        self.row0_local(root).map(|row| row.opacity)
    }

    fn placed(&self, root: NodeId) -> (Point, Side) {
        let placed = self.phases.popup_placed(root).expect("placed");
        (placed.at, placed.side)
    }

    fn stats(&self) -> PopupStats {
        self.phases.popups()
    }

    fn measures(&self) -> u64 {
        self.phases.visits().lane(MEASURE)
    }
}

fn down(x: f32, y: f32) -> Input {
    Input::Down {
        button: Button::Primary,
        at: Point::new(x, y),
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn up(x: f32, y: f32) -> Input {
    Input::Up {
        button: Button::Primary,
        at: Point::new(x, y),
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn mv(x: f32, y: f32) -> Input {
    Input::Move {
        at: Point::new(x, y),
        stamp: Stamp::at(Instant::now()),
    }
}

/// The anchor's window rect when it sits at `at` in the unscrolled port.
const fn anchor_rect(at: [f32; 2]) -> [f32; 4] {
    [PORT_AT[0] + at[0], PORT_AT[1] + at[1], ANCHOR[0], ANCHOR[1]]
}

/// `mutant` planted in `phases` when `plant` (a build without the
/// feature plants nothing, and its tests never ask).
#[cfg_attr(
    not(feature = "mutants"),
    allow(
        unused_variables,
        clippy::missing_const_for_fn,
        clippy::needless_pass_by_ref_mut
    )
)]
fn plant_if(phases: &mut Phases, plant: bool, mutant: Planted) {
    #[cfg(feature = "mutants")]
    if plant {
        phases.plant_popup(mutant);
    }
}

/// A pop-up is a table root in the overlay band at build depth owner + 1,
/// with one row its content hangs from; its panel opens below its anchor
/// in its first frame, with its row and its child offset written there,
/// and hits land on the panel where it is drawn. Open and at rest, the
/// window wants nothing.
#[test]
fn a_pop_up_opens_placed_in_its_first_frame() {
    let mut win = Win::new(Some([50.0, 50.0]), Vec::new());
    win.set_pops(vec![Pop::new(1)]);
    assert!(win.frame());
    let root = win.only_root();
    let nodes = win.phases.nodes();
    let node = nodes.node(root).expect("mounted");
    let owner_depth = nodes.node(win.holder()).expect("the holder").depth();
    assert_eq!(owner_depth, 2);
    assert_eq!(node.depth(), owner_depth + 1, "build depth owner + 1");
    assert!(node.parent().is_none(), "a table root");
    assert!(node.flags().contains(NodeFlags::OVERLAY));
    assert!(!node.flags().contains(NodeFlags::POINTER), "passing hits");
    assert_eq!(node.rows().len(), 1);
    assert_eq!(
        node.child_row(),
        node.rows().get(0),
        "its content hangs from the placement row"
    );
    let [x, y, w, h] = anchor_rect([50.0, 50.0]);
    assert_eq!(win.placed(root), (Point::new(x, y + h), Side::Below));
    assert_eq!(
        win.row0(root),
        Some([x, y + h]),
        "row 0 in the opening frame"
    );
    assert_eq!(win.phases.child_offset(root), [x, y + h]);
    let placed = win.phases.popup_placed(root).expect("placed");
    assert_eq!(
        placed.anchor_mid,
        w * 0.5,
        "the anchor's middle, from the panel's start"
    );
    assert_eq!(win.stats().open, 1);
    win.take();
    win.send(&[down(x + 5.0, y + h + 5.0)]);
    assert_eq!(win.take(), ["panel enter", "panel down"]);
    assert!(!win.phases.wants_frame());
    assert!(!win.frame(), "nothing to show");
}

/// The panel takes the side that fits: near the window's bottom it opens
/// above; a rect anchor places it against that rect; a window anchor at
/// its edge, inside the margin; a blocking root takes the window's hits
/// outside the panel.
#[test]
fn placement_flips_takes_rects_and_window_edges() {
    let mut point = Pop::new(2);
    point.aim = Aim::Point([10.0, 5.0]);
    point.panel = [20.0, 20.0];
    let mut sheet = Pop::new(3);
    sheet.aim = Aim::Window(Edge::Top);
    sheet.place.margin = 8.0;
    sheet.hits = Hits::Block;
    sheet.panel = [200.0, 100.0];
    let mut tall = Pop::new(1);
    tall.panel = [100.0, 300.0];
    let mut win = Win::new(Some([50.0, 390.0]), vec![tall, point, sheet]);
    let roots = win.popup_roots();
    assert_eq!(win.keys(), [1, 2, 3]);
    let [x, y, _, _] = anchor_rect([50.0, 390.0]);
    // The anchor's bottom is at 510: 290 points below it, 490 above.
    assert_eq!(
        win.placed(roots[0]),
        (Point::new(x, y - 300.0), Side::Above)
    );
    assert_eq!(
        win.placed(roots[1]),
        (Point::new(x + 10.0, y + 5.0), Side::Below)
    );
    assert_eq!(win.placed(roots[2]).0, Point::new(400.0, 8.0));
    let flags = win.phases.nodes().node(roots[2]).expect("mounted").flags();
    assert!(flags.contains(NodeFlags::POINTER), "a blocking root");
    win.take();
    win.send(&[down(900.0, 700.0)]);
    assert_eq!(
        win.take(),
        ["scrim 3 down"],
        "its scrim takes a press outside"
    );
}

/// Tiers order the roots, whatever the order they open in: float below
/// notice below tooltip; a pop-up declared in another takes at least that
/// one's tier and goes after it, placed beside its panel.
#[test]
fn tiers_order_the_roots() {
    let mut tip = Pop::new(1);
    tip.tier = Tier::Tooltip;
    let mut notice = Pop::new(2);
    notice.tier = Tier::Notice;
    let mut menu = Pop::new(3);
    menu.sub = Some(Tier::Float);
    let mut late = Pop::new(4);
    late.tier = Tier::Notice;
    let mut win = Win::new(Some([50.0, 50.0]), vec![tip, notice, menu]);
    win.set_pops(vec![tip, notice, menu, late]);
    win.frame();
    assert_eq!(
        win.keys(),
        [3, 103, 2, 4, 1],
        "the menu, its submenu, notices, tooltip"
    );
    let roots = win.popup_roots();
    let at = win.placed(roots[0]).0;
    assert_eq!(win.placed(roots[1]).0, Point::new(at.x + 100.0, at.y));
    let depth = win
        .phases
        .nodes()
        .node(roots[1])
        .expect("the submenu")
        .depth();
    assert_eq!(depth, 5, "its owner, the menu's panel, is at 4");
}

/// A Build of the owner that stops naming a pop-up closes it, with no
/// event, and it is gone at the re-test; one that names it again keeps the
/// same root; another tier mounts a new root.
#[test]
fn the_owners_build_sweeps_what_it_stopped_naming() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1), Pop::new(2)]);
    let roots = win.popup_roots();
    assert_eq!(roots.len(), 2);
    win.tick();
    win.frame();
    assert_eq!(win.popup_roots(), roots, "named again: kept");
    win.set_pops(vec![Pop::new(2)]);
    win.settle();
    assert_eq!(win.popup_roots(), [roots[1]], "1 closed at the Build's end");
    assert!(!win.phases.nodes().contains(roots[0]));
    assert!(win.take().iter().all(|line| !line.starts_with("dismiss")));
    let mut notice = Pop::new(2);
    notice.tier = Tier::Notice;
    win.set_pops(vec![notice]);
    win.settle();
    assert_ne!(win.only_root(), roots[1], "another tier: a new root");
    win.set_pops(Vec::new());
    win.settle();
    assert!(win.popup_roots().is_empty());
    assert_eq!(win.stats(), PopupStats::default());
}

/// A scroll in Props moves the anchor; the anchor pass moves the panel in
/// the same frame: one row write and the child offset, no Measure. A
/// frame that moves nothing writes no row.
#[test]
fn the_panel_follows_a_scroll_in_the_same_frame() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1)]);
    let root = win.only_root();
    let start = win.placed(root).0;
    let measures = win.measures();
    win.scroll(30.0);
    assert!(win.frame(), "shown");
    let moved = Point::new(start.x, start.y - 30.0);
    assert_eq!(win.placed(root).0, moved);
    assert_eq!(win.row0(root), Some([moved.x, moved.y]), "this frame's row");
    assert_eq!(win.phases.child_offset(root), [moved.x, moved.y]);
    assert_eq!(win.measures(), measures, "no Measure ran");
    win.tick();
    win.frame();
    assert_eq!(win.row0(root), None);
}

/// A FULL frame writes every placement row again: no body's Props writes
/// it.
#[test]
fn a_full_frame_writes_the_placement_rows() {
    let row = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            plant_if(phases, plant, Planted::FullFrameDropsPlacement);
        });
        let root = win.only_root();
        win.frame_with(true);
        win.row0(root)
    };
    assert_eq!(row(false), Some([150.0, 170.0]));
    #[cfg(feature = "mutants")]
    assert_eq!(row(true), None, "planted: dropped");
}

/// The sticky side holds while the anchor moves; a pop-up re-declared
/// with other rules starts afresh, on the same root, in a frame that is
/// shown though nothing else changed.
#[test]
fn a_re_declared_side_starts_afresh() {
    let sides = |plant: bool| {
        let mut tall = Pop::new(1);
        tall.panel = [100.0, 300.0];
        let mut win = Win::planted(Some([50.0, 390.0]), vec![tall], |phases| {
            plant_if(phases, plant, Planted::StickyOnRedeclare);
        });
        let root = win.only_root();
        let mut sides = vec![win.placed(root).1];
        // Where both fit (350 points above, 430 below): sticky.
        win.set_anchor(Some([50.0, 250.0]));
        win.frame();
        sides.push(win.placed(root).1);
        for side in [Side::Above, Side::Below] {
            tall.place = Place::new(side);
            win.set_pops(vec![tall]);
            assert!(win.frame(), "a re-declare's row is shown");
            let at = win.placed(root).0;
            assert_eq!(win.row0(root), Some([at.x, at.y]), "in this frame");
        }
        assert_eq!(win.only_root(), root, "the same root");
        sides.push(win.placed(root).1);
        sides
    };
    assert_eq!(sides(false), [Side::Above, Side::Above, Side::Below]);
    #[cfg(feature = "mutants")]
    assert_eq!(
        sides(true),
        [Side::Above, Side::Above, Side::Above],
        "planted: the old rules' side is kept"
    );
}

/// An anchor that unmounts dismisses its pop-up: the root turns inert at
/// once, its owner's Build in that frame finds it closed, the window
/// wants a dispatch, and that dispatch delivers the reason to the root,
/// which unmounts; the owner, told, stops naming it, which lets the latch
/// go.
#[test]
fn an_anchor_unmount_dismisses_at_the_next_dispatch() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1)]);
    let root = win.only_root();
    win.take();
    win.set_anchor(None);
    win.frame();
    assert_eq!(
        win.take(),
        ["latched 1"],
        "closed in the Build that lost it"
    );
    let flags = win
        .phases
        .nodes()
        .node(root)
        .expect("still mounted")
        .flags();
    assert!(flags.contains(NodeFlags::INERT));
    assert_eq!(win.stats().owed, 1);
    assert!(win.phases.wants_frame(), "a dispatch is owed");
    win.send(&[]);
    assert_eq!(win.take(), ["dismiss 1 AnchorGone"]);
    assert!(!win.phases.nodes().contains(root), "gone after its handler");
    assert_eq!(win.stats().latched, 1);
    win.frame();
    let let_go = PopupStats {
        latched_names: 1,
        ..PopupStats::default()
    };
    assert_eq!(win.stats(), let_go, "the owner let it go");
    assert!(!win.phases.wants_frame());
}

/// An inert root takes no hits: after the frame that dismissed it, the
/// hover re-test leaves its panel.
#[test]
fn an_inert_root_takes_no_hits() {
    let left = |plant: bool| {
        let mut pop = Pop::new(1);
        pop.dismiss = Dismiss::RESIZE;
        let mut win = Win::planted(Some([50.0, 50.0]), vec![pop], |phases| {
            plant_if(phases, plant, Planted::ClosingTakesHits);
        });
        let at = win.placed(win.only_root()).0;
        win.send(&[mv(at.x + 5.0, at.y + 5.0)]);
        win.phases.rehover(Instant::now());
        assert_eq!(win.take(), ["panel enter"]);
        win.phases.set_viewport(1000, 790, 1.0);
        assert_eq!(win.stats().owed, 1, "RESIZE");
        win.frame();
        win.phases.rehover(Instant::now());
        win.take()
    };
    assert_eq!(left(false), ["panel leave"]);
    #[cfg(feature = "mutants")]
    assert!(
        left(true).is_empty(),
        "planted: the inert panel keeps the hover"
    );
}

/// A tooltip with `ANCHOR_MOVE` closes when its anchor moves; the reason
/// waits for the dispatch. A frame that moves nothing keeps it.
#[test]
fn a_tooltip_closes_when_its_anchor_moves() {
    let mut tip = Pop::new(1);
    tip.tier = Tier::Tooltip;
    tip.dismiss = Dismiss::ANCHOR_MOVE;
    let mut win = Win::new(Some([50.0, 50.0]), vec![tip]);
    win.take();
    win.tick();
    win.frame();
    assert_eq!(win.stats().open, 1, "a frame that moves nothing");
    win.scroll(4.0);
    win.frame();
    assert_eq!(win.stats().owed, 1);
    win.send(&[]);
    assert_eq!(win.take(), ["dismiss 1 AnchorMoved"]);
}

/// An anchor scrolled out of its port's clip is gone; partly in view, it
/// holds. The frame that finds it gone hides the pop-up by its placement
/// row, and so does a FULL frame after; the dismissal waits for the
/// dispatch.
#[test]
fn an_anchor_scrolled_out_of_view_is_gone() {
    let run = |plant: Option<Planted>| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            if let Some(mutant) = plant {
                plant_if(phases, true, mutant);
            }
        });
        let root = win.only_root();
        win.take();
        win.scroll(60.0);
        win.frame();
        assert_eq!(win.stats().open, 1, "partly in view");
        win.scroll(20.0);
        assert!(win.frame());
        let in_frame = win.take();
        let hidden = win.row0_opacity(root);
        assert!(win.frame_with(true).shown);
        let again = win.row0_opacity(root);
        win.send(&[]);
        (in_frame, hidden, again, win.take())
    };
    let heard = vec!["dismiss 1 AnchorGone".to_owned()];
    assert_eq!(
        run(None),
        (Vec::new(), Some(0.0), Some(0.0), heard.clone()),
        "hidden in the frame that found it, and in a FULL frame; heard at the dispatch"
    );
    #[cfg(feature = "mutants")]
    {
        // Delivered inside the frame: heard there, or a strict stop.
        let fired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(Some(Planted::DismissFiredInFrame)).0
        }));
        assert!(
            !matches!(fired, Ok(ref in_frame) if in_frame.is_empty()),
            "planted: the reason did not wait for the dispatch"
        );
        let (_, hidden, again, _) = run(Some(Planted::OwedStaysDrawn));
        assert_eq!((hidden, again), (None, None), "planted: drawn while owed");
    }
}

/// A pop-up opened against an anchor already out of view is owed its
/// dismissal at its opening placement, and its placement row hides it in
/// that frame: it is never drawn unplaced.
#[test]
fn a_pop_up_opened_against_a_hidden_anchor_is_never_drawn() {
    let run = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), Vec::new(), |phases| {
            plant_if(phases, plant, Planted::OwedStaysDrawn);
        });
        win.scroll(100.0);
        win.frame();
        win.set_pops(vec![Pop::new(1)]);
        assert!(win.frame());
        let root = win.only_root();
        assert_eq!(win.stats().owed, 1, "owed at its opening");
        assert_eq!(win.phases.popup_placed(root), None, "never placed");
        win.row0_opacity(root)
    };
    assert_eq!(run(false), Some(0.0));
    #[cfg(feature = "mutants")]
    assert_eq!(run(true), None, "planted: drawn with no placement row");
}

/// A hovered panel whose pop-up a dispatch with no input dismisses
/// hears its `Leave` in that dispatch, right after the dismissal.
#[test]
fn a_hovered_panel_hears_leave_at_a_dismissal_with_no_input() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1)]);
    let root = win.only_root();
    let at = win.placed(root).0;
    win.take();
    win.send(&[mv(at.x + 5.0, at.y + 5.0)]);
    assert!(win.take().iter().any(|line| line == "panel enter"));
    win.set_anchor(None);
    win.frame();
    win.take();
    win.send(&[]);
    assert_eq!(win.take(), ["dismiss 1 AnchorGone", "panel leave"]);
    assert!(!win.phases.nodes().contains(root));
    win.send(&[]);
    assert!(win.take().is_empty(), "once");
}

/// A handler's unmount of an anchor dismisses its pop-up after that
/// input, before the next: the release that follows the press does not
/// reach the inert root's panel, which held the pointer.
#[test]
fn a_handlers_unmount_of_an_anchor_dismisses_before_the_next_input() {
    let mut pop = Pop::new(1);
    pop.drops_anchor = true;
    let mut win = Win::new(Some([50.0, 50.0]), vec![pop]);
    let root = win.only_root();
    let at = win.placed(root).0;
    win.take();
    let (x, y) = (at.x + 5.0, at.y + 5.0);
    win.send(&[down(x, y), up(x, y)]);
    // The panel was hovered: it hears its `Leave` as its root goes, right
    // after the dismissal; the release reaches no panel.
    assert_eq!(
        win.take(),
        [
            "panel enter",
            "panel down",
            "dismiss 1 AnchorGone",
            "panel leave"
        ]
    );
    assert!(!win.phases.nodes().contains(root));
    assert_eq!(win.stats().latched, 1);
}

/// The latch: an owner that does not hear its dismissal keeps naming the
/// pop-up, which stays closed, counted, until a Build skips it once;
/// named again after that, it opens afresh.
#[test]
fn a_dismissed_pop_up_stays_closed_until_skipped() {
    let mut deaf = Pop::new(1);
    deaf.hears = false;
    deaf.dismiss = Dismiss::RESIZE;
    let mut win = Win::new(Some([50.0, 50.0]), vec![deaf]);
    win.phases.set_viewport(1000, 790, 1.0);
    win.send(&[]);
    win.frame();
    win.take();
    win.tick();
    win.frame();
    assert_eq!(win.take(), ["latched 1"]);
    assert!(win.popup_roots().is_empty());
    assert_eq!(win.stats().latched, 1);
    assert!(win.stats().latched_names >= 1);
    win.set_pops(Vec::new());
    win.frame();
    win.set_pops(vec![deaf]);
    win.frame();
    assert_eq!(win.popup_roots().len(), 1, "open afresh");
    assert_eq!(win.stats().open, 1);
}

/// The owner's unmount closes its pop-ups at once, with no event, and the
/// ones declared inside them.
#[test]
fn an_owners_unmount_closes_its_pop_ups() {
    let mut menu = Pop::new(1);
    menu.sub = Some(Tier::Float);
    let mut win = Win::new(Some([50.0, 50.0]), vec![menu]);
    assert_eq!(win.keys(), [1, 101], "the menu and its submenu");
    let menu_root = win.popup_roots()[0];
    let panel = win.panel(menu_root);
    win.take();
    win.phases.lease().unmount(panel).expect("unmounts");
    assert_eq!(
        win.popup_roots(),
        [menu_root],
        "the submenu went with its owner"
    );
    let holder = win.holder();
    win.phases.lease().unmount(holder).expect("unmounts");
    assert!(
        win.popup_roots().is_empty(),
        "the menu went with the holder"
    );
    assert!(win.take().iter().all(|line| !line.starts_with("dismiss")));
    assert_eq!(win.stats(), PopupStats::default());
}

/// One write that marks the owner and its pop-up's content builds the
/// content once, after the owner, in that frame (strict writes on): two
/// Builds, the holder's and the panel's.
#[test]
fn the_content_builds_after_its_owner() {
    let built = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            plant_if(phases, plant, Planted::PortalBuildsFirst);
        });
        win.tick();
        let before = win.phases.visits().lane(BUILD);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let deferred = win.frame_with(false).deferred;
            (deferred, win.phases.visits().lane(BUILD) - before)
        }))
        .ok()
    };
    assert_eq!(built(false), Some((0, 2)), "no deferral, each once");
    #[cfg(feature = "mutants")]
    assert!(
        !matches!(built(true), Some((0, _))),
        "planted: the content built first, and the owner's rebind deferred it"
    );
}

/// Past the window's room, a pop-up is refused and counted, and the
/// others stay open; a debug build stops, a release build reports it to
/// the declarer.
#[test]
fn past_the_room_a_pop_up_is_refused() {
    let pops: Vec<Pop> = (0..MAX_POPUPS as u64).map(Pop::new).collect();
    let mut win = Win::new(Some([50.0, 50.0]), pops.clone());
    assert_eq!(usize::from(win.stats().open), MAX_POPUPS);
    win.take();
    let mut more = pops;
    more.push(Pop::new(MAX_POPUPS as u64));
    win.set_pops(more);
    let framed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| win.frame()));
    assert_eq!(
        framed.is_err(),
        cfg!(debug_assertions),
        "a debug build stops"
    );
    assert_eq!(win.stats().refused, 1);
    assert_eq!(usize::from(win.stats().open), MAX_POPUPS);
    if !cfg!(debug_assertions) {
        assert_eq!(win.take(), [format!("refused {MAX_POPUPS} PopupsFull")]);
    }
}

/// A Build that names one key twice stops a debug build: the second
/// reconcile would unmount what the first named.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "twice")]
fn a_pop_up_named_twice_stops_a_debug_build() {
    Win::new(Some([50.0, 50.0]), vec![Pop::new(1), Pop::new(1)]);
}

/// A pop-up declared inside another takes at least that one's tier: a
/// float its notice's panel declares, and one its owner declares in the
/// notice's content, both go above the notice, a float the owner declares
/// beside it below.
#[test]
fn a_pop_up_inside_another_takes_its_tier() {
    let mut sub = Pop::new(1);
    sub.tier = Tier::Notice;
    sub.sub = Some(Tier::Float);
    let win = Win::new(Some([50.0, 50.0]), vec![sub, Pop::new(2)]);
    assert_eq!(win.keys(), [2, 1, 101], "declared by the notice's panel");
    let mut inner = Pop::new(1);
    inner.tier = Tier::Notice;
    inner.inner = Some(Tier::Float);
    let win = Win::new(Some([50.0, 50.0]), vec![inner, Pop::new(2)]);
    assert_eq!(win.keys(), [2, 1, 201], "declared in the notice's content");
}

/// A pop-up declared in another's content follows that one's tier: when
/// the other is mounted again at another tier, one anchored outside it
/// (here, to the window) is mounted again too, in its new tier's run, so
/// it never sits under the pop-up it is in.
#[test]
fn a_pop_up_inside_another_follows_its_new_tier() {
    let menu = Pop {
        inner: Some(Tier::Float),
        inner_edge: Some(Edge::Center),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([50.0, 50.0]), vec![menu, Pop::new(2)]);
    assert_eq!(w.keys(), [1, 201, 2], "one tier");
    let inner = w.root_of(201);
    w.set_pops(vec![
        Pop {
            tier: Tier::Notice,
            ..menu
        },
        Pop::new(2),
    ]);
    w.settle();
    assert_eq!(w.stats().open, 3, "none dismissed");
    assert_eq!(w.keys(), [2, 1, 201], "both above the float");
    assert_ne!(w.root_of(201), inner, "mounted again");
}

/// A pop-up declared in another's content stays above it: when the other
/// mounts a new root at the same tier (another hit rule), which ends that
/// tier's run, it mounts again after it.
#[test]
fn a_pop_up_inside_another_stays_above_its_new_root() {
    let menu = Pop {
        inner: Some(Tier::Float),
        inner_edge: Some(Edge::Center),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([50.0, 50.0]), vec![menu]);
    assert_eq!(w.keys(), [1, 201]);
    let inner = w.root_of(201);
    w.set_pops(vec![Pop {
        hits: Hits::Block,
        ..menu
    }]);
    w.settle();
    assert_eq!(w.stats().open, 2, "none dismissed");
    assert_eq!(w.keys(), [1, 201], "the inner one above its menu");
    assert_ne!(w.root_of(201), inner, "mounted again");
}

/// A modal pop-up's root blocks the pointer and takes the keys; named
/// again as not modal, it mounts a new root.
#[test]
fn a_modal_change_mounts_a_new_root() {
    let mut sheet = Pop::new(1);
    sheet.tier = Tier::Modal;
    sheet.modal = true;
    let mut win = Win::new(Some([50.0, 50.0]), vec![sheet]);
    let root = win.only_root();
    let flags = win.phases.nodes().node(root).expect("mounted").flags();
    let modal = NodeFlags::MODAL | NodeFlags::KEYS | NodeFlags::POINTER;
    assert!(flags.contains(modal));
    sheet.modal = false;
    win.set_pops(vec![sheet]);
    win.frame();
    let again = win.only_root();
    assert_ne!(again, root, "a new root");
    let flags = win.phases.nodes().node(again).expect("mounted").flags();
    assert!(!flags.intersects(NodeFlags::MODAL | NodeFlags::KEYS));
}

/// An answer closes the modal pop-up holding its node, once: false for a
/// node in none (the page, a menu), for a second answer, and for a
/// closing pop-up; under a closing front, the one below still answers.
#[test]
fn an_answer_closes_its_own_modal_pop_up_once() {
    let modal = |key| Pop {
        tier: Tier::Modal,
        modal: true,
        exit: 100,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(key)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![Pop::new(3)]);
    let anchor = w.anchor();
    let in_menu = w.panel(w.only_root());
    let mut lease = w.phases.lease();
    assert!(
        !lease.answer_modal(anchor, Reason::Chosen),
        "no modal pop-up"
    );
    assert!(
        !lease.answer_modal(in_menu, Reason::Chosen),
        "a menu is not one"
    );
    assert_eq!(w.popup_roots().len(), 1, "the menu stays");

    let mut w = Win::new(Some([20.0, 20.0]), vec![modal(1), modal(2)]);
    let upper = w.root_of(2);
    let in_upper = w.panel(upper);
    let anchor = w.anchor();
    let mut lease = w.phases.lease();
    assert!(
        !lease.answer_modal(anchor, Reason::Chosen),
        "the page is in none"
    );
    assert!(
        lease.answer_modal(in_upper, Reason::Chosen),
        "control: the front"
    );
    assert!(
        !lease.answer_modal(in_upper, Reason::Chosen),
        "answered once"
    );
    assert!(
        !lease.answer_modal(upper, Reason::Cancel),
        "its root, the same"
    );

    // The front let go by its owner: it fades, and answers nothing; the one
    // below answers.
    let mut w = Win::new(Some([20.0, 20.0]), vec![modal(1), modal(2)]);
    let (lower, upper) = (w.root_of(1), w.root_of(2));
    let (in_lower, in_upper) = (w.panel(lower), w.panel(upper));
    let start = Instant::now();
    w.set_pops(vec![modal(1)]);
    w.frame_at(false, start);
    assert!(w.phases.nodes().contains(upper), "control: fading");
    let mut lease = w.phases.lease();
    assert!(!lease.answer_modal(in_upper, Reason::Chosen), "closing");
    assert!(
        lease.answer_modal(in_lower, Reason::Chosen),
        "the one below"
    );
    assert!(!lease.answer_modal(in_lower, Reason::Chosen), "once");
}

/// Asked to close (a sheet's cancel), a modal pop-up takes no answer until
/// the next frame begins, in any dispatch before it, the other modal
/// unaffected; the ask asks for that frame. After it the ask holds nothing,
/// a later ask clears it, and a wrap of the frame numbers back to its own
/// leaves it over. Answered, it takes none again: it closes.
#[test]
fn a_modal_ask_holds_until_the_next_frame() {
    let modal = |key| Pop {
        tier: Tier::Modal,
        modal: true,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(key)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![modal(1), modal(2)]);
    let (in_lower, in_upper) = (w.panel(w.root_of(1)), w.panel(w.root_of(2)));
    let anchor = w.anchor();
    w.frame();
    assert!(!w.phases.wants_frame(), "control: at rest");
    assert!(!w.phases.lease().ask_modal(anchor), "the page is in none");
    assert!(!w.phases.wants_frame(), "an ask of none asks no frame");
    assert!(
        !w.phases.lease().modal_takes_answer(anchor),
        "none to answer"
    );
    let mut lease = w.phases.lease();
    assert!(lease.ask_modal(in_lower), "control: an open modal");
    assert!(!lease.modal_takes_answer(in_lower) && lease.modal_takes_answer(in_upper));
    assert!(!lease.answer_modal(in_lower, Reason::Chosen), "asked");
    assert!(w.phases.wants_frame(), "the ask asks for its frame");
    // A dispatch runs and ends nothing: only a frame's start does.
    w.send_at(&[], Instant::now());
    let mut lease = w.phases.lease();
    assert!(
        !lease.modal_takes_answer(in_lower),
        "after a dispatch, before it"
    );
    assert!(!lease.answer_modal(in_lower, Reason::Chosen), "still asked");
    w.frame();
    assert!(!w.phases.wants_frame(), "one frame");
    let mut lease = w.phases.lease();
    assert!(lease.modal_takes_answer(in_lower), "the frame ends it");
    assert!(lease.ask_modal(in_upper), "control: another ask");
    assert!(lease.modal_takes_answer(in_lower), "the old ask is over");
    assert!(lease.answer_modal(in_lower, Reason::Chosen), "answers");
    assert!(!lease.modal_takes_answer(in_lower), "answered: it closes");
    w.frame();
    assert!(
        !w.phases.lease().modal_takes_answer(in_lower),
        "closing, or gone"
    );

    // The frame numbers wrap back to the ask's.
    let mut w = Win::new(Some([20.0, 20.0]), vec![modal(1)]);
    let in_lower = w.panel(w.root_of(1));
    w.phases.number = 1;
    assert!(w.phases.lease().ask_modal(in_lower), "control: asked");
    w.phases.number = u32::MAX;
    w.frame();
    assert_eq!(w.phases.number, 1, "control: wrapped to the ask's");
    assert!(w.phases.lease().modal_takes_answer(in_lower), "over");
}

/// A pop-up's root unmounted by hand leaves the table at once, open or
/// owed, with no event, and its anchor is no longer one; its owner's next
/// naming opens it again. An owner unmounted while its pop-up is owed
/// takes the pop-up with it, unheard.
#[test]
fn a_root_unmounted_by_hand_leaves_the_table() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1)]);
    let root = win.only_root();
    let anchor = win.anchor();
    win.phases.lease().unmount(root).expect("unmounts");
    assert_eq!(win.stats(), PopupStats::default());
    let flags = win.phases.nodes().node(anchor).expect("mounted").flags();
    assert!(!flags.contains(NodeFlags::POPUP_ANCHOR));
    win.tick();
    win.frame();
    assert_ne!(win.only_root(), root, "opened again");
    assert_eq!(win.stats().open, 1);

    let mut owed = Pop::new(1);
    owed.dismiss = Dismiss::RESIZE;
    for by_owner in [false, true] {
        let mut win = Win::new(Some([50.0, 50.0]), vec![owed]);
        let root = win.only_root();
        win.phases.set_viewport(1000, 790, 1.0);
        assert_eq!(win.stats().owed, 1);
        win.take();
        let node = if by_owner { win.holder() } else { root };
        win.phases.lease().unmount(node).expect("unmounts");
        assert_eq!(win.stats(), PopupStats::default(), "gone, owed");
        win.send(&[]);
        assert!(win.take().is_empty(), "unheard");
    }
}

/// A new viewport places an open pop-up again without `RESIZE`: an
/// anchor near the window's new right edge shifts its panel inside.
#[test]
fn a_new_viewport_places_the_panel_again() {
    let mut win = Win::new(Some([350.0, 50.0]), vec![Pop::new(1)]);
    let root = win.only_root();
    let [x, ..] = anchor_rect([350.0, 50.0]);
    assert_eq!(win.placed(root).0.x, x);
    win.phases.set_viewport(500, 800, 1.0);
    assert!(win.frame());
    let at = win.placed(root).0;
    assert_eq!(at.x, 400.0, "shifted inside the window");
    assert_eq!(win.row0(root), Some([at.x, at.y]), "in this frame");
    assert_eq!(win.stats().open, 1);
}

/// `PortalNotSwept`: a pop-up its owner stopped naming stays open.
#[test]
fn an_unnamed_pop_up_closes() {
    let open = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            plant_if(phases, plant, Planted::PortalNotSwept);
        });
        win.set_pops(Vec::new());
        win.settle();
        win.popup_roots().len()
    };
    assert_eq!(open(false), 0);
    #[cfg(feature = "mutants")]
    assert_eq!(open(true), 1, "planted: still open");
}

/// `AnchorPassIgnoresEpoch`: a frame whose only change is a scroll leaves
/// the panel behind.
#[test]
fn a_scroll_alone_moves_the_panel() {
    let lag = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            plant_if(phases, plant, Planted::AnchorPassIgnoresEpoch);
        });
        let root = win.only_root();
        let start = win.placed(root).0;
        win.scroll(30.0);
        win.frame();
        start.y - win.placed(root).0.y
    };
    assert_eq!(lag(false), 30.0);
    #[cfg(feature = "mutants")]
    assert_eq!(lag(true), 0.0, "planted: it lags the scroll");
}

/// `TierIgnored`: a float opened after a tooltip goes under it.
#[test]
fn a_later_float_goes_under_a_tooltip() {
    let keys = |plant: bool| {
        let mut tip = Pop::new(1);
        tip.tier = Tier::Tooltip;
        let mut win = Win::planted(Some([50.0, 50.0]), vec![tip], |phases| {
            plant_if(phases, plant, Planted::TierIgnored);
        });
        win.set_pops(vec![tip, Pop::new(2)]);
        win.frame();
        win.keys()
    };
    assert_eq!(keys(false), [2, 1]);
    #[cfg(feature = "mutants")]
    assert_eq!(keys(true), [1, 2], "planted: the float over the tooltip");
}

/// `PlaceRemeasures`: the anchor pass never marks a Measure.
#[test]
fn following_measures_nothing() {
    let measured = |plant: bool| {
        let mut win = Win::planted(Some([50.0, 50.0]), vec![Pop::new(1)], |phases| {
            plant_if(phases, plant, Planted::PlaceRemeasures);
        });
        win.scroll(30.0);
        win.frame();
        let measures = win.measures();
        win.frame();
        win.measures() - measures
    };
    assert_eq!(measured(false), 0);
    #[cfg(feature = "mutants")]
    assert!(measured(true) > 0, "planted: the root measured again");
}

// ---------------------------------------------------------------------------
// Focus and the input rules
// ---------------------------------------------------------------------------

fn key(key: Key, pressed: bool) -> Input {
    Input::Key {
        key,
        code: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: Text::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn press(key_: Key) -> [Input; 2] {
    [key(key_, true), key(key_, false)]
}

fn click(at: Point) -> [Input; 2] {
    [down(at.x, at.y), up(at.x, at.y)]
}

fn blur(cause: BlurCause) -> Input {
    Input::Blur {
        stamp: Stamp::at(Instant::now()),
        cause,
    }
}

fn wheel(phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(0.0, -4.0),
        phase,
        stamp: Stamp::at(Instant::now()),
    }
}

/// A point inside `root`'s panel.
fn in_panel(w: &Win, root: NodeId) -> Point {
    let (at, _) = w.placed(root);
    Point::new(at.x + 10.0, at.y + 10.0)
}

/// The anchor's middle, at `[20, 20]` in the port.
const ON_ANCHOR: Point = Point::new(140.0, 130.0);

/// Lines of `log` that start with `start`.
fn lines(log: &[String], start: &str) -> Vec<String> {
    log.iter()
        .filter(|line| line.starts_with(start))
        .cloned()
        .collect()
}

/// A pop-up with [`Focus::Into`] takes the focus into its first Tab stop at
/// its opening, once laid out, and keeps the focus it took as its return
/// target; its close gives the focus back. A node its content named takes
/// it in place of that stop, and [`Focus::Keep`] leaves the focus.
#[test]
fn a_pop_up_takes_the_focus_in_and_gives_it_back() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    assert_eq!(w.focused(), Some(anchor));
    let into = |key, focus| Pop {
        focus,
        second: true,
        ..Pop::new(key)
    };
    w.set_pops(vec![into(1, Focus::Into)]);
    w.settle();
    let panel = w.panel(w.only_root());
    assert_eq!(w.focused(), Some(panel), "into its first Tab stop");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "given back at its close");

    let named = Pop {
        first: Some(2),
        ..into(2, Focus::Into)
    };
    w.set_pops(vec![named]);
    w.settle();
    let root = w.only_root();
    let second = w
        .phases
        .nodes()
        .children(root)
        .and_then(|kids| kids.into_iter().nth(1));
    assert!(
        second.is_some() && w.focused() == second,
        "into the node it named"
    );
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor));

    w.set_pops(vec![into(3, Focus::Keep)]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "kept");
}

/// A pop-up whose content has no Tab stop takes the focus on its root, so
/// its keys reach it, and its close gives the focus back. Tab from the root
/// finds no stop and stays; the root is no stop of the content's.
#[test]
fn a_pop_up_with_no_tab_stop_takes_the_focus_on_its_root() {
    acts(|acts| acts.plain = true);
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    }]);
    w.settle();
    let root = w.only_root();
    assert_eq!(w.focused(), Some(root));
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(w.focused(), Some(root), "no stop to go to");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "given back at its close");

    let second = Pop {
        focus: Focus::Into,
        second: true,
        ..Pop::new(2)
    };
    w.set_pops(vec![second]);
    w.settle();
    let root = w.only_root();
    let kids = w.phases.nodes().children(root).expect("mounted");
    let nodes: Vec<_> = kids.into_iter().collect();
    assert_eq!(w.focused(), Some(nodes[1]), "past the panel");
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(w.focused(), Some(nodes[2]));
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(w.focused(), Some(nodes[1]), "round, and never to the root");
}

/// The focused node of a pop-up that took the focus in goes: the focus
/// falls back to the pop-up's root, which can hold it, and its close gives
/// the focus back.
#[test]
fn a_pop_ups_focused_node_that_goes_leaves_the_focus_on_its_root() {
    acts(|acts| acts.plain = true);
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    let with = |second| Pop {
        focus: Focus::Into,
        second,
        ..Pop::new(1)
    };
    w.set_pops(vec![with(true)]);
    w.settle();
    let root = w.only_root();
    let nodes: Vec<_> = w
        .phases
        .nodes()
        .children(root)
        .expect("mounted")
        .into_iter()
        .collect();
    assert_eq!(w.focused(), Some(nodes[1]));
    w.set_pops(vec![with(false)]);
    w.settle();
    assert_eq!(w.only_root(), root, "the same pop-up");
    assert!(!w.phases.nodes().contains(nodes[1]), "its node went");
    assert_eq!(w.focused(), Some(root));
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "given back at its close");
}

/// A pop-up declared again with another focus is mounted again: its root
/// can hold the focus only when the pop-up takes it in.
#[test]
fn a_pop_up_declared_with_another_focus_is_mounted_again() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let takes = |w: &Win, root| {
        let flags = w.phases.nodes().node(root).expect("mounted").flags();
        flags.contains(NodeFlags::FOCUSABLE | NodeFlags::IN_SCOPE)
    };
    let mut roots = Vec::new();
    for focus in [Focus::Keep, Focus::Into, Focus::Keep] {
        w.set_pops(vec![Pop {
            focus,
            ..Pop::new(1)
        }]);
        w.settle();
        let root = w.only_root();
        assert_eq!(takes(&w, root), focus == Focus::Into, "{focus:?}");
        assert!(!roots.contains(&root), "{focus:?}: mounted again");
        roots.push(root);
    }
}

/// A close gives the focus back only when the focus was inside the pop-up
/// or nowhere: a press that focused a node outside keeps it, and a target
/// that cannot take the focus falls back to the anchor.
#[test]
fn a_close_leaves_a_focus_that_moved_out() {
    let pop = Pop {
        focus: Focus::Into,
        dismiss: Dismiss::OUTSIDE_PRESS,
        ..Pop::new(1)
    };
    let other = Pop {
        aim: Aim::Window(Edge::BottomRight),
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![other]);
    w.set_pops(vec![other, pop]);
    w.settle();
    let (outside, menu) = (w.root_of(2), w.root_of(1));
    assert_eq!(w.focused(), Some(w.panel(menu)));
    // A press on the other pop-up's panel closes the menu and focuses that
    // panel: the menu's close gives nothing back over it.
    w.send(&click(in_panel(&w, outside)));
    assert_eq!(
        w.focused(),
        Some(w.panel(outside)),
        "the press's focus stands"
    );
    assert_eq!(w.stats().open, 1);
}

/// [`Dismiss::OUTSIDE_PRESS`]: a press outside a pop-up closes it before
/// the down is delivered, and the down goes on to its target. Its panel,
/// a pop-up it declared and its anchor are inside.
#[test]
fn a_press_outside_closes_a_pop_up_and_goes_on() {
    let menu = Pop {
        dismiss: Dismiss::OUTSIDE_PRESS,
        sub: Some(Tier::Float),
        ..Pop::new(1)
    };
    let other = Pop {
        aim: Aim::Window(Edge::BottomRight),
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu, other]);
    assert_eq!(w.stats().open, 3, "the menu, its submenu and the other");
    let (menu_root, other_root, sub_root) = (w.root_of(1), w.root_of(2), w.root_of(101));
    w.take();
    for at in [in_panel(&w, menu_root), in_panel(&w, sub_root), ON_ANCHOR] {
        w.send(&click(at));
    }
    assert!(
        lines(&w.take(), "dismiss").is_empty(),
        "each press was inside"
    );
    assert_eq!(w.stats().open, 3);
    let at = in_panel(&w, other_root);
    w.send(&[down(at.x, at.y)]);
    let log = w.take();
    let place = |line: &str| log.iter().position(|seen| seen == line);
    let (closed, went_on) = (place("dismiss 1 OutsidePress"), place("panel down"));
    assert!(
        closed.is_some() && went_on.is_some() && closed < went_on,
        "closed, then the down went on: {log:?}"
    );
    assert_eq!(w.keys(), [2], "the submenu went with its menu");
}

/// A pop-up anchored to a rect of a node (a table cell) counts only that
/// rect as its anchor: a press on the node outside the rect closes it.
#[test]
fn a_press_beside_a_rect_anchor_closes_its_pop_up() {
    let editor = Pop {
        dismiss: Dismiss::OUTSIDE_PRESS,
        aim: Aim::Rect([0.0, 0.0, 20.0, 20.0]),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![editor]);
    w.take();
    w.send(&click(Point::new(125.0, 125.0)));
    assert!(lines(&w.take(), "dismiss").is_empty(), "inside the rect");
    w.send(&click(Point::new(150.0, 125.0)));
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 OutsidePress"]);
}

/// A tooltip's anchor is not inside it: a press on the control it names
/// closes it, before the down goes on to the control. A menu's anchor, the
/// control: inside.
#[test]
fn a_press_on_a_tooltips_anchor_closes_it_and_goes_on() {
    let tip = Pop {
        tier: Tier::Tooltip,
        dismiss: Dismiss::OUTSIDE_PRESS,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![tip]);
    w.take();
    w.send(&[down(ON_ANCHOR.x, ON_ANCHOR.y)]);
    let log = w.take();
    let place = |line: &str| log.iter().position(|seen| seen == line);
    let (closed, went_on) = (place("dismiss 1 OutsidePress"), place("anchor down"));
    assert!(
        closed.is_some() && went_on.is_some() && closed < went_on,
        "closed, then the down went on: {log:?}"
    );
    assert_eq!(w.stats().open, 0);
}

/// [`Dismiss::ANY_KEY`]: a fresh key press closes a tooltip before it is
/// routed, and goes on to the focus.
#[test]
fn a_key_closes_a_tooltip_and_goes_on() {
    acts(|acts| acts.more = true);
    let tip = Pop {
        tier: Tier::Tooltip,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![tip]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.take();
    w.send(&press(Key::Character('a')));
    assert_eq!(w.take(), ["dismiss 1 Key", "anchor key"]);
    assert_eq!(w.stats().open, 0);
}

/// [`Dismiss::FOCUS_OUT`]: the focus leaving a pop-up for a node outside it
/// closes it, with nothing given back; a move inside keeps it open.
#[test]
fn the_focus_leaving_a_pop_up_closes_it() {
    let pop = Pop {
        focus: Focus::Into,
        dismiss: Dismiss::FOCUS_OUT,
        second: true,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.settle();
    let root = w.only_root();
    let second = w
        .phases
        .nodes()
        .children(root)
        .and_then(|kids| kids.into_iter().nth(1))
        .expect("the second");
    w.take();
    w.phases.lease().focus(Some(second));
    w.send(&[]);
    assert_eq!(w.focused(), Some(second));
    assert!(lines(&w.take(), "dismiss").is_empty(), "a move inside");
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 FocusOut"]);
    assert_eq!(w.focused(), Some(anchor));
}

/// The window losing key: [`Dismiss::DEACTIVATE`] closes on any loss,
/// [`Dismiss::KEY_ELSEWHERE`] only when key went to another app or window,
/// not to the window's own sheet or an app panel.
#[test]
fn a_blur_closes_by_where_key_went() {
    let menu = Pop {
        dismiss: Dismiss::DEACTIVATE,
        ..Pop::new(1)
    };
    let popover = Pop {
        dismiss: Dismiss::KEY_ELSEWHERE,
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu, popover]);
    w.take();
    w.send(&[blur(BlurCause::OwnSheet)]);
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 Deactivate"]);
    w.settle();
    w.send(&[blur(BlurCause::OwnPanel)]);
    assert!(
        lines(&w.take(), "dismiss").is_empty(),
        "key went to an app panel"
    );
    w.set_pops(vec![menu, popover]);
    w.settle();
    assert_eq!(w.stats().open, 2, "the menu again");
    w.send(&[blur(BlurCause::Elsewhere)]);
    let mut closed = lines(&w.take(), "dismiss");
    closed.sort();
    assert_eq!(closed, ["dismiss 1 Deactivate", "dismiss 2 Deactivate"]);
}

/// [`EventCx::dismiss`] from content closes the pop-up holding it after
/// the input, and the focus the click put in it goes back; a modal
/// pop-up's cancel is only a request, which closes nothing.
#[test]
fn content_closes_its_pop_up_and_a_modal_cancel_is_a_request() {
    acts(|acts| acts.choose = Some(Reason::Chosen));
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![Pop::new(1)]);
    w.settle();
    let root = w.only_root();
    w.take();
    w.send(&click(in_panel(&w, root)));
    let log = w.take();
    assert_eq!(lines(&log, "panel chose"), ["panel chose true"]);
    assert_eq!(lines(&log, "dismiss"), ["dismiss 1 Chosen"]);
    assert_eq!(w.focused(), Some(anchor), "the click's focus given back");

    acts(|acts| acts.choose = Some(Reason::Cancel));
    let sheet = Pop {
        modal: true,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    w.set_pops(vec![sheet]);
    w.settle();
    let root = w.only_root();
    w.take();
    w.send(&click(in_panel(&w, root)));
    let log = w.take();
    assert_eq!(lines(&log, "panel chose"), ["panel chose false"]);
    assert!(lines(&log, "dismiss").is_empty());
    assert_eq!(w.stats().open, 1);
}

/// A modal pop-up's opening closes the open floats ([`Reason::ModalOpened`],
/// nothing given back) and takes the focus in; while it is up, a node
/// below it cannot take the focus. Its close gives the focus back to the
/// menu's own return target, the menu being gone.
#[test]
fn a_sheet_closes_the_menus_and_holds_the_focus() {
    let menu = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    let sheet = Pop {
        modal: true,
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![menu]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.only_root())), "into the menu");
    w.set_pops(vec![menu, sheet]);
    w.settle();
    w.take();
    w.send(&[]);
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 ModalOpened"]);
    let root = w.only_root();
    assert_eq!(w.focused(), Some(w.panel(root)), "into the sheet");
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    assert_eq!(w.focused(), Some(w.panel(root)), "the trap holds");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "the menu's return target");
}

/// With no focus, keys and Tab start in the last root that takes keys,
/// passing over an inert one (a pop-up's root on its way out).
#[test]
fn an_inert_root_takes_no_keys() {
    let pop = Pop {
        keys: true,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(
        w.focused(),
        Some(w.panel(root)),
        "control: Tab starts in it"
    );
    w.phases.lease().focus(None);
    w.send(&[]);
    w.phases
        .tree
        .table
        .set_core_flags(root, NodeFlags::INERT, true);
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(w.focused(), Some(w.anchor()), "the window's own first stop");
}

/// A blocking pop-up's opening ends the wheel sequence in progress, as a
/// capture that begins does: the rest of a fling goes nowhere. A passing
/// one leaves it running.
#[test]
fn a_menu_opening_ends_a_fling() {
    acts(|acts| acts.more = true);
    for hits in [Hits::Pass, Hits::Block] {
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
        w.send(&[mv(x, y), wheel(WheelPhase::Began)]);
        w.take();
        w.set_pops(vec![Pop {
            hits,
            aim: Aim::Window(Edge::Center),
            ..Pop::new(1)
        }]);
        w.settle();
        w.send(&[wheel(WheelPhase::Momentum)]);
        let wheels = lines(&w.take(), "anchor wheel");
        if hits == Hits::Block {
            assert_eq!(wheels, ["anchor wheel Cancelled"], "ended");
        } else {
            assert_eq!(wheels, ["anchor wheel Momentum"], "running");
        }
    }
}

/// [`EventCx::pass_capture`]: the anchor's press, captured, handed to a
/// pop-up's panel from a move: the panel gets the next moves and the up.
#[test]
fn a_captor_hands_its_press_to_a_pop_up() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![Pop::new(1)]);
    let panel = w.panel(w.only_root());
    acts(|acts| {
        acts.more = true;
        acts.capture = true;
        acts.pass = Some(panel);
    });
    let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
    w.send(&[mv(x, y), down(x, y)]);
    w.take();
    // One move a dispatch: a queue keeps only the last of its moves.
    w.send(&[mv(x + 1.0, y)]);
    w.send(&[mv(x + 2.0, y), up(x + 2.0, y)]);
    let log: Vec<_> = w
        .take()
        .into_iter()
        .filter(|line| !line.ends_with(" enter") && !line.ends_with(" leave"))
        .collect();
    assert_eq!(
        log,
        [
            "anchor move",
            "anchor passed true",
            "anchor cancel",
            "panel move",
            "panel up"
        ]
    );
}

/// A captor in the page, pressed again outside a pop-up whose dismissal
/// unmounts it: the capture ends on that down, which goes to the node
/// under it.
#[test]
fn a_dismissal_that_unmounts_the_captor_ends_its_capture_on_that_down() {
    let mut w = Win::new(Some([20.0, 20.0]), Vec::new());
    acts(|acts| {
        acts.capture = true;
        acts.unmounts = Some(w.anchor());
    });
    let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
    w.send(&[mv(x, y), down(x, y)]);
    let menu = Pop {
        dismiss: Dismiss::OUTSIDE_PRESS,
        aim: Aim::Window(Edge::TopLeft),
        ..Pop::new(1)
    };
    let other = Pop {
        aim: Aim::Window(Edge::BottomRight),
        ..Pop::new(2)
    };
    w.set_pops(vec![menu, other]);
    w.frame();
    assert_eq!(w.keys(), [1, 2]);
    w.take();
    let anchor = w.anchor();
    assert_eq!(
        w.phases.captor(),
        Some(anchor),
        "the anchor holds the capture"
    );
    let at = in_panel(&w, w.root_of(2));
    w.send(&[down(at.x, at.y)]);
    let log = w.take();
    assert_ne!(w.phases.captor(), Some(anchor));
    let place = |line: &str| log.iter().position(|seen| seen == line);
    let (closed, went_on) = (place("dismiss 1 OutsidePress"), place("panel down"));
    assert!(
        closed.is_some() && went_on.is_some() && closed < went_on,
        "closed, then the down went to the panel under it: {log:?}"
    );
}

/// [`Lease::focus_step`]: a step through the Tab order from a node, in its
/// root, either way, landing as a key's move.
#[test]
fn a_lease_steps_the_focus_from_a_node() {
    let pop = Pop {
        second: true,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    let kids: Vec<_> = w
        .phases
        .nodes()
        .children(root)
        .expect("its content")
        .into_iter()
        .collect();
    let [panel, second, third] = kids[..] else {
        panic!("three nodes: {kids:?}");
    };
    assert!(w.phases.lease().focus_step(panel, Step::Next));
    w.send(&[]);
    assert_eq!(w.focused(), Some(second), "on");
    assert!(w.phases.lease().focus_step(panel, Step::Back));
    w.send(&[]);
    assert_eq!(w.focused(), Some(third), "back, round the end");
}

/// A pop-up that keeps the focus (a tooltip) gives none back: with
/// nothing focused, its close by a key or by its owner leaves the focus
/// nowhere, not on its focusable anchor.
#[test]
fn a_pop_up_that_keeps_the_focus_gives_none() {
    let tip = Pop {
        tier: Tier::Tooltip,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![tip]);
    w.send(&press(Key::Character('a')));
    w.settle();
    assert_eq!(w.stats().open, 0);
    assert_eq!(w.focused(), None, "closed by a key");
    w.set_pops(vec![tip]);
    w.settle();
    assert_eq!(w.stats().open, 1);
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), None, "closed by its owner");
}

/// Tab, or Shift-Tab with `back`, pressed and let go.
fn tab(back: bool) -> [Input; 2] {
    let modifiers = if back {
        Modifiers::SHIFT
    } else {
        Modifiers::NONE
    };
    press(Key::Named(NamedKey::Tab)).map(|mut input| {
        if let Input::Key {
            modifiers: held, ..
        } = &mut input
        {
            *held = modifiers;
        }
        input
    })
}

/// A close with no node to give the focus to keeps Tab's place: the
/// focus stays nowhere, and Tab, or Shift-Tab, goes on from the return
/// target as if it still held the focus, to the stop after it, or the one
/// before. A return target turned off keeps its own place; one that
/// unmounted with its anchor, the gap it left (its close's dismissal
/// comes at the next dispatch). A focus on a node drops the place, and so
/// does the app's clear: Tab then starts at the window's first stop.
#[test]
fn a_close_with_no_node_to_give_the_focus_keeps_tabs_place() {
    acts(|acts| acts.flank = true);
    let into = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    for gone in [false, true] {
        for back in [false, true] {
            let mut w = Win::new(Some([20.0, 20.0]), vec![]);
            let (anchor, (before, after)) = (w.anchor(), w.flanks());
            w.phases.lease().focus(Some(anchor));
            w.send(&[]);
            w.set_pops(vec![into]);
            w.settle();
            let root = w.only_root();
            assert_eq!(w.focused(), Some(w.panel(root)), "control: into it");
            if gone {
                w.set_anchor(None);
                w.frame();
                w.send(&[]);
                assert!(!w.phases.nodes().contains(anchor), "control: gone");
            } else {
                w.phases
                    .lease()
                    .set_flags(anchor, NodeFlags::POINTER)
                    .expect("mounted");
                w.set_pops(vec![]);
            }
            w.settle();
            assert!(!w.phases.nodes().contains(root), "control: closed");
            assert_eq!(w.focused(), None, "no control the user did not pick");
            w.send(&tab(back));
            let next = if back { before } else { after };
            assert_eq!(w.focused(), Some(next), "gone {gone}, back {back}");
        }
    }

    // Dropped by a focus on a node, then the app's clear; and by the clear
    // alone.
    for moved in [true, false] {
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let (anchor, (before, after)) = (w.anchor(), w.flanks());
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w.set_pops(vec![into]);
        w.settle();
        w.phases
            .lease()
            .set_flags(anchor, NodeFlags::POINTER)
            .expect("mounted");
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), None);
        if moved {
            w.phases.lease().focus(Some(after));
            w.send(&[]);
            assert_eq!(w.focused(), Some(after));
        }
        w.phases.lease().focus(None);
        w.send(&[]);
        w.send(&tab(false));
        assert_eq!(w.focused(), Some(before), "moved {moved}: from the start");
    }
}

/// A submenu closing together with its menu (orphaned unmount, or fading
/// dismissal with a disabled opener) preserves the menu's kept Tab place
/// rather than clobbering it with the submenu's dead or fading opener.
/// Closing only the submenu while its menu stays live keeps the item's
/// place inside the menu.
#[test]
fn a_submenu_closing_with_its_menu_keeps_the_menus_tab_place() {
    // 1. Orphaned unmount (menu opener gone while focus is in submenu).
    // 2. Fading dismissal (menu and submenu dismiss together while opener is disabled).
    for fading in [false, true] {
        for back in [false, true] {
            acts(|acts| {
                *acts = Acts::NONE;
                acts.flank = true;
                acts.sub_focus = Focus::Into;
                acts.sub_dismiss = if fading {
                    Dismiss::ANY_KEY
                } else {
                    Dismiss::NONE
                };
            });
            let menu = Pop {
                focus: Focus::Into,
                dismiss: if fading {
                    Dismiss::ANY_KEY
                } else {
                    Dismiss::NONE
                },
                exit: if fading { 100 } else { 0 },
                ..Pop::new(1)
            };
            let mut win = Win::new(Some([20.0, 20.0]), vec![]);
            let (anchor, (before, after_node)) = (win.anchor(), win.flanks());
            win.phases.lease().focus(Some(anchor));
            win.send(&[]);
            // Two-step open so submenu's return target is `menu_panel` (inside `menu_root`).
            let start = Instant::now();
            win.set_pops(vec![menu]);
            win.frame_at(false, start);
            win.phases.rehover(start);
            assert_eq!(win.focused(), Some(win.panel(win.only_root())));
            win.set_pops(vec![Pop {
                sub: Some(Tier::Float),
                ..menu
            }]);
            win.frame_at(false, start);
            win.phases.rehover(start);
            assert_eq!(win.stats().open, 2, "control: menu and submenu open");
            assert_eq!(win.focused(), Some(win.panel(win.popup_roots()[1])));
            if fading {
                win.phases
                    .lease()
                    .set_flags(anchor, NodeFlags::POINTER)
                    .expect("mounted");
                win.send_at(&press(Key::Character('a')), start);
                assert_eq!(win.focused(), None, "fading: focus goes nowhere");
                win.send_at(&tab(back), start);
            } else {
                win.set_anchor(None);
                win.frame();
                win.send(&[]);
                win.settle();
                assert!(win.popup_roots().is_empty(), "control: both closed");
                assert_eq!(win.focused(), None, "orphaned: focus goes nowhere");
                win.send(&tab(back));
            }
            let expected = if back { before } else { after_node };
            assert_eq!(
                win.focused(),
                Some(expected),
                "fading {fading}, back {back}"
            );
        }
    }

    // 3. Control: submenu closes alone while menu stays live and its opener is disabled.
    acts(|acts| {
        *acts = Acts::NONE;
        acts.flank = true;
        acts.sub_focus = Focus::Into;
        acts.sub_dismiss = Dismiss::ANY_KEY;
    });
    let menu = Pop {
        focus: Focus::Into,
        keys: true,
        second: true,
        ..Pop::new(1)
    };
    let mut win = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = win.anchor();
    win.phases.lease().focus(Some(anchor));
    win.send(&[]);
    win.set_pops(vec![menu]);
    win.settle();
    let menu_panel = win.panel(win.only_root());
    assert_eq!(win.focused(), Some(menu_panel), "control: focus in menu");
    win.set_pops(vec![Pop {
        sub: Some(Tier::Float),
        ..menu
    }]);
    win.settle();
    assert_eq!(win.stats().open, 2, "control: menu and submenu open");
    let menu_second = win
        .phases
        .tree
        .table
        .node(menu_panel)
        .and_then(crate::node::NodeRef::next_sibling)
        .expect("second");
    win.phases
        .lease()
        .set_flags(menu_panel, NodeFlags::POINTER)
        .expect("mounted");
    win.send(&press(Key::Character('a')));
    assert_eq!(win.stats().open, 1, "control: only submenu closed");
    assert_eq!(win.focused(), None, "no focus in menu");
    win.send(&tab(false));
    assert_eq!(
        win.focused(),
        Some(menu_second),
        "submenu place inside menu"
    );
}

/// A replacing pop-up whose inherited return target is already gone carries
/// over the closing pop-up's saved place instead of recording an all-`None`
/// `TabPlace`.
#[test]
fn a_replacing_pop_up_carries_over_its_predecessors_saved_place() {
    acts(|acts| {
        *acts = Acts::NONE;
        acts.flank = true;
    });
    let first_pop = Pop {
        focus: Focus::Into,
        exit: 100,
        ..Pop::new(1)
    };
    let replacement = Pop {
        focus: Focus::Into,
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    let mut win = Win::new(Some([20.0, 20.0]), vec![]);
    let (anchor, (_before, after_node)) = (win.anchor(), win.flanks());
    win.phases.lease().focus(Some(anchor));
    win.send(&[]);
    win.set_pops(vec![first_pop]);
    let start = Instant::now();
    win.frame_at(false, start);
    win.phases.rehover(start);
    // In one frame: drop `anchor` (owed AnchorGone, not orphaned since Holder owns it)
    // and open `replacement` while focus is still inside `first_pop`.
    win.set_anchor(None);
    win.set_pops(vec![replacement]);
    win.frame_at(false, after(start, 20));
    win.phases.rehover(after(start, 20));
    assert!(
        !win.phases.nodes().contains(anchor),
        "control: anchor unmounted before replacement closed"
    );
    assert_eq!(win.stats().open, 1, "control: replacement open");
    let rep_root = win
        .popup_roots()
        .into_iter()
        .last()
        .expect("replacement root");
    assert_eq!(
        win.focused(),
        Some(win.panel(rep_root)),
        "control: focus moved into replacement"
    );
    win.set_pops(vec![]);
    win.frame_at(false, after(start, 200));
    win.phases.rehover(after(start, 200));
    assert_eq!(win.focused(), None, "replacement closed with no focus");
    win.send_at(&tab(false), after(start, 200));
    assert_eq!(win.focused(), Some(after_node), "carried-over place");
}

/// A return target hidden in Layout during the same frame a pop-up closes
/// (with or without fade) must not take trusted focus and must keep Tab's
/// place.
#[test]
fn a_same_frame_hide_of_the_return_target_keeps_tabs_place() {
    for fading in [false, true] {
        for back in [false, true] {
            acts(|acts| {
                *acts = Acts::NONE;
                acts.flank = true;
            });
            let into = Pop {
                focus: Focus::Into,
                exit: if fading { 100 } else { 0 },
                ..Pop::new(1)
            };
            let mut win = Win::new(Some([20.0, 20.0]), vec![]);
            let (anchor, (before, after_node)) = (win.anchor(), win.flanks());
            win.phases.lease().focus(Some(anchor));
            win.send(&[]);
            win.set_pops(vec![into]);
            let start = Instant::now();
            win.frame_at(false, start);
            win.phases.rehover(start);
            assert_eq!(win.focused(), Some(win.panel(win.only_root())));

            // In one frame: close the pop-up and skip measuring `anchor`.
            acts(|acts| {
                acts.flank = true;
                acts.hide_node = Some(anchor);
            });
            win.set_pops(vec![]);
            win.phases.set_viewport(1000, 801, 1.0);
            win.frame_at(false, after(start, 10));
            win.phases.rehover(after(start, 10));
            assert!(
                win.phases.tree.entries[anchor.index() as usize]
                    .committed
                    .is_none(),
                "control: anchor hidden by Layout"
            );
            assert_eq!(win.focused(), None, "hidden target takes no focus");
            win.send_at(&tab(back), after(start, 10));
            let expected = if back { before } else { after_node };
            assert_eq!(
                win.focused(),
                Some(expected),
                "fading {fading}, back {back}"
            );
        }
    }
}

/// A `Dismiss` handler that disables or unmounts the return target after
/// `restore_focus` ran still keeps Tab's place.
#[test]
fn a_dismiss_handler_invalidating_the_return_target_keeps_tabs_place() {
    for unmount in [false, true] {
        for back in [false, true] {
            acts(|acts| {
                *acts = Acts::NONE;
                acts.flank = true;
            });
            let into = Pop {
                focus: Focus::Into,
                dismiss: Dismiss::ANY_KEY,
                ..Pop::new(1)
            };
            let mut win = Win::new(Some([20.0, 20.0]), vec![]);
            let (anchor, (before, after_node)) = (win.anchor(), win.flanks());
            win.phases.lease().focus(Some(anchor));
            win.send(&[]);
            win.set_pops(vec![into]);
            win.settle();
            acts(|acts| {
                acts.flank = true;
                if unmount {
                    acts.unmounts = Some(anchor);
                } else {
                    acts.disables = Some(anchor);
                }
            });
            win.send(&press(Key::Character('a')));
            win.settle();
            assert_eq!(win.focused(), None, "invalidated target takes no focus");
            win.send(&tab(back));
            let expected = if back { before } else { after_node };
            assert_eq!(
                win.focused(),
                Some(expected),
                "unmount {unmount}, back {back}"
            );
        }
    }
}

/// A key that closes the pop-up holding the focus goes on to the focus
/// given back, in the same input.
#[test]
fn a_key_that_closes_the_focused_pop_up_reaches_the_focus_given_back() {
    acts(|acts| acts.more = true);
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![Pop {
        focus: Focus::Into,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    }]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.only_root())));
    w.take();
    w.send(&press(Key::Character('a')));
    assert_eq!(w.take(), ["dismiss 1 Key", "anchor key"]);
    assert_eq!(w.focused(), Some(anchor));
}

/// A sheet declared in a popover (a confirm) leaves the popover open
/// under it; an alert closes a dropdown declared in an older sheet, whose
/// tier was raised to the sheet's.
#[test]
fn a_modal_opening_closes_the_floats_it_is_not_in() {
    let popover = Pop {
        inner: Some(Tier::Modal),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![popover]);
    w.take();
    w.send(&[]);
    assert!(lines(&w.take(), "dismiss").is_empty(), "{:?}", w.keys());
    assert_eq!(w.stats().open, 2, "the popover and its sheet");

    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        inner: Some(Tier::Float),
        ..Pop::new(2)
    };
    let alert = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(3)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
    assert_eq!(w.stats().open, 2, "the sheet and its dropdown");
    w.set_pops(vec![sheet, alert]);
    w.settle();
    w.take();
    w.send(&[]);
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 202 ModalOpened"]);
    assert_eq!(w.stats().open, 2, "the sheet and the alert");
}

/// A pop-up opened in the frame its predecessor closes (a menu swapped
/// for another) takes over the predecessor's return target.
#[test]
fn a_swapped_menu_keeps_the_return_target() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    }]);
    w.settle();
    let next = Pop {
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    w.set_pops(vec![next]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.only_root())), "into the second");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "the first one's return target");
}

/// A restore is the weakest ask: the app's own focus ask in the same turn
/// as the close stands.
#[test]
fn an_asked_focus_beats_a_restore() {
    let other = Pop {
        aim: Aim::Window(Edge::BottomRight),
        ..Pop::new(2)
    };
    let menu = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![other]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![other, menu]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(1))));
    let field = w.panel(w.root_of(2));
    w.phases.lease().focus(Some(field));
    w.set_pops(vec![other]);
    w.settle();
    assert_eq!(w.focused(), Some(field));
}

/// A return target that can no longer take the focus gives way to the
/// anchor.
#[test]
fn a_gone_return_target_falls_back_to_the_anchor() {
    let other = Pop {
        aim: Aim::Window(Edge::BottomRight),
        ..Pop::new(2)
    };
    let menu = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![other]);
    let field = w.panel(w.root_of(2));
    w.phases.lease().focus(Some(field));
    w.send(&[]);
    w.set_pops(vec![other, menu]);
    w.settle();
    w.set_pops(vec![menu]);
    w.settle();
    assert_eq!(
        w.focused(),
        Some(w.panel(w.only_root())),
        "kept in the menu"
    );
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(w.anchor()));
}

/// A pop-up re-declared with other rules is judged by the new ones.
#[test]
fn a_re_declared_rule_set_is_the_one_tested() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![Pop::new(1)]);
    w.set_pops(vec![Pop {
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    }]);
    w.settle();
    w.take();
    w.send(&press(Key::Character('a')));
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 Key"]);
}

/// An alert over a sheet gives the focus back to the sheet, and the sheet
/// to the page.
#[test]
fn an_alert_gives_the_focus_to_its_sheet_then_the_sheet_to_the_page() {
    let modal = |key| Pop {
        modal: true,
        tier: Tier::Modal,
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(key)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![modal(1)]);
    w.settle();
    let sheet = w.panel(w.only_root());
    assert_eq!(w.focused(), Some(sheet));
    w.set_pops(vec![modal(1), modal(2)]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "into the alert");
    w.set_pops(vec![modal(1)]);
    w.settle();
    assert_eq!(w.focused(), Some(sheet), "back to the sheet");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor), "back to the page");
}

/// A press in a list its field declared is inside the field: the field
/// keeps the focus (`BLUR_OUTSIDE`).
#[test]
fn a_press_in_a_fields_list_keeps_the_field_focused() {
    acts(|acts| {
        acts.plain = true;
        acts.field = true;
    });
    let mut w = Win::new(Some([20.0, 20.0]), vec![Pop::new(1)]);
    let field = w.holder();
    w.phases.lease().focus(Some(field));
    w.send(&[]);
    assert_eq!(w.focused(), Some(field));
    w.send(&click(in_panel(&w, w.only_root())));
    assert_eq!(w.focused(), Some(field), "inside, logically");
    w.send(&click(Point::new(900.0, 700.0)));
    assert_eq!(w.focused(), None, "control: a press outside blurs it");
}

/// A pop-up declared in a menu's content by the owner's Build (its host
/// is the menu, its owner the holder) is inside the menu: a press in it
/// leaves the menu open.
#[test]
fn a_press_in_a_pop_up_declared_in_a_menus_content_is_inside_it() {
    let menu = Pop {
        dismiss: Dismiss::OUTSIDE_PRESS,
        inner: Some(Tier::Float),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu]);
    assert_eq!(w.stats().open, 2, "the menu and the one in it");
    w.take();
    w.send(&click(in_panel(&w, w.root_of(201))));
    assert!(
        lines(&w.take(), "dismiss").is_empty(),
        "inside, by its host"
    );
    w.send(&click(Point::new(900.0, 700.0)));
    assert_eq!(
        lines(&w.take(), "dismiss 1"),
        ["dismiss 1 OutsidePress"],
        "control"
    );
}

/// A pop-up named under another node than before takes that node as its
/// host: once the node it was first declared in goes, a press in it is
/// still inside its menu.
#[test]
fn a_pop_up_named_elsewhere_takes_its_new_host() {
    let menu = Pop {
        dismiss: Dismiss::OUTSIDE_PRESS,
        inner: Some(Tier::Float),
        wrap: true,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu]);
    assert_eq!(w.stats().open, 2, "the menu and the one in it");
    let inner = w.root_of(201);
    w.set_pops(vec![Pop {
        wrap: false,
        ..menu
    }]);
    w.settle();
    assert_eq!(w.root_of(201), inner, "the same pop-up, kept");
    w.take();
    w.send(&click(in_panel(&w, inner)));
    assert!(
        lines(&w.take(), "dismiss").is_empty(),
        "inside, by its new host"
    );
}

/// `ms` milliseconds after `start`.
fn after(start: Instant, ms: u64) -> Instant {
    start + Duration::from_millis(ms)
}

/// A pop-up with an exit, closed: inert (a press on its panel reaches
/// the page), frozen where it was, its row's opacity falling on sampled
/// frames from the first one (not from the close), which draws it a
/// frame period in; the frame that draws 0 asks for no other, and the
/// re-test after it unmounts the root.
#[test]
fn a_pop_up_with_an_exit_fades_out_inert_then_unmounts() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    let (at, _) = w.placed(root);
    let start = Instant::now();
    w.take();
    w.send_at(&press(Key::Character('a')), start);
    assert_eq!(lines(&w.take(), "dismiss"), ["dismiss 1 Key"]);
    assert_eq!((w.stats().open, w.stats().closing), (0, 1));
    assert!(w.phases.nodes().contains(root), "mounted while it fades");
    assert!(w.phases.wants_frame(), "its fade asks for a frame");
    w.send_at(&click(in_panel(&w, root)), start);
    assert!(lines(&w.take(), "panel").is_empty(), "inert: no hits");
    // Its first frame comes 60 ms after the close: the fade starts there.
    w.frame_at(false, after(start, 60));
    let first = w.row0_opacity(root).expect("written");
    assert!(first > 0.0 && first < 1.0, "a frame in: {first}");
    assert_eq!(w.popup_roots(), [root], "let go by its owner, still drawn");
    w.scroll(10.0);
    w.frame_at(false, after(start, 110));
    let opacity = w.row0_opacity(root).expect("written");
    assert!(opacity > 0.0 && opacity < first, "half way: {opacity}");
    assert_eq!(w.row0(root), Some([at.x, at.y]), "frozen where it was");
    assert!(w.phases.wants_frame());
    w.frame_at(false, after(start, 160));
    assert_eq!(w.row0_opacity(root), Some(0.0), "its end drawn");
    assert!(w.phases.nodes().contains(root));
    assert!(!w.phases.wants_frame(), "no frame after its end");
    w.phases.rehover(after(start, 160));
    assert!(!w.phases.nodes().contains(root), "unmounted at the re-test");
    assert_eq!(w.stats(), PopupStats::default());
    w.frame();
    assert!(!w.phases.wants_frame());

    // Let go by its owner, never owed: inert from its fade's start.
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    w.set_pops(vec![]);
    w.frame_at(false, start);
    assert_eq!(w.stats().closing, 1, "control: it fades");
    w.take();
    w.send_at(&click(in_panel(&w, root)), start);
    assert!(lines(&w.take(), "panel").is_empty(), "swept: no hits");
}

/// With motion off, or the window covered, a pop-up with an exit unmounts
/// at its close; a dispatch in a covered window ends a fade under way.
#[test]
fn with_motion_off_or_covered_a_close_unmounts_at_once() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    for case in ["off", "covered", "covered later"] {
        let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
        let root = w.only_root();
        match case {
            "off" => w.phases.set_motion_mode(MotionMode::Off),
            "covered" => w.phases.set_occluded(true),
            _ => {}
        }
        w.send(&press(Key::Character('a')));
        if case == "covered later" {
            assert_eq!(w.stats().closing, 1, "control: it fades");
            w.phases.set_occluded(true);
            w.send(&[]);
        }
        assert!(!w.phases.nodes().contains(root), "{case}: unmounted");
        assert_eq!(w.stats().closing, 0, "{case}");
    }

    // Covered after its close, before its first frame, with no dispatch
    // while covered: drawn to its end at the cover, never played at the
    // uncovering.
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    w.send(&press(Key::Character('a')));
    assert!(w.phases.popups_want_frame(), "control: its fade asks");
    w.phases.set_occluded(true);
    assert!(!w.phases.popups_want_frame(), "ended at the cover");
    w.phases.set_occluded(false);
    w.frame_at(true, Instant::now());
    assert_eq!(w.row0_opacity(root), Some(0.0), "the uncovering draws 0");
    w.phases.rehover(Instant::now());
    assert!(!w.phases.nodes().contains(root));
}

/// An exit longer than [`Motion::MAX_MS`] ends there.
#[test]
fn an_exit_ends_at_its_longest() {
    let pop = Pop {
        exit: 1000,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    let start = Instant::now();
    w.send_at(&press(Key::Character('a')), start);
    w.frame_at(false, start);
    w.frame_at(false, after(start, u64::from(Motion::MAX_MS)));
    assert_eq!(w.row0_opacity(root), Some(0.0), "its end drawn");
    assert!(!w.phases.wants_frame());
}

/// An unsampled frame draws a fade at its end, so frames with no clock
/// never keep one going; a FULL frame during a fade writes the value it
/// shows.
#[test]
fn an_unsampled_frame_ends_a_fade_and_a_full_one_keeps_it() {
    let pop = Pop {
        exit: 200,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    let start = Instant::now();
    w.send_at(&press(Key::Character('a')), start);
    w.frame_at(false, start);
    w.frame_at(false, after(start, 50));
    let shown = w.row0_opacity(root).expect("written");
    w.frame_at(false, after(start, 50));
    assert_eq!(w.row0_opacity(root), None, "unchanged: no write");
    w.frame_at(true, after(start, 50));
    assert_eq!(w.row0_opacity(root), Some(shown), "a FULL frame keeps it");
    w.frame();
    assert_eq!(w.row0_opacity(root), Some(0.0), "unsampled: its end");
    assert!(!w.phases.wants_frame());
    w.phases.rehover(after(start, 60));
    assert!(!w.phases.nodes().contains(root));
}

/// A motion over `ms`, eased out.
const fn motion(ms: u16, scale: f32, slide: f32, fade: bool) -> Motion {
    Motion {
        ms,
        curve: Curve::EaseOut,
        scale,
        slide,
        fade,
    }
}

/// A window at `anchor` whose pop-up `pop` opens in a sampled frame at
/// `start` (an unsampled one would end its enter), planted with `plant`.
fn open_at(
    anchor: [f32; 2],
    pop: Pop,
    start: Instant,
    plant: impl FnOnce(&mut Phases),
) -> (Win, NodeId) {
    let mut w = Win::planted(Some(anchor), Vec::new(), plant);
    w.set_pops(vec![pop]);
    w.frame_at(false, start);
    let root = w.only_root();
    (w, root)
}

/// A placement row's scale, and its translation less `at`.
fn moved(row: RowLocal, at: Point) -> (f32, [f32; 2]) {
    (
        row.affine[0][0],
        [row.affine[2][0] - at.x, row.affine[2][1] - at.y],
    )
}

/// The bare row at `at`: no scale.
const fn rest_at(at: Point) -> [[f32; 2]; 3] {
    [[1.0, 0.0], [0.0, 1.0], [at.x, at.y]]
}

/// An enter is drawn on the placement row from the opening frame, a
/// frame period in (never at its far end), while hits and the child
/// offset stay at rest; it asks for frames while it moves, its last frame
/// writes the bare resting row, and then nothing is written.
#[test]
fn an_enter_is_drawn_from_its_first_frame_and_ends_on_the_rest_row() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, side) = w.placed(root);
    assert_eq!(side, Side::Below);
    let first = w.row0_local(root).expect("written");
    let (scale, [_, dy]) = moved(first, at);
    assert!(
        first.opacity > 0.0 && first.opacity < 1.0,
        "a frame in: {}",
        first.opacity
    );
    assert!(scale > 0.97 && scale < 1.0, "shrunk, a frame in: {scale}");
    assert!(dy < 0.0, "nearer its anchor, above its place: {dy}");
    assert_eq!(w.phases.child_offset(root), [at.x, at.y], "at rest");
    assert!(w.phases.wants_frame(), "it moves");
    w.frame_at(false, after(start, 50));
    let half = w.row0_local(root).expect("written");
    assert!(half.opacity > first.opacity && half.affine[0][0] > scale);
    w.frame_at(false, after(start, 100));
    let end = w.row0_local(root).expect("written");
    assert_eq!(
        (end.affine, end.opacity),
        (rest_at(at), 1.0),
        "the bare row"
    );
    assert!(!w.phases.wants_frame(), "no frame after its end");
    w.frame_at(false, after(start, 120));
    assert_eq!(w.row0(root), None, "at rest: no write");
}

/// An enter with no fade draws its pop-up whole in its first frame.
#[test]
fn an_enter_with_no_fade_is_opaque_in_its_first_frame() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, false),
        ..Pop::new(1)
    };
    let (w, root) = open_at([50.0, 50.0], pop, Instant::now(), |_| {});
    let row = w.row0_local(root).expect("written");
    assert_eq!(row.opacity, 1.0);
    assert!(row.affine[0][0] < 1.0, "control: it moves");
}

/// Calm plays only an enter's fade, Off none of it; an enter with
/// nothing left asks for no frame.
#[test]
fn calm_keeps_only_an_enters_fade_and_off_drops_it() {
    let full = motion(100, 0.97, 4.0, true);
    let unfaded = Motion {
        fade: false,
        ..full
    };
    for (mode, enter, plays) in [
        (MotionMode::Calm, full, true),
        (MotionMode::Calm, unfaded, false),
        (MotionMode::Off, full, false),
    ] {
        let pop = Pop {
            enter,
            ..Pop::new(1)
        };
        let (w, root) = open_at([50.0, 50.0], pop, Instant::now(), |phases| {
            phases.set_motion_mode(mode);
        });
        let (at, _) = w.placed(root);
        let row = w.row0_local(root).expect("written");
        assert_eq!(row.affine, rest_at(at), "{mode:?}: no scale, no slide");
        assert_eq!(row.opacity < 1.0, plays, "{mode:?}: {}", row.opacity);
        assert_eq!(w.phases.wants_frame(), plays, "{mode:?}");
    }
}

/// An enter's slide starts nearer the anchor on each side, and its scale
/// pivots on the anchor's middle on the panel's near edge; over the
/// anchor, with no side, it scales about the panel's centre and does not
/// slide.
#[test]
fn an_enter_slides_from_its_anchor_and_scales_about_its_near_edge() {
    let first = |side: Side, enter: Motion| {
        let pop = Pop {
            enter,
            place: Place::new(side),
            ..Pop::new(1)
        };
        let (w, root) = open_at([150.0, 150.0], pop, Instant::now(), |_| {});
        let (at, placed) = w.placed(root);
        assert_eq!(placed, side, "control: room on every side");
        let mid = w.phases.popup_placed(root).expect("placed").anchor_mid;
        let (scale, delta) = moved(w.row0_local(root).expect("written"), at);
        (scale, delta, mid)
    };
    let sign = |v: f32| {
        if v > 0.0 {
            1.0
        } else if v < 0.0 {
            -1.0
        } else {
            0.0
        }
    };
    let [width, height] = Pop::new(1).panel;
    for (side, toward) in [
        (Side::Below, [0.0, -1.0]),
        (Side::Above, [0.0, 1.0]),
        (Side::Right, [-1.0, 0.0]),
        (Side::Left, [1.0, 0.0]),
        (Side::Over { row_y: 0.0 }, [0.0, 0.0]),
    ] {
        let (scale, [dx, dy], _) = first(side, motion(100, 1.0, 4.0, false));
        assert_eq!(scale, 1.0, "{side:?}");
        assert_eq!([sign(dx), sign(dy)], toward, "{side:?}: slid {dx}, {dy}");
        let (scale, [dx, dy], mid) = first(side, motion(100, 0.97, 0.0, false));
        let pivot = match side {
            Side::Below => [mid, 0.0],
            Side::Above => [mid, height],
            Side::Right => [0.0, mid],
            Side::Left => [width, mid],
            Side::Over { .. } => [width * 0.5, height * 0.5],
        };
        let shrink = 1.0 - scale;
        assert!(shrink > 0.0, "{side:?}: control, it shrinks");
        let got = [dx / shrink, dy / shrink];
        assert!(
            (got[0] - pivot[0]).abs() < 0.01 && (got[1] - pivot[1]).abs() < 0.01,
            "{side:?}: pivot {got:?}, not {pivot:?}"
        );
    }
}

/// A close during an enter plays the exit from the pose last drawn: its
/// opacity never rises above that and falls to 0, its scale never moves
/// back toward rest, and it plays only the share of its length left (the
/// drawn opacity's, for a fade).
#[test]
fn a_close_mid_enter_exits_from_the_pose_drawn() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, _) = w.placed(root);
    let drawn = w.row0_local(root).expect("written");
    assert!(drawn.opacity < 0.3, "control: early in its enter");
    let (scale, _) = moved(drawn, at);
    assert!(scale < 1.0, "control: scaled");
    w.send_at(&press(Key::Character('a')), after(start, 5));
    assert_eq!(w.stats().closing, 1);
    let mut last = drawn.opacity;
    for ms in [15, 40] {
        w.frame_at(false, after(start, ms));
        if let Some(row) = w.row0_local(root) {
            assert!(row.opacity <= last, "{ms} ms: {} over {last}", row.opacity);
            assert_eq!(moved(row, at).0, scale, "{ms} ms: its scale held");
            last = row.opacity;
        }
    }
    assert_eq!(last, 0.0, "its end drawn, a share of its length in");
    assert!(!w.phases.wants_frame());
}

/// Every write of the placement row during an enter carries the enter's
/// pose. An anchor scrolled mid-enter, in a frame whose pose shows no
/// change (so the motion pass writes nothing), moves the row faded and
/// scaled as before, and a FULL frame writes it again. An owed pop-up
/// that will play its exit holds the pose drawn, which a FULL frame
/// writes, and its exit starts there.
#[test]
fn a_placement_mid_enter_keeps_the_enters_pose() {
    let enter = motion(100, 0.97, 4.0, true);
    let rows = |plant: bool| {
        let pop = Pop {
            enter,
            ..Pop::new(1)
        };
        let start = Instant::now();
        let (mut w, root) = open_at([50.0, 50.0], pop, start, |phases| {
            plant_if(phases, plant, Planted::PutDropsMotion);
        });
        let first = w.row0_local(root).expect("written");
        let (at, _) = w.placed(root);
        w.scroll(10.0);
        // The same instant: the enter shows what it showed.
        w.frame_at(false, start);
        assert_eq!(w.placed(root).0.y, at.y - 10.0, "control: it followed");
        let followed = w.row0_local(root).expect("written");
        w.frame_at(true, start);
        let full = w.row0_local(root).expect("written");
        (first, followed, full)
    };
    let (first, followed, full) = rows(false);
    assert!(first.opacity < 1.0, "control: mid-enter");
    assert_eq!(followed.opacity, first.opacity, "faded as before");
    assert_eq!(followed.affine[..2], first.affine[..2], "scaled as before");
    let moved = first.affine[2][1] - followed.affine[2][1];
    assert!(
        (moved - 10.0).abs() < 1e-3,
        "moved with its anchor: {moved}"
    );
    assert_eq!(
        (full.affine, full.opacity),
        (followed.affine, followed.opacity)
    );
    #[cfg(feature = "mutants")]
    assert_eq!(rows(true).1.opacity, 1.0, "planted: drawn at rest");

    let pop = Pop {
        enter,
        exit: 100,
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let first = w.row0_local(root).expect("written");
    w.scroll(80.0);
    w.frame_at(false, start);
    assert_eq!(w.stats().owed, 1, "control: its anchor left");
    w.frame_at(true, start);
    let held = w.row0_local(root).expect("a FULL frame writes it");
    assert_eq!(
        (held.opacity, held.affine[0]),
        (first.opacity, first.affine[0])
    );
    w.send_at(&[], start);
    assert_eq!(w.stats().closing, 1, "control: it fades");
    w.frame_at(false, after(start, 5));
    let exit = w.row0_local(root).expect("written");
    assert!(
        exit.opacity < held.opacity,
        "from the pose held: {}",
        exit.opacity
    );
}

/// A pop-up re-declared mid-enter with other rules is placed afresh and
/// keeps its enter: the frame shows the pose it showed, at its new place.
#[test]
fn a_re_declare_mid_enter_keeps_the_enter() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    w.frame_at(false, after(start, 30));
    let drawn = w.row0_local(root).expect("written");
    let mut place = Place::new(Side::Below);
    place.gap = 2.0;
    w.set_pops(vec![Pop { place, ..pop }]);
    w.frame_at(false, after(start, 30));
    assert_eq!(w.only_root(), root, "control: the same root");
    let row = w.row0_local(root).expect("placed afresh");
    assert_eq!(row.opacity, drawn.opacity, "its enter goes on");
    let moved = row.affine[2][1] - drawn.affine[2][1];
    assert!((moved - 2.0).abs() < 1e-3, "at its new place: {moved}");
}

/// Covering the window ends an enter: a covered window asks for no
/// frame, and its uncovering draws the pop-up at rest. An unsampled
/// frame draws an enter at its end. A pop-up opened in a covered window
/// plays no enter.
#[test]
fn a_cover_or_an_unsampled_frame_ends_an_enter() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, _) = w.placed(root);
    assert!(w.phases.popups_want_frame(), "control: it moves");
    w.phases.set_occluded(true);
    assert!(!w.phases.popups_want_frame(), "ended at the cover");
    assert!(!w.phases.wants_frame(), "a covered window asks for nothing");
    w.phases.set_occluded(false);
    assert!(w.phases.wants_frame(), "its resting row is owed");
    w.frame_at(false, after(start, 10));
    let row = w.row0_local(root).expect("a plain frame writes it");
    assert_eq!((row.affine, row.opacity), (rest_at(at), 1.0), "at rest");
    assert!(!w.phases.wants_frame());
    w.frame_at(false, after(start, 11));
    assert!(w.row0_local(root).is_none(), "and nothing after");

    // Mid-exit: the uncovering draws it hidden, and it unmounts.
    let fades = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..pop
    };
    let (mut w, root) = open_at([50.0, 50.0], fades, start, |_| {});
    w.frame_at(false, after(start, 200));
    w.send_at(&press(Key::Character('a')), after(start, 200));
    w.frame_at(false, after(start, 230));
    let mid = w.row0_opacity(root).expect("written");
    assert!(mid > 0.0 && mid < 1.0, "control: mid-exit");
    w.phases.set_occluded(true);
    assert!(!w.phases.wants_frame(), "covered");
    w.phases.set_occluded(false);
    w.frame_at(false, after(start, 240));
    assert_eq!(w.row0_opacity(root), Some(0.0), "drawn hidden");
    assert!(!w.phases.wants_frame());
    w.phases.rehover(after(start, 241));
    assert!(!w.phases.nodes().contains(root));

    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    w.frame();
    let row = w.row0_local(root).expect("written");
    assert_eq!((row.affine, row.opacity), (rest_at(at), 1.0), "its end");
    assert!(!w.phases.wants_frame());

    let (w, root) = open_at([50.0, 50.0], pop, start, |phases| {
        phases.set_occluded(true);
    });
    let row = w.row0_local(root).expect("written");
    assert_eq!((row.affine, row.opacity), (rest_at(at), 1.0), "no enter");
    assert!(!w.phases.popups_want_frame());
}

/// A window covered again before the frame its uncovering owed asks for
/// none while covered, and owes the resting row again at the next
/// uncovering; the same after motion turned off in a shown window.
#[test]
fn a_window_covered_again_before_its_owed_frame_asks_for_none() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        ..Pop::new(1)
    };
    let start = Instant::now();
    for off in [false, true] {
        let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
        let (at, _) = w.placed(root);
        if off {
            w.phases.set_motion_mode(MotionMode::Off);
        } else {
            w.phases.set_occluded(true);
            w.phases.set_occluded(false);
        }
        assert!(
            w.phases.wants_frame(),
            "off {off}: control, its row is owed"
        );
        w.phases.set_occluded(true);
        assert!(
            !w.phases.wants_frame(),
            "off {off}: covered, it asks for none"
        );
        w.phases.set_occluded(false);
        assert!(w.phases.wants_frame(), "off {off}: owed again");
        w.frame_at(false, after(start, 10));
        let row = w.row0_local(root).expect("a plain frame writes it");
        assert_eq!(
            (row.affine, row.opacity),
            (rest_at(at), 1.0),
            "off {off}: at rest"
        );
        assert!(!w.phases.wants_frame());
    }
}

/// `n` frame periods of `period` milliseconds after `start`.
fn stepped(start: Instant, period: f64, n: u32) -> Instant {
    start + Duration::from_secs_f64(period * f64::from(n) / 1000.0)
}

/// Sampled frames every `period` milliseconds from frame `n` on, while
/// the window asks for one: the last row written to `root`'s placement
/// row, if any, and the frame count reached.
fn run_out(
    w: &mut Win,
    root: NodeId,
    start: Instant,
    period: f64,
    mut n: u32,
) -> (Option<RowLocal>, u32) {
    let mut last = None;
    while w.phases.wants_frame() {
        assert!(n < 200, "{period} ms: never ends");
        n += 1;
        w.frame_at(false, stepped(start, period, n));
        last = w.row0_local(root).or(last);
    }
    (last, n)
}

/// An enter or an exit stepped at any frame period ends on its exact end,
/// though an eased tail shows no change for frames before it: an enter's
/// last write is the bare resting row at opacity 1, a fading exit's is
/// opacity 0, and nothing is written after either.
#[test]
fn a_motion_ends_on_its_exact_end_at_any_frame_period() {
    for period in [8.333, 6.06] {
        for ms in [120, 150] {
            let pop = Pop {
                enter: motion(ms, 0.97, 4.0, true),
                exit: ms,
                dismiss: Dismiss::ANY_KEY,
                ..Pop::new(1)
            };
            let start = Instant::now();
            let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
            let (at, _) = w.placed(root);
            let (last, n) = run_out(&mut w, root, start, period, 0);
            let last = last.expect("written");
            assert_eq!(
                (last.affine, last.opacity),
                (rest_at(at), 1.0),
                "{period} ms, {ms} ms: the enter's end"
            );
            w.frame_at(false, stepped(start, period, n + 1));
            assert!(
                w.row0_local(root).is_none(),
                "{period} ms, {ms} ms: nothing after"
            );

            w.send_at(&press(Key::Character('a')), stepped(start, period, n + 1));
            assert_eq!(w.stats().closing, 1, "control: it fades");
            let (last, n) = run_out(&mut w, root, start, period, n + 1);
            assert_eq!(
                last.map(|row| row.opacity),
                Some(0.0),
                "{period} ms, {ms} ms: the exit's end"
            );
            w.frame_at(false, stepped(start, period, n + 1));
            assert!(
                w.row0_local(root).is_none(),
                "{period} ms, {ms} ms: nothing after"
            );
        }
    }
}

/// A curve that overshoots (past 1, and below 0 at its start) is held to
/// the motion's two ends: every row's opacity is in 0..=1 and its scale
/// between the enter's and 1, and it ends on the resting row.
#[test]
fn an_overshooting_curve_is_held_to_the_motions_ends() {
    let pop = Pop {
        enter: Motion {
            curve: Curve::CubicBezier([0.3, -0.5, 0.7, 1.5]),
            ..motion(120, 0.97, 4.0, true)
        },
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, _) = w.placed(root);
    let mut last = w.row0_local(root).expect("written");
    let mut n = 0;
    loop {
        let (scale, _) = moved(last, at);
        assert!(
            (0.0..=1.0).contains(&last.opacity),
            "frame {n}: opacity {}",
            last.opacity
        );
        assert!(
            (0.97 - 1e-5..=1.0 + 1e-5).contains(&scale),
            "frame {n}: scale {scale}"
        );
        if !w.phases.wants_frame() {
            break;
        }
        n += 1;
        assert!(n < 100, "never ends");
        w.frame_at(false, stepped(start, 8.333, n));
        last = w.row0_local(root).unwrap_or(last);
    }
    assert_eq!((last.affine, last.opacity), (rest_at(at), 1.0), "its end");
}

/// Turning motion off mid-enter ends it, its resting row owed to the next
/// frame (a plain one); mid-exit, the next frame draws it hidden and it
/// unmounts.
#[test]
fn motion_off_ends_an_enter_and_an_exit() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, _) = w.placed(root);
    w.frame_at(false, after(start, 20));
    let mid = w.row0_opacity(root).expect("written");
    assert!(mid < 1.0, "control: mid-enter");
    w.phases.set_motion_mode(MotionMode::Off);
    assert!(w.phases.wants_frame(), "its resting row is owed");
    w.frame_at(false, after(start, 21));
    let row = w.row0_local(root).expect("the owed row");
    assert_eq!((row.affine, row.opacity), (rest_at(at), 1.0), "at rest");
    assert!(!w.phases.wants_frame());

    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    w.frame_at(false, after(start, 200));
    w.send_at(&press(Key::Character('a')), after(start, 200));
    w.frame_at(false, after(start, 230));
    let mid = w.row0_opacity(root).expect("written");
    assert!(mid > 0.0 && mid < 1.0, "control: mid-exit");
    w.phases.set_motion_mode(MotionMode::Off);
    assert!(w.phases.wants_frame(), "its hidden row is owed");
    w.frame_at(false, after(start, 231));
    assert_eq!(w.row0_opacity(root), Some(0.0), "drawn hidden");
    assert!(!w.phases.wants_frame());
    w.phases.rehover(after(start, 232));
    assert!(!w.phases.nodes().contains(root));
}

/// A placement row stays a number where its anchor's middle is not one
/// (a rect that is not a number, which the placement clamps into the
/// window): it pivots on the panel's middle while it moves, and is the
/// bare row at rest.
#[test]
fn an_anchor_that_is_not_a_number_places_a_finite_row() {
    let pop = Pop {
        enter: motion(100, 0.97, 4.0, true),
        aim: Aim::Rect([f32::NAN, f32::NAN, 10.0, 10.0]),
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    let (at, _) = w.placed(root);
    assert!(
        at.x.is_finite() && at.y.is_finite(),
        "control: placed in the window"
    );
    let finite = |row: RowLocal| row.affine.iter().flatten().all(|v| v.is_finite());
    let row = w.row0_local(root).expect("written");
    assert!(finite(row), "mid-enter: {:?}", row.affine);
    let (last, _) = run_out(&mut w, root, start, 8.333, 0);
    let last = last.expect("written");
    assert_eq!((last.affine, last.opacity), (rest_at(at), 1.0), "at rest");
}

/// A motion is held to its limits: its length to [`Motion::MAX_MS`], its
/// scale to [`Motion::MIN_SCALE`]..=1 and its slide to
/// 0..=[`Motion::MAX_SLIDE`], a value that is not a number to none of
/// either; Calm keeps only its fade, Off nothing, and one that changes
/// nothing does not move.
#[test]
fn a_motion_is_held_to_its_limits() {
    let wild = Motion {
        ms: 1000,
        curve: Curve::Linear,
        scale: 0.5,
        slide: 10.0,
        fade: true,
    };
    let held = wild.under(MotionMode::Full);
    assert_eq!(
        (held.ms, held.scale, held.slide, held.fade),
        (Motion::MAX_MS, Motion::MIN_SCALE, Motion::MAX_SLIDE, true)
    );
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let held = Motion {
            scale: bad,
            slide: bad,
            ..wild
        }
        .under(MotionMode::Full);
        assert_eq!((held.scale, held.slide), (1.0, 0.0), "{bad}");
    }
    let held = Motion {
        scale: 1.5,
        slide: -1.0,
        ..wild
    }
    .under(MotionMode::Full);
    assert_eq!((held.scale, held.slide), (1.0, 0.0), "out of range");
    let calm = wild.under(MotionMode::Calm);
    assert_eq!(
        (calm.ms, calm.scale, calm.slide, calm.fade),
        (Motion::MAX_MS, 1.0, 0.0, true)
    );
    assert_eq!(wild.under(MotionMode::Off), Motion::NONE);
    assert!(!Motion { ms: 0, ..wild }.moves(), "no length");
    assert!(
        !Motion {
            ms: 50,
            ..Motion::NONE
        }
        .moves(),
        "nothing to change"
    );
}

/// An exit with no fade holds the drawn opacity while it moves, and its
/// end draws it hidden; it then unmounts.
#[test]
fn an_exit_with_no_fade_ends_hidden_and_unmounts() {
    let pop = Pop {
        exit_as: Some(motion(50, 0.97, 4.0, false)),
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    w.send_at(&press(Key::Character('a')), after(start, 1));
    assert_eq!(w.stats().closing, 1, "control: it plays");
    let mut rows = Vec::new();
    for ms in [10, 30, 50, 70] {
        w.frame_at(false, after(start, ms));
        rows.extend(w.row0_local(root));
    }
    let (last, moving) = rows.split_last().expect("written");
    assert_eq!(last.opacity, 0.0, "its end: hidden");
    assert!(!moving.is_empty(), "control: drawn while it moves");
    for row in moving {
        assert_eq!(row.opacity, 1.0, "opaque while it moves");
    }
    assert!(
        moving.iter().any(|row| row.affine[0][0] < 1.0),
        "control: it scales"
    );
    assert!(!w.phases.wants_frame());
    w.phases.rehover(after(start, 80));
    assert!(!w.phases.nodes().contains(root));
}

/// An exit that changes nothing plays nothing: the pop-up unmounts at its
/// close. Under Calm a fade exit still plays, and a scale and slide one
/// unmounts at its close.
#[test]
fn an_exit_that_changes_nothing_unmounts_at_its_close() {
    let still = Motion {
        ms: 50,
        ..Motion::NONE
    };
    let shrinks = motion(50, 0.97, 4.0, false);
    for (mode, exit, plays) in [
        (MotionMode::Full, still, false),
        (MotionMode::Full, shrinks, true),
        (MotionMode::Calm, shrinks, false),
        (MotionMode::Calm, Motion::fade(50), true),
    ] {
        let pop = Pop {
            exit_as: Some(exit),
            dismiss: Dismiss::ANY_KEY,
            ..Pop::new(1)
        };
        let start = Instant::now();
        let (mut w, root) = open_at([50.0, 50.0], pop, start, |phases| {
            phases.set_motion_mode(mode);
        });
        w.send_at(&press(Key::Character('a')), after(start, 1));
        let case = format!("{mode:?}, {exit:?}");
        assert_eq!(w.stats().closing, u8::from(plays), "{case}");
        assert_eq!(w.phases.nodes().contains(root), plays, "{case}");
    }
}

/// A placement that flips the side mid-enter draws the rest of the enter
/// about the new side's pivot.
#[test]
fn a_side_flip_mid_enter_moves_the_pivot() {
    let pop = Pop {
        enter: motion(100, 0.97, 0.0, false),
        panel: [100.0, 300.0],
        ..Pop::new(1)
    };
    let start = Instant::now();
    let (mut w, root) = open_at([50.0, 50.0], pop, start, |_| {});
    assert_eq!(w.placed(root).1, Side::Below, "control");
    // No room below there, room above.
    w.set_anchor(Some([50.0, 390.0]));
    w.frame_at(false, after(start, 20));
    let (at, side) = w.placed(root);
    assert_eq!(side, Side::Above, "control: flipped");
    let mid = w.phases.popup_placed(root).expect("placed").anchor_mid;
    let (scale, [dx, dy]) = moved(w.row0_local(root).expect("written"), at);
    let shrink = 1.0 - scale;
    assert!(shrink > 0.0, "control: mid-enter");
    let height = pop.panel[1];
    let got = [dx / shrink, dy / shrink];
    assert!(
        (got[0] - mid).abs() < 0.01 && (got[1] - height).abs() < 0.01,
        "pivot {got:?}, not [{mid}, {height}]"
    );
}

/// A fading pop-up gives up its input: the focus in it, with nothing to
/// go back to, is cleared; a press held on its panel is cancelled, and
/// its release fires nothing.
#[test]
fn a_fading_pop_up_gives_up_the_focus_and_the_press() {
    acts(|acts| acts.more = true);
    let pop = Pop {
        exit: 100,
        focus: Focus::Into,
        dismiss: Dismiss::ANY_KEY,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.settle();
    let root = w.only_root();
    assert_eq!(w.focused(), Some(w.panel(root)), "control: into it");
    let at = in_panel(&w, root);
    w.send(&[down(at.x, at.y)]);
    w.take();
    w.send(&press(Key::Character('a')));
    let log = w.take();
    assert!(log.contains(&"panel cancel".to_owned()), "{log:?}");
    assert!(w.phases.nodes().contains(root), "fading");
    assert_eq!(w.focused(), None, "nothing outside takes it");
    w.send(&[up(at.x, at.y)]);
    let log = w.take();
    assert!(!log.contains(&"panel up".to_owned()), "no release: {log:?}");

    // Let go by its owner: given up at the re-test after the sweep.
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.settle();
    let root = w.only_root();
    assert_eq!(w.focused(), Some(w.panel(root)));
    let at = in_panel(&w, root);
    w.send(&[down(at.x, at.y)]);
    w.take();
    let start = Instant::now();
    w.set_pops(vec![]);
    w.frame_at(false, start);
    w.phases.rehover(start);
    assert!(w.phases.nodes().contains(root), "fading");
    assert_eq!(w.focused(), None, "given up");
    let log = w.take();
    assert!(log.contains(&"panel cancel".to_owned()), "{log:?}");
    w.send(&[up(at.x, at.y)]);
    let log = w.take();
    assert!(!log.contains(&"panel up".to_owned()), "no release: {log:?}");

    // Closed by its own panel's down, delivered after that input: a key
    // next in the same batch finds the focus gone.
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.settle();
    let root = w.only_root();
    assert_eq!(w.focused(), Some(w.panel(root)));
    acts(|acts| acts.choose = Some(Reason::Chosen));
    let at = in_panel(&w, root);
    let [key_down, key_up] = press(Key::Character('b'));
    w.take();
    w.send(&[down(at.x, at.y), key_down, key_up]);
    assert_eq!(w.stats().closing, 1, "control: it fades");
    let log = w.take();
    assert!(log.contains(&"panel chose true".to_owned()), "{log:?}");
    assert!(!log.contains(&"panel key".to_owned()), "{log:?}");
    assert_eq!(w.focused(), None);
}

/// A press outside a fading pop-up that focuses a field there keeps it:
/// the pop-up's focus, with nothing to go back to, goes to none only if
/// it is still in the pop-up when the asks are taken.
#[test]
fn a_press_outside_on_a_field_keeps_its_focus_while_a_pop_up_fades() {
    let pop = Pop {
        focus: Focus::Into,
        dismiss: Dismiss::OUTSIDE_PRESS,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(1)
    };
    for exit in [0, 100] {
        let mut w = Win::new(Some([20.0, 20.0]), vec![Pop { exit, ..pop }]);
        w.settle();
        let root = w.only_root();
        assert_eq!(w.focused(), Some(w.panel(root)), "control: into it");
        w.send(&click(ON_ANCHOR));
        assert_eq!(
            w.stats().closing,
            u8::from(exit > 0),
            "control: exit {exit}"
        );
        assert_eq!(w.focused(), Some(w.anchor()), "exit {exit}: the field");
    }
}

/// A focus an ask left in a fading pop-up (one that moved nothing) goes
/// to none before the key that closed it is routed: a Tab then moves in
/// the page, never into the fading content.
#[test]
fn a_tab_that_closes_a_pop_up_moves_in_the_page() {
    let pop = Pop {
        exit: 100,
        focus: Focus::Into,
        dismiss: Dismiss::ANY_KEY,
        aim: Aim::Window(Edge::Center),
        second: true,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.settle();
    let root = w.only_root();
    assert_eq!(w.focused(), Some(w.panel(root)), "control: into it");
    // Its close's handler asks for a node that takes no focus (the
    // window's root): an ask that waits and moves nothing.
    let page = w.phases.root();
    acts(|acts| acts.asks = Some(page));
    w.send(&press(Key::Named(NamedKey::Tab)));
    assert_eq!(w.stats().closing, 1, "control: it fades");
    assert_eq!(w.focused(), Some(w.anchor()), "the page's first stop");
}

/// A node of a fading pop-up handed the capture of a press begun outside
/// it (the press goes with it) hears `Cancel` and lets the pointer go:
/// the release fires nothing.
#[test]
fn a_captor_in_a_fading_pop_up_hears_cancel() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let panel = w.panel(w.only_root());
    acts(|acts| {
        acts.more = true;
        acts.capture = true;
        acts.pass = Some(panel);
    });
    let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
    w.send(&[mv(x, y), down(x, y)]);
    w.send(&[mv(x + 1.0, y)]);
    assert!(
        w.take().contains(&"anchor passed true".to_owned()),
        "control: the panel holds it"
    );
    w.send(&press(Key::Character('a')));
    assert_eq!(w.stats().closing, 1, "control: it fades");
    let log = w.take();
    assert!(log.contains(&"panel cancel".to_owned()), "{log:?}");
    w.send(&[mv(x + 2.0, y), up(x + 2.0, y)]);
    let log = w.take();
    assert!(
        !log.contains(&"panel move".to_owned()) && !log.contains(&"panel up".to_owned()),
        "let go: {log:?}"
    );
}

/// A fading pop-up takes no focus: a lease's ask into it is refused, and
/// a close's restore passes over a return target in it for its anchor.
#[test]
fn a_fading_pop_up_takes_no_focus() {
    let menu = Pop {
        exit: 100,
        focus: Focus::Into,
        ..Pop::new(1)
    };
    let next = Pop {
        focus: Focus::Into,
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![menu]);
    w.settle();
    let menu_root = w.root_of(1);
    let item = w.panel(menu_root);
    w.set_pops(vec![menu, next]);
    w.settle();
    assert_eq!(
        w.focused(),
        Some(w.panel(w.root_of(2))),
        "its return: the item"
    );
    let start = Instant::now();
    w.set_pops(vec![next]);
    w.frame_at(false, start);
    w.phases.rehover(start);
    assert_eq!(w.stats().closing, 1, "the menu fades");
    w.phases.lease().focus(Some(item));
    w.send_at(&[], start);
    assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "refused");
    w.set_pops(vec![]);
    w.frame_at(false, after(start, 10));
    w.phases.rehover(after(start, 10));
    assert!(w.phases.nodes().contains(menu_root), "still fading");
    assert_eq!(w.focused(), Some(anchor), "past the item, to the anchor");
}

/// The page under the pointer hears `Enter` at the re-test after the
/// closing dispatch's frame, while the pop-up over it still fades.
#[test]
fn the_page_under_a_fading_pop_up_is_hovered_again() {
    let under = Pop {
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    // It does not hear its close: nothing else changes in the frame.
    let over = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        hears: false,
        ..under
    };
    let over = Pop { key: 1, ..over };
    let mut w = Win::new(Some([20.0, 20.0]), vec![under, over]);
    assert_eq!(w.keys(), [2, 1], "the closing one on top");
    let start = Instant::now();
    w.send_at(&[mv(500.0, 400.0)], start);
    // A re-test now, so the next sees only what the close changed.
    w.phases.rehover(start);
    assert_eq!(lines(&w.take(), "panel"), ["panel enter"]);
    w.send_at(&press(Key::Character('a')), start);
    w.frame_at(false, start);
    w.phases.rehover(start);
    assert_eq!(
        lines(&w.take(), "panel"),
        ["panel leave", "panel enter"],
        "the one under it now"
    );
    assert_eq!(w.stats().closing, 1);

    // Over the page alone, so nothing else open moves in the frame: the
    // page's node under the pointer.
    let cover = Pop {
        aim: Aim::Window(Edge::Center),
        panel: [1000.0, 800.0],
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        hears: false,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![cover]);
    w.send_at(&[mv(ON_ANCHOR.x, ON_ANCHOR.y)], start);
    w.phases.rehover(start);
    assert_eq!(lines(&w.take(), "panel"), ["panel enter"], "control");
    w.send_at(&press(Key::Character('a')), start);
    w.frame_at(false, start);
    w.phases.rehover(start);
    assert_eq!(lines(&w.take(), "anchor"), ["anchor enter"]);
    assert_eq!(w.stats().closing, 1);
}

/// A pop-up let go while it fades opens afresh beside it when named
/// again (a tooltip hidden and shown); reopened past the table's size
/// within one fade, the oldest fades make room.
#[test]
fn a_pop_up_named_again_while_it_fades_opens_afresh() {
    let tip = Pop {
        tier: Tier::Tooltip,
        exit: 200,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![tip]);
    let old = w.only_root();
    let start = Instant::now();
    w.set_pops(vec![]);
    w.frame_at(false, start);
    assert_eq!((w.stats().open, w.stats().closing), (0, 1));
    w.set_pops(vec![tip]);
    w.frame_at(false, after(start, 1));
    let roots = w.popup_roots();
    assert_eq!(roots.len(), 2, "a new root beside the fading one");
    assert!(roots.contains(&old));
    assert_eq!((w.stats().open, w.stats().closing), (1, 1));
    for ms in 2..22 {
        w.set_pops(vec![]);
        w.frame_at(false, after(start, ms));
        w.set_pops(vec![tip]);
        w.frame_at(false, after(start, ms));
        assert_eq!(w.stats().open, 1, "reopen {ms}");
    }
    assert_eq!(w.stats().refused, 0);
    assert!(w.popup_roots().len() <= MAX_POPUPS);

    // A closing one its owner still names is never taken: it would open
    // again.
    let closer = Pop {
        exit: 200,
        dismiss: Dismiss::ANY_KEY,
        hears: false,
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![closer, tip]);
    let start = Instant::now();
    w.send_at(&press(Key::Character('a')), start);
    assert_eq!((w.stats().open, w.stats().closing), (1, 1));
    for ms in 1..22 {
        w.set_pops(vec![closer]);
        w.frame_at(false, after(start, ms));
        w.set_pops(vec![closer, tip]);
        w.frame_at(false, after(start, ms));
        assert_eq!(w.stats().open, 1, "the tip only: {ms}");
    }
    assert_eq!(w.stats().refused, 0);
}

/// A pop-up whose owner still names it after its close stays closed: it
/// fades, then is latched, and opens only once a Build skipped it.
#[test]
fn a_closed_pop_up_still_named_stays_latched_after_its_fade() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        hears: false,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let start = Instant::now();
    w.send_at(&press(Key::Character('a')), start);
    w.tick();
    w.frame_at(false, start);
    w.frame_at(false, after(start, 100));
    w.phases.rehover(after(start, 100));
    assert_eq!(w.stats().latched, 1, "latched at its end");
    w.take();
    w.tick();
    w.frame();
    assert_eq!(w.take(), ["latched 1"]);
    assert!(w.popup_roots().is_empty(), "still closed");
}

/// The pop-ups declared in a fading pop-up's content fade with it, swept
/// or dismissed, and its content declares none while it fades.
#[test]
fn a_fading_pop_up_takes_its_submenu_and_declares_none() {
    let menu = Pop {
        exit: 100,
        sub: Some(Tier::Float),
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu]);
    assert_eq!(w.stats().open, 2, "the menu and its submenu");
    w.set_pops(vec![]);
    w.frame_at(false, Instant::now());
    assert_eq!(
        (w.stats().open, w.stats().closing),
        (0, 2),
        "swept: both fade"
    );
    // Its panel rebuilt names its submenu, whose entry exits: no new one.
    w.tick();
    w.frame_at(false, Instant::now());
    assert_eq!(
        (w.stats().open, w.stats().closing),
        (0, 2),
        "the fading content opens none"
    );

    let mut w = Win::new(Some([20.0, 20.0]), vec![menu]);
    assert_eq!(w.keys(), [1, 101]);
    let start = Instant::now();
    w.take();
    w.send_at(&press(Key::Character('a')), start);
    assert_eq!(
        lines(&w.take(), "dismiss"),
        ["dismiss 1 Key", "dismiss 101 Key"],
        "the submenu closes with its menu, for its reason"
    );
    assert_eq!((w.stats().open, w.stats().closing), (0, 2), "both fade");
    w.tick();
    w.frame_at(false, start);
    assert!(
        w.take().contains(&"latched 101".to_owned()),
        "declares none"
    );
    assert_eq!((w.stats().open, w.stats().closing), (0, 2));
    w.frame_at(false, after(start, 100));
    w.phases.rehover(after(start, 100));
    assert!(w.popup_roots().is_empty());
}

/// A rect moved on the same node (a cell's editor, a caret's list) keeps
/// the side its pop-up took while it fits there, and flips back once it
/// does not; an `ANCHOR_MOVE` tooltip re-declared so stays open.
#[test]
fn a_rect_moved_on_its_node_keeps_the_side_while_it_fits() {
    let at = |y: f32| Pop {
        aim: Aim::Point([10.0, y]),
        panel: [100.0, 400.0],
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 290.0]), vec![at(15.0)]);
    let root = w.only_root();
    let [x, top, _, _] = anchor_rect([20.0, 290.0]);
    // 405: 395 points below, too few; 405 above.
    assert_eq!(
        w.placed(root),
        (Point::new(x + 10.0, top + 15.0 - 400.0), Side::Above)
    );
    w.set_pops(vec![at(10.0)]);
    w.frame();
    assert_eq!(w.only_root(), root);
    // 400: room on both sides; afresh it would open below.
    assert_eq!(
        w.placed(root),
        (Point::new(x + 10.0, top + 10.0 - 400.0), Side::Above),
        "kept above"
    );
    w.set_pops(vec![at(5.0)]);
    w.frame();
    assert_eq!(
        w.placed(root),
        (Point::new(x + 10.0, top + 5.0), Side::Below),
        "no room above"
    );

    let tip = |x: f32| Pop {
        tier: Tier::Tooltip,
        dismiss: Dismiss::ANCHOR_MOVE,
        aim: Aim::Point([x, 10.0]),
        ..Pop::new(2)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![tip(5.0)]);
    let root = w.only_root();
    let (was, _) = w.placed(root);
    w.take();
    w.set_pops(vec![tip(12.0)]);
    w.frame();
    w.send(&[]);
    assert!(lines(&w.take(), "dismiss").is_empty(), "not an anchor move");
    assert_eq!(w.placed(root).0, Point::new(was.x + 7.0, was.y));
}

/// A menu holding the focus swapped for a sheet in one Build hands its
/// return target to the sheet, with an exit and without: it is still
/// mounted as the sheet opens.
#[test]
fn a_menu_swapped_for_a_sheet_hands_on_its_return_target() {
    for exit in [0, 100] {
        let menu = Pop {
            focus: Focus::Into,
            exit,
            ..Pop::new(1)
        };
        let sheet = Pop {
            modal: true,
            focus: Focus::Into,
            aim: Aim::Window(Edge::Center),
            ..Pop::new(2)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let anchor = w.anchor();
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w.set_pops(vec![menu]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(1))), "exit {exit}");
        w.set_pops(vec![sheet]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "exit {exit}");
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), Some(anchor), "exit {exit}: given back");
    }
}

/// A pop-up that keeps the focus out gives none back at its close when
/// nothing is focused; one that took it gives it back from nowhere, the one
/// with no stop, whose root took it, too.
#[test]
fn a_pop_up_that_took_no_focus_gives_none_back() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    w.set_pops(vec![Pop::new(1)]);
    w.settle();
    assert_eq!(w.focused(), None, "it keeps the focus out");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), None, "the anchor gets none");
    for (key, plain) in [(2, false), (3, true)] {
        acts(|acts| acts.plain = plain);
        w.set_pops(vec![Pop {
            focus: Focus::Into,
            ..Pop::new(key)
        }]);
        w.settle();
        assert!(w.focused().is_some(), "{key}: it took the focus");
        w.phases.lease().focus(None);
        w.send(&[]);
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), Some(w.anchor()), "{key}: given back");
    }
}

/// A restore waiting for a node of the pop-up now closing (an inner
/// close's ask) is stale: this close's own restore replaces it.
#[test]
fn a_close_replaces_a_restore_into_itself() {
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    }]);
    w.settle();
    let item = w.panel(w.only_root());
    assert_eq!(w.focused(), Some(item));
    w.phases.ask_restore(item, false);
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(anchor));
}

/// A closing pop-up its owner lets go during its fade keeps the fade: it
/// ends on time, and its entry goes.
#[test]
fn a_closing_pop_up_let_go_keeps_its_fade() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        hears: false,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let root = w.only_root();
    let start = Instant::now();
    w.send_at(&press(Key::Character('a')), start);
    w.frame_at(false, start);
    w.frame_at(false, after(start, 60));
    w.set_pops(vec![]);
    w.frame_at(false, after(start, 100));
    assert_eq!(w.row0_opacity(root), Some(0.0), "ended on time");
    w.phases.rehover(after(start, 100));
    assert!(w.popup_roots().is_empty());
    assert_eq!((w.stats().latched, w.stats().closing), (0, 0), "let go");
}

/// A wheel sequence latched in a pop-up's panel ends with its close: the
/// rest of it reaches nothing.
#[test]
fn a_wheel_latched_in_a_fading_pop_up_goes_nowhere() {
    acts(|acts| acts.more = true);
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANY_KEY,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let at = in_panel(&w, w.only_root());
    w.send(&[mv(at.x, at.y), wheel(WheelPhase::Began)]);
    w.send(&[wheel(WheelPhase::Changed)]);
    assert_eq!(
        lines(&w.take(), "panel wheel"),
        ["panel wheel Began", "panel wheel Changed"],
        "control: the panel takes it"
    );
    w.send(&press(Key::Character('a')));
    assert_eq!(w.stats().closing, 1);
    assert_eq!(
        lines(&w.take(), "panel wheel"),
        ["panel wheel Cancelled"],
        "its sequence ends"
    );
    w.send(&[wheel(WheelPhase::Momentum)]);
    assert!(lines(&w.take(), "panel wheel").is_empty(), "dropped");
}

/// A pop-up with an exit owed a dismissal in a frame (its anchor
/// scrolled away) stays drawn until its fade starts, a FULL frame
/// included, then fades where it was.
#[test]
fn an_owed_pop_up_with_an_exit_stays_drawn_until_its_fade() {
    let pop = Pop {
        exit: 100,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([50.0, 50.0]), vec![pop]);
    let root = w.only_root();
    w.scroll(80.0);
    w.frame();
    assert_eq!(w.stats().owed, 1);
    assert_eq!(w.row0_opacity(root), None, "not hidden");
    w.frame_with(true);
    assert_eq!(w.row0_opacity(root), Some(1.0), "a FULL frame: whole");
    w.send(&[]);
    assert_eq!(w.stats().closing, 1, "fading");
}

/// A pop-up opened from a key gives its first focus as a key's move, so the
/// scrolls around it show it (F-925); opened after a press, as a program's,
/// which moves nothing.
#[test]
fn a_pop_up_opened_from_a_key_gives_its_focus_as_a_key_move() {
    acts(|acts| acts.gains = true);
    let pop = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    w.send(&press(Key::Named(NamedKey::ArrowDown)));
    w.set_pops(vec![pop]);
    w.settle();
    let gained = |w: &Win| -> Vec<String> {
        w.take()
            .into_iter()
            .filter(|l| l.contains("gained"))
            .collect()
    };
    assert_eq!(gained(&w), ["panel gained Keyboard"]);
    w.set_pops(vec![]);
    w.settle();
    w.send(&click(Point::new(900.0, 700.0)));
    w.take();
    w.set_pops(vec![pop]);
    w.settle();
    assert_eq!(gained(&w), ["panel gained Program"]);
}

/// The room a pop-up may use ([`Lease::popup_room`]) is the rectangle its
/// placement keeps a panel in, at the viewport now: a panel with room to
/// spare opens where its rules put it, and once a resize leaves it too
/// little it is shifted to the room's right edge. The room follows the
/// resize at once, before the resize's frame.
#[test]
fn popup_room_is_the_placements_bounds() {
    // The anchor spans 460..500 across the window, 120..140 down; the
    // panel, 100 wide, opens below it from its left edge.
    let mut w = Win::new(Some([360.0, 20.0]), vec![Pop::new(1)]);
    let panel = w.only_root();
    let room = w.phases.lease().popup_room();
    assert_eq!(room, Rect::from_xywh(0.0, 0.0, 1000.0, 800.0));
    assert_eq!(
        w.placed(panel),
        (Point::new(460.0, 140.0), Side::Below),
        "room to spare"
    );

    w.phases.set_viewport(520, 800, 1.0);
    let room = w.phases.lease().popup_room();
    assert_eq!(
        room,
        Rect::from_xywh(0.0, 0.0, 520.0, 800.0),
        "at once, before the frame"
    );
    w.frame();
    let (at, side) = w.placed(panel);
    assert_eq!(side, Side::Below);
    assert_eq!(at.x + 100.0, room.right(), "shifted to the room's edge");
}

/// A call after the modal pop-ups ([`Lease::hear_after_modal`]) asks for
/// no frame and no wake while a sheet is up, comes once after the last of
/// two nested sheets closes (not after the first), and comes at the next
/// dispatch when none is open.
#[test]
fn a_call_after_the_modals_waits_for_the_last_close() {
    let outer = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        inner: Some(Tier::Modal),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![outer]);
    w.send(&[]);
    w.settle();
    assert_eq!(w.stats().open, 2, "a sheet, and a sheet in it");
    let anchor = w.anchor();
    w.take();
    assert!(!w.phases.wants_frame(), "control: the window idles");

    assert!(w.phases.lease().hear_after_modal(anchor));
    assert!(!w.phases.wants_frame(), "no frame while a sheet is up");
    assert_eq!(w.phases.next_deadline(), None, "and no wake");
    w.send(&[]);
    assert!(lines(&w.take(), "anchor deadline").is_empty());

    w.set_pops(vec![Pop {
        inner: None,
        ..outer
    }]);
    w.settle();
    assert_eq!(w.stats().open, 1, "the inner sheet closed");
    // Its rows are taken off the drawing side.
    w.frame();
    assert!(!w.phases.wants_frame(), "the outer one is still up");
    w.send(&[]);
    assert!(
        lines(&w.take(), "anchor deadline").is_empty(),
        "not after the first close"
    );

    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.stats().open, 0);
    assert!(w.phases.wants_frame(), "the last close owes the call");
    w.send(&[]);
    assert_eq!(lines(&w.take(), "anchor deadline"), ["anchor deadline"]);
    w.frame();
    assert!(!w.phases.wants_frame());
    w.send(&[]);
    assert!(lines(&w.take(), "anchor deadline").is_empty(), "once");

    assert!(
        !w.phases.lease().hear_after_modal(anchor),
        "none open: act now"
    );
    assert!(!w.phases.wants_frame(), "nothing kept");
    w.send(&[]);
    assert!(lines(&w.take(), "anchor deadline").is_empty());
}

/// F-994: a node that waits for the modals and asks for the next dispatch
/// too keeps one call, the sooner, whichever ask came first: it comes at
/// the next dispatch with the sheet still up, and not again after the
/// sheet goes.
#[test]
fn a_call_asked_both_ways_comes_once_at_the_sooner() {
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(1)
    };
    for next_first in [false, true] {
        let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
        w.send(&[]);
        w.settle();
        let anchor = w.anchor();
        w.take();
        let ask_next = |w: &mut Win| {
            acts(|acts| acts.hears_next = true);
            w.phases
                .lease()
                .dirty(anchor, LaneBits::from_bits(1 << BUILD));
            w.frame();
            acts(|acts| acts.hears_next = false);
        };
        if next_first {
            ask_next(&mut w);
        }
        assert!(
            w.phases.lease().hear_after_modal(anchor),
            "next first {next_first}: the sheet is up"
        );
        if !next_first {
            ask_next(&mut w);
        }
        w.send(&[]);
        assert_eq!(
            lines(&w.take(), "anchor deadline"),
            ["anchor deadline"],
            "next first {next_first}: at the next dispatch"
        );
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.stats().open, 0, "control: it closed");
        w.send(&[]);
        w.send(&[]);
        assert!(
            lines(&w.take(), "anchor deadline").is_empty(),
            "next first {next_first}: once"
        );
    }
}

/// F-994: a sheet closed by its answer ([`Lease::answer_modal`]), as an
/// alert's button closes it, owes the call after the modals: it comes
/// once, after the sheet's root went.
#[test]
fn a_call_after_the_modals_comes_after_an_answered_sheet() {
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
    w.send(&[]);
    w.settle();
    let anchor = w.anchor();
    let in_sheet = w.panel(w.only_root());
    w.take();
    assert!(w.phases.lease().hear_after_modal(anchor));
    w.send(&[]);
    assert!(
        lines(&w.take(), "anchor deadline").is_empty(),
        "control: not while it is up"
    );
    assert!(
        w.phases.lease().answer_modal(in_sheet, Reason::Chosen),
        "control: answered"
    );
    let mut heard = Vec::new();
    for _ in 0..3 {
        w.send(&[]);
        w.settle();
        heard.extend(lines(&w.take(), "anchor deadline"));
    }
    assert_eq!(w.stats().open, 0, "it closed");
    assert_eq!(heard, ["anchor deadline"], "once");
}

/// F-994: a sheet closed with no fade whose owner still names it (latched,
/// its root gone) is no modal pop-up: the call after the modals comes, and
/// a new ask is told to act now.
#[test]
fn a_call_after_the_modals_comes_while_a_closed_sheet_stays_named() {
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        hears: false,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
    w.send(&[]);
    w.settle();
    let anchor = w.anchor();
    let in_sheet = w.panel(w.only_root());
    w.take();
    assert!(w.phases.lease().hear_after_modal(anchor));
    assert!(
        w.phases.lease().answer_modal(in_sheet, Reason::Chosen),
        "control: answered"
    );
    let mut heard = Vec::new();
    for _ in 0..3 {
        w.send(&[]);
        w.settle();
        heard.extend(lines(&w.take(), "anchor deadline"));
    }
    assert_eq!(w.stats().latched, 1, "control: still named, latched");
    assert!(w.popup_roots().is_empty(), "control: its root went");
    assert_eq!(heard, ["anchor deadline"], "once");
    assert!(
        !w.phases.lease().hear_after_modal(anchor),
        "a latched sheet is none: act now"
    );
}

/// F-994: a capture held in a pop-up whose exit the re-test after a frame
/// retires (its owner's Build stopped naming it) ends there, and the hover
/// it gives back reads as the re-test's, not the pointer's own move
/// ([`EventCx::hover_by_move`]).
#[test]
fn a_capture_a_retired_exit_ends_gives_hover_by_re_test() {
    let pop = Pop {
        exit: 100,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    let panel = w.panel(w.only_root());
    acts(|acts| {
        acts.more = true;
        acts.capture = true;
        acts.pass = Some(panel);
        acts.by_move = true;
    });
    let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
    w.send(&[mv(x, y), down(x, y)]);
    w.send(&[mv(x + 1.0, y)]);
    assert!(
        w.take().contains(&"anchor passed true".to_owned()),
        "control: the panel holds it"
    );
    // Off the anchor, which the frozen hover chain still holds.
    w.send(&[mv(x + 1.0, y + 300.0)]);
    w.take();
    let start = Instant::now();
    w.set_pops(vec![]);
    w.frame_at(false, start);
    assert_eq!(w.stats().closing, 1, "control: it fades");
    w.take();
    w.phases.rehover(start);
    let log = w.take();
    assert!(log.contains(&"panel cancel".to_owned()), "retired: {log:?}");
    assert!(
        log.contains(&"anchor leave by re-test".to_owned()),
        "{log:?}"
    );
    assert!(!log.iter().any(|line| line.ends_with("by move")), "{log:?}");
}

/// F-994: a dismissal a frame owes (its anchor moved) is heard at the
/// next dispatch, before its input. A capture held in that pop-up ends
/// there, and the hover it gives back reads as the re-test's, not as the
/// pointer's own move ([`EventCx::hover_by_move`]).
#[test]
fn a_capture_an_owed_dismissal_ends_gives_hover_by_re_test() {
    let pop = Pop {
        exit: 100,
        dismiss: Dismiss::ANCHOR_MOVE,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
    w.tick();
    w.frame();
    let panel = w.panel(w.only_root());
    acts(|acts| {
        acts.more = true;
        acts.capture = true;
        acts.pass = Some(panel);
        acts.by_move = true;
    });
    let (x, y) = (ON_ANCHOR.x, ON_ANCHOR.y);
    w.send(&[mv(x, y), down(x, y)]);
    w.send(&[mv(x + 1.0, y)]);
    assert!(
        w.take().contains(&"anchor passed true".to_owned()),
        "control: the panel holds it"
    );
    // Off the anchor, which the frozen hover chain still holds.
    w.send(&[mv(x + 1.0, y + 300.0)]);
    w.scroll(4.0);
    w.settle();
    assert_eq!(w.stats().owed, 1, "control: owed by the frame");
    w.take();
    w.send(&[]);
    let log = w.take();
    assert_eq!(w.stats().closing, 1, "control: it fades");
    assert!(log.contains(&"panel cancel".to_owned()), "{log:?}");
    assert!(
        log.contains(&"anchor leave by re-test".to_owned()),
        "{log:?}"
    );
    assert!(!log.iter().any(|line| line.ends_with("by move")), "{log:?}");
}

/// A sheet fading out is still up for a call after the modals: its root
/// is still mounted, and the call waits for it to go.
#[test]
fn a_call_after_the_modals_waits_for_a_fading_sheet() {
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        exit: 100,
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
    w.send(&[]);
    w.settle();
    let anchor = w.anchor();
    let start = Instant::now();
    w.set_pops(vec![]);
    w.frame_at(false, start);
    assert_eq!(w.stats().closing, 1, "control: it fades");
    w.take();
    assert!(
        w.phases.lease().hear_after_modal(anchor),
        "a fading sheet is up"
    );
    w.send_at(&[], start);
    assert!(
        lines(&w.take(), "anchor deadline").is_empty(),
        "not while it fades"
    );
    w.frame_at(false, after(start, 60));
    w.frame_at(false, after(start, 160));
    w.phases.rehover(after(start, 160));
    assert_eq!(w.stats(), PopupStats::default(), "its root went");
    assert!(w.phases.wants_frame(), "its going owes the call");
    w.send_at(&[], after(start, 170));
    assert_eq!(lines(&w.take(), "anchor deadline"), ["anchor deadline"]);
}

/// How a pop-up that holds the focus closes, with no fade to see.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Unseen {
    /// Its owner stops declaring it, in a Build.
    ByState,
    /// A key dismisses it.
    ByKey,
    /// A press outside, on an empty place.
    ByPress,
    /// The window loses the keys.
    ByBlur,
    /// By a key, with a fade declared and motion off.
    MotionOff,
    /// The same in a covered window.
    Covered,
    /// By its state, with a fade that a cover ends before any dispatch.
    CoveredInFrame,
}

/// The node with the focus in a pop-up hears that it lost it before the
/// pop-up unmounts, and before the node it goes back to hears that it has
/// it, however the pop-up closes and with no fade as with one; the root's
/// own dismissal comes before both.
#[test]
fn a_close_without_a_fade_tells_the_node_that_has_the_focus() {
    use Unseen::{ByBlur, ByKey, ByPress, ByState, Covered, CoveredInFrame, MotionOff};
    for how in [
        ByState,
        ByKey,
        ByPress,
        ByBlur,
        MotionOff,
        Covered,
        CoveredInFrame,
    ] {
        let fades = matches!(how, MotionOff | Covered | CoveredInFrame);
        let pop = Pop {
            focus: Focus::Into,
            dismiss: Dismiss::ANY_KEY
                .with(Dismiss::OUTSIDE_PRESS)
                .with(Dismiss::DEACTIVATE),
            exit: if fades { 100 } else { 0 },
            ..Pop::new(1)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let anchor = w.anchor();
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w.set_pops(vec![pop]);
        w.settle();
        let root = w.only_root();
        assert_eq!(w.focused(), Some(w.panel(root)), "{how:?}: control");
        acts(|acts| (acts.gains, acts.loses) = (true, true));
        w.take();
        match how {
            ByState => {
                w.set_pops(vec![]);
                w.settle();
            }
            ByKey => w.send(&press(Key::Character('a'))),
            ByPress => w.send(&click(Point::new(900.0, 700.0))),
            ByBlur => w.send(&[blur(BlurCause::Elsewhere)]),
            MotionOff => {
                w.phases.set_motion_mode(MotionMode::Off);
                w.send(&press(Key::Character('a')));
            }
            Covered => {
                w.phases.set_occluded(true);
                w.send(&press(Key::Character('a')));
            }
            CoveredInFrame => {
                w.set_pops(vec![]);
                w.frame_at(false, Instant::now());
                assert_eq!(w.stats().closing, 1, "control: it fades");
                assert!(w.phases.wants_frame(), "control: and is not over");
                w.phases.set_occluded(true);
                w.send(&[]);
            }
        }
        let log = w.take();
        acts(|acts| *acts = Acts::NONE);
        let told: Vec<&str> = (log.iter())
            .map(String::as_str)
            .filter(|line| {
                line.starts_with("dismiss") || line.ends_with("lost") || line.contains("gained")
            })
            .collect();
        let by_state = matches!(how, ByState | CoveredInFrame);
        assert_eq!(told.len(), if by_state { 2 } else { 3 }, "{how:?}: {log:?}");
        assert_eq!(
            told[0].starts_with("dismiss"),
            !by_state,
            "{how:?}: {log:?}"
        );
        assert_eq!(
            told[told.len() - 2..],
            ["panel lost", "anchor gained Program"],
            "{how:?}"
        );
        assert_eq!(w.focused(), Some(anchor), "{how:?}");
        assert!(!w.phases.nodes().contains(root), "{how:?}: unmounted");
        let stats = w.stats();
        assert_eq!(
            (stats.open, stats.owed, stats.closing),
            (0, 0, 0),
            "{how:?}"
        );
    }
}

/// A pop-up its owner's Build closed with no fade is not seen in that
/// frame: its row hides it, and a FULL frame before the re-test hides it
/// too. It unmounts at the re-test, or at a press that comes first, which
/// reaches the page. One frame more takes its rows off the screen, and then
/// the window is idle.
#[test]
fn a_close_without_a_fade_is_hidden_in_its_frame() {
    for (full, pressed) in [(false, false), (true, false), (false, true)] {
        let pop = Pop {
            panel: [300.0, 300.0],
            aim: Aim::Window(Edge::TopLeft),
            ..Pop::new(1)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
        w.settle();
        let root = w.only_root();
        assert!(!w.frame(), "control: at rest");
        w.set_pops(vec![]);
        assert!(w.frame(), "the frame that closes it is shown");
        assert_eq!(w.row0_opacity(root), Some(0.0), "hidden in it");
        assert_eq!(w.stats().open, 0);
        if full {
            w.frame_with(true);
            assert_eq!(w.row0_opacity(root), Some(0.0), "and in a FULL one");
        }
        assert!(w.phases.nodes().contains(root), "control: until then");
        w.take();
        if pressed {
            w.send(&click(ON_ANCHOR));
            let log = w.take();
            assert!(log.contains(&"anchor down".to_owned()), "{log:?}");
            assert!(lines(&log, "panel").is_empty(), "{log:?}");
        } else {
            w.phases.rehover(Instant::now());
        }
        assert!(!w.phases.nodes().contains(root), "unmounted");
        assert!(w.phases.wants_frame(), "its rows are taken off the screen");
        w.settle();
        assert!(!w.phases.wants_frame(), "once");
        assert!(!w.frame());
    }
}

/// The pop-ups declared in one that closes without a fade go with it, the
/// node with the focus in the innermost is told once, and the focus goes
/// back to where it was before the outer one.
#[test]
fn a_close_without_a_fade_takes_the_pop_ups_in_it() {
    let menu = Pop {
        focus: Focus::Into,
        dismiss: Dismiss::ANY_KEY,
        sub: Some(Tier::Float),
        ..Pop::new(1)
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    acts(|acts| {
        acts.sub_focus = Focus::Into;
        (acts.gains, acts.loses) = (true, true);
    });
    w.set_pops(vec![menu]);
    w.settle();
    w.settle();
    let sub = w.panel(w.root_of(101));
    assert_eq!(w.focused(), Some(sub), "control: in the submenu");
    w.take();
    w.send(&press(Key::Character('a')));
    let log = w.take();
    acts(|acts| *acts = Acts::NONE);
    assert_eq!(lines(&log, "panel lost"), ["panel lost"], "{log:?}");
    assert_eq!(w.focused(), Some(anchor));
    assert!(w.popup_roots().is_empty());
    let stats = w.stats();
    assert_eq!((stats.open, stats.owed, stats.closing), (0, 0, 0));
}

/// A click on a button gives it no focus, so a pop-up it opened with
/// nothing focused gives it none either: Space would press it again. Tab
/// goes on from it. A button that had the focus has it back, and so has a
/// node that a click focuses, when nothing had it.
#[test]
fn a_button_gets_only_a_focus_it_had() {
    let pop = Pop {
        focus: Focus::Into,
        ..Pop::new(1)
    };
    for exit in [0, 100] {
        for (button, had) in [(true, false), (true, true), (false, false)] {
            acts(|acts| (acts.button, acts.flank) = (button, true));
            let mut w = Win::new(Some([20.0, 20.0]), vec![]);
            let (anchor, after) = (w.anchor(), w.flanks().1);
            if had {
                w.phases.lease().focus(Some(anchor));
                w.send(&[]);
            }
            w.set_pops(vec![Pop { exit, ..pop }]);
            w.settle();
            assert_eq!(w.focused(), Some(w.panel(w.only_root())), "control");
            w.set_pops(vec![]);
            w.settle();
            let back = (had || !button).then_some(anchor);
            assert_eq!(w.focused(), back, "button {button}, had {had}, {exit}");
            w.send(&tab(false));
            assert_eq!(w.focused(), Some(after), "Tab goes on from it");
        }
    }
    acts(|acts| *acts = Acts::NONE);
}

/// Pop-ups opened by one write: the one over a sheet gives the focus back
/// to the sheet's own first field, a submenu to its menu, and the one
/// beside a menu to that menu while it is open; and one opened with a node
/// of the page asked for gives it to that node.
#[test]
fn a_pop_up_opened_as_the_focus_moves_gives_it_back_where_it_went() {
    let into = |key| Pop {
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(key)
    };
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        ..into(1)
    };
    let focused_anchor = || {
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let anchor = w.anchor();
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w
    };
    // Beside the sheet, over it: an alert.
    let alert = Pop {
        modal: true,
        tier: Tier::Modal,
        ..into(2)
    };
    let mut w = focused_anchor();
    w.set_pops(vec![sheet, alert]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
    w.set_pops(vec![sheet]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(1))), "the sheet's");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(w.anchor()), "and then the page's");
    // The sheet closed alone, under the alert: the alert gives the focus
    // back to the page, opened with the sheet or after it.
    for (exit, together) in [(0, true), (100, true), (0, false), (100, false)] {
        let mut w = focused_anchor();
        let (sheet, alert) = (Pop { exit, ..sheet }, Pop { exit, ..alert });
        if !together {
            w.set_pops(vec![sheet]);
            w.settle();
        }
        w.set_pops(vec![sheet, alert]);
        w.settle();
        w.set_pops(vec![alert]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
        w.set_pops(vec![]);
        w.settle();
        let case = format!("exit {exit}, together {together}");
        assert_eq!(w.focused(), Some(w.anchor()), "{case}");
    }
    // Both closed by one write: past the sheet, to the page.
    for exit in [0, 100] {
        let mut w = focused_anchor();
        w.set_pops(vec![Pop { exit, ..sheet }, Pop { exit, ..alert }]);
        w.settle();
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), Some(w.anchor()), "exit {exit}: both at once");
    }

    // In a menu: its submenu.
    acts(|acts| (acts.sub_focus, acts.sub_dismiss) = (Focus::Into, Dismiss::ANY_KEY));
    let mut w = focused_anchor();
    let menu = Pop {
        sub: Some(Tier::Float),
        ..into(1)
    };
    w.set_pops(vec![menu]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(101))), "control");
    w.send(&press(Key::Character('a')));
    assert_eq!(w.keys(), [1], "control: the submenu alone closed");
    assert_eq!(w.focused(), Some(w.panel(w.root_of(1))), "the menu's");
    acts(|acts| *acts = Acts::NONE);

    // Beside a menu: that one, while it is open; then, or with both gone at
    // once, the page's.
    for one_by_one in [true, false] {
        let mut w = focused_anchor();
        w.set_pops(vec![into(1), into(2)]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
        if one_by_one {
            w.set_pops(vec![into(1)]);
            w.settle();
            assert_eq!(w.focused(), Some(w.panel(w.root_of(1))), "the menu's");
        }
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), Some(w.anchor()), "the page's");
    }

    // The app asks for a node of the page and opens one over it.
    acts(|acts| acts.flank = true);
    let mut w = focused_anchor();
    let (before, _) = w.flanks();
    w.phases.lease().focus(Some(before));
    w.set_pops(vec![into(1)]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.only_root())), "control");
    w.set_pops(vec![]);
    w.settle();
    assert_eq!(w.focused(), Some(before), "the node asked for");
    acts(|acts| *acts = Acts::NONE);
}

/// A press on an empty place closes a pop-up whose entry field has the
/// focus: the press does not take the focus from that field to nowhere,
/// and it goes back to the page's.
#[test]
fn a_press_on_nothing_that_closes_an_entry_field_gives_the_focus_back() {
    acts(|acts| acts.entry = true);
    for exit in [0, 100] {
        let pop = Pop {
            focus: Focus::Into,
            dismiss: Dismiss::OUTSIDE_PRESS,
            exit,
            ..Pop::new(1)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let anchor = w.anchor();
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w.set_pops(vec![pop]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.only_root())), "control");
        w.send(&click(Point::new(900.0, 700.0)));
        assert_eq!(w.focused(), Some(anchor), "exit {exit}");
    }
    acts(|acts| *acts = Acts::NONE);
}

/// A pop-up opened with an ask waiting that will be refused, for a node
/// under a sheet, gives the focus back to the node that has it, not to the
/// first field of the sheet, on which it hangs.
#[test]
fn a_refused_ask_is_no_return_target() {
    let sheet = Pop {
        modal: true,
        tier: Tier::Modal,
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        second: true,
        ..Pop::new(1)
    };
    acts(|acts| acts.sub_focus = Focus::Into);
    let mut w = Win::new(Some([20.0, 20.0]), vec![sheet]);
    w.settle();
    let kids = w.phases.nodes().children(w.root_of(1)).expect("mounted");
    let field = kids.into_iter().nth(1).expect("its second node");
    w.phases.lease().focus(Some(field));
    w.send(&[]);
    assert_eq!(w.focused(), Some(field), "control: in the sheet");
    let page = w.anchor();
    w.phases.lease().focus(Some(page));
    w.set_pops(vec![Pop {
        sub: Some(Tier::Float),
        ..sheet
    }]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(101))), "control");
    w.set_pops(vec![sheet]);
    w.settle();
    assert_eq!(w.focused(), Some(field), "back where it was");
    acts(|acts| *acts = Acts::NONE);
}

/// An alert closed in the frame that marks its sheet for closing (the
/// window's new size): the focus goes to the page at once, and the sheet's
/// field does not have it for a moment in between.
#[test]
fn a_close_gives_no_focus_into_a_pop_up_owed_its_dismissal() {
    let sheet = Pop {
        focus: Focus::Into,
        aim: Aim::Window(Edge::Center),
        dismiss: Dismiss::RESIZE,
        ..Pop::new(1)
    };
    let upper = Pop {
        dismiss: Dismiss::NONE,
        ..Pop { key: 2, ..sheet }
    };
    let mut w = Win::new(Some([20.0, 20.0]), vec![]);
    let anchor = w.anchor();
    w.phases.lease().focus(Some(anchor));
    w.send(&[]);
    w.set_pops(vec![sheet]);
    w.settle();
    w.set_pops(vec![sheet, upper]);
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
    acts(|acts| acts.gains = true);
    w.take();
    w.phases.set_viewport(900, 700, 1.0);
    w.set_pops(vec![sheet]);
    w.frame();
    assert_eq!(w.stats().owed, 1, "control: the lower one is marked");
    w.phases.rehover(Instant::now());
    w.send(&[]);
    let log = w.take();
    acts(|acts| *acts = Acts::NONE);
    assert_eq!(w.focused(), Some(anchor));
    assert!(lines(&log, "panel gained").is_empty(), "{log:?}");
}

/// Two pop-ups of different owners closed by one write, the upper one's
/// owner building first: its close gives the focus back into the lower one,
/// whose own close sends it on to the page.
#[test]
fn two_owners_pop_ups_closed_at_once_give_the_focus_to_the_page() {
    for exit in [0, 100] {
        // The lower one is the panel's of a pop-up that takes no focus.
        let host = Pop {
            sub: Some(Tier::Float),
            aim: Aim::Window(Edge::TopLeft),
            exit,
            ..Pop::new(1)
        };
        let upper = Pop {
            focus: Focus::Into,
            aim: Aim::Window(Edge::Center),
            exit,
            ..Pop::new(2)
        };
        acts(|acts| acts.sub_focus = Focus::Into);
        let mut w = Win::new(Some([20.0, 20.0]), vec![]);
        let anchor = w.anchor();
        w.phases.lease().focus(Some(anchor));
        w.send(&[]);
        w.set_pops(vec![host]);
        w.settle();
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(101))), "control");
        w.set_pops(vec![host, upper]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
        w.set_pops(vec![Pop { sub: None, ..host }]);
        w.settle();
        assert_eq!(w.stats().open, 1, "control: both close");
        assert_eq!(w.focused(), Some(anchor), "exit {exit}");
    }
    acts(|acts| *acts = Acts::NONE);
}

/// A pop-up opened with nothing focused from a field, and swapped for
/// another one: the second closes and the field has the focus, which the
/// first one's close asked for.
#[test]
fn a_swapped_pop_up_keeps_the_field_it_was_opened_from() {
    for exit in [0, 100] {
        let first = Pop {
            focus: Focus::Into,
            exit,
            ..Pop::new(1)
        };
        let next = Pop {
            focus: Focus::Into,
            aim: Aim::Window(Edge::Center),
            ..Pop::new(2)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![first]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(1))), "control");
        w.set_pops(vec![next]);
        w.settle();
        assert_eq!(w.focused(), Some(w.panel(w.root_of(2))), "control");
        w.set_pops(vec![]);
        w.settle();
        assert_eq!(w.focused(), Some(w.anchor()), "exit {exit}");
    }
}

/// A handler of the dismissal that unmounts the pop-up's root itself leaves
/// it closed while its owner still names it, with a fade and without.
#[test]
fn a_root_unmounted_as_it_closes_stays_closed() {
    for exit in [0, 100] {
        let pop = Pop {
            hears: false,
            dismiss: Dismiss::ANY_KEY,
            exit,
            ..Pop::new(1)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
        w.settle();
        let root = w.only_root();
        acts(|acts| acts.unmounts = Some(root));
        w.send(&press(Key::Character('a')));
        acts(|acts| acts.unmounts = None);
        assert!(!w.phases.nodes().contains(root), "control");
        w.tick();
        w.settle();
        assert!(w.popup_roots().is_empty(), "exit {exit}: still closed");
        assert_eq!(w.stats().latched, 1, "exit {exit}");
    }
}

/// A submenu with the focus goes with its menu as a modal that keeps the
/// focus out takes their place, before it heard of its own dismissal: its
/// node hears that it lost the focus all the same.
#[test]
fn a_submenu_closed_with_its_menu_by_a_modal_is_told() {
    let menu = Pop {
        sub: Some(Tier::Float),
        ..Pop::new(1)
    };
    let modal = Pop {
        modal: true,
        tier: Tier::Modal,
        aim: Aim::Window(Edge::Center),
        ..Pop::new(2)
    };
    acts(|acts| acts.sub_focus = Focus::Into);
    let mut w = Win::new(Some([20.0, 20.0]), vec![menu]);
    w.settle();
    w.settle();
    assert_eq!(w.focused(), Some(w.panel(w.root_of(101))), "control");
    acts(|acts| acts.loses = true);
    w.take();
    w.set_pops(vec![modal]);
    w.settle();
    w.send(&[]);
    let log = w.take();
    acts(|acts| *acts = Acts::NONE);
    assert_eq!(lines(&log, "panel lost"), ["panel lost"], "{log:?}");
    assert_eq!(w.focused(), None);
    assert_eq!(w.keys(), [2], "the modal alone");
}

/// A press held in a pop-up that closes without a fade is cancelled, by a
/// key and by the app's state: its node hears it, and its release fires
/// nothing.
#[test]
fn a_press_held_in_a_pop_up_closed_without_a_fade_is_cancelled() {
    acts(|acts| acts.more = true);
    for by_key in [true, false] {
        let pop = Pop {
            dismiss: Dismiss::ANY_KEY,
            ..Pop::new(1)
        };
        let mut w = Win::new(Some([20.0, 20.0]), vec![pop]);
        w.settle();
        let at = in_panel(&w, w.only_root());
        w.send(&[down(at.x, at.y)]);
        w.take();
        if by_key {
            w.send(&press(Key::Character('a')));
        } else {
            w.set_pops(vec![]);
            w.settle();
        }
        w.send(&[up(at.x, at.y)]);
        let log = w.take();
        assert_eq!(lines(&log, "panel cancel").len(), 1, "{by_key}: {log:?}");
        assert!(lines(&log, "panel up").is_empty(), "{by_key}: {log:?}");
        assert!(w.popup_roots().is_empty());
    }
    acts(|acts| *acts = Acts::NONE);
}
