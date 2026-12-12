//! The pop-up table: `Kids::portal`'s roots at build depth
//! owner + 1 in the overlay band, the sweep at an owner's Build's end, the
//! tiers' root order, the placement in the opening frame and the anchor
//! pass after Props, dismissals found inside a frame and delivered at the
//! next dispatch, the latch, the owner's and the anchor's unmounts, and
//! inert roots in hits.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_records::{DeltaCapacity, FrameDelta, RowIndex, RowKind, RowLocal};

use super::overlay::Planted;
use super::*;
use crate::cells::Local;
use crate::input::{Button, Event, Handled, Input, Modifiers, Pending, Point, Stamp};
use crate::layout::Constraints;
use crate::node::{MountSpec, NodeFlags, NodeKind, SegmentSpec};
use crate::overlay::{
    Anchor, Dismiss, Edge, Hits, MAX_POPUPS, Place, PopupSpec, PopupStats, Side, Tier,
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
    /// A press on its panel unmounts its anchor node.
    drops_anchor: bool,
    /// Its root's body tells the holder of a dismissal: the pop-up leaves
    /// the state.
    hears: bool,
}

/// What a pop-up is anchored to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Aim {
    /// The anchor node.
    Anchor,
    /// A point in the anchor node.
    Point([f32; 2]),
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
            drops_anchor: false,
            hears: true,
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
}

impl Body for Root {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let st = self.st.expect("attached");
        let at = *rd.local(&rd.state(st).anchor);
        let log = Arc::clone(&self.log);
        let (mut holder, mut named) = (None, None);
        cx.children(|kids| {
            let props = PortProps {
                at: at.unwrap_or_default(),
                st,
            };
            let port = kids
                .child_with(1, port_spec(), props, || Port)
                .expect("the port");
            let mut inner = kids.nest(port);
            let mut anchor = None;
            if at.is_some() {
                let made = Arc::clone(&log);
                anchor = Some(
                    inner
                        .child_with(2, leaf_spec(), Panel::sized(ANCHOR), || {
                            Leaf::new("anchor", &made)
                        })
                        .expect("the anchor"),
                );
            }
            named = anchor;
            let made = Arc::clone(&log);
            let props = HolderProps { anchor, st };
            holder = Some(
                inner
                    .child_with(3, MountSpec::new(HOLDER), props, || Holder { log: made })
                    .expect("the holder"),
            );
        });
        self.holder = holder;
        self.anchor = named;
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
        dismiss: pop.dismiss,
        anchor,
        place: pop.place,
    };
    let host = HostProps {
        hears: pop.hears,
        st,
    };
    let made = Arc::clone(log);
    let key = pop.key;
    match kids.portal(key, spec, MountSpec::new(HOST), host, || Host {
        key,
        log: made,
    }) {
        Ok(Some((_, mut content))) => {
            let made = Arc::clone(log);
            let panel = Panel {
                size: pop.panel,
                key,
                sub: pop.sub,
                drops: anchor.anchor_node().filter(|_| pop.drops_anchor),
                st: Some(st),
                tick,
            };
            let panel = content
                .child_with(1, leaf_spec(), panel, || Leaf::new("panel", &made))
                .expect("the panel");
            if let Some(tier) = pop.inner {
                let inner = Pop {
                    tier,
                    place: Place::new(Side::Right),
                    panel: [50.0, 50.0],
                    ..Pop::new(key + 200)
                };
                declare(&mut content, log, (st, tick), inner, Anchor::node(panel));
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
        flags: NodeFlags::POINTER,
        ..MountSpec::new(LEAF)
    }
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
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.measure(at, Constraints::loose(Size::new(PORT_AT[2], PORT_AT[3])));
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
            drops: None,
            st: None,
            tick: 0,
        }
    }
}

/// A sized node that logs its presses, releases and hover; a panel reads
/// the tick, may declare a pop-up beside itself, and may unmount a node
/// when pressed.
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
        let pop = Pop {
            tier,
            place: Place::new(Side::Right),
            panel: [50.0, 50.0],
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
        let what = match event {
            Event::Down { .. } => "down",
            Event::Up { .. } => "up",
            Event::Enter => "enter",
            Event::Leave => "leave",
            _ => return Handled::No,
        };
        push(&self.log, format!("{} {what}", self.name));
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

/// A pop-up's root body: its panel measured loose to the window, its
/// motion row at rest, a dismissal logged and, when it hears, handed to
/// the holder (the pop-up leaves the state).
struct Host {
    key: u64,
    log: Log,
}

impl Body for Host {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        if let Some(panel) = cx.first_child() {
            cx.measure(panel, Constraints::loose(max));
        }
        max
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if let (Some(motion), Some(place)) = (cx.row(1), cx.row(0)) {
            let parent = RowIndex::new(place.index()).ok();
            cx.delta()
                .write_row(motion, RowLocal::new(parent, RowKind::Affine));
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let host = *cx.props::<HostProps>().expect("its props");
        let key = self.key;
        match event {
            Event::Dismiss { reason } => {
                push(&self.log, format!("dismiss {key} {reason:?}"));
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
    /// did.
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
/// with two rows its content hangs from; its panel opens below its anchor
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
    assert_eq!(node.rows().len(), 2);
    assert_eq!(
        node.child_row(),
        node.rows().get(1),
        "its content hangs from row 1"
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

/// A Build of the owner that stops naming a pop-up closes it at once, with
/// no event; one that names it again keeps the same root; another tier
/// mounts a new root.
#[test]
fn the_owners_build_sweeps_what_it_stopped_naming() {
    let mut win = Win::new(Some([50.0, 50.0]), vec![Pop::new(1), Pop::new(2)]);
    let roots = win.popup_roots();
    assert_eq!(roots.len(), 2);
    win.tick();
    win.frame();
    assert_eq!(win.popup_roots(), roots, "named again: kept");
    win.set_pops(vec![Pop::new(2)]);
    win.frame();
    assert_eq!(win.popup_roots(), [roots[1]], "1 closed at the Build's end");
    assert!(!win.phases.nodes().contains(roots[0]));
    assert!(win.take().iter().all(|line| !line.starts_with("dismiss")));
    let mut notice = Pop::new(2);
    notice.tier = Tier::Notice;
    win.set_pops(vec![notice]);
    win.frame();
    assert_ne!(win.only_root(), roots[1], "another tier: a new root");
    win.set_pops(Vec::new());
    win.frame();
    assert!(win.popup_roots().is_empty());
    let holder = win.phases.nodes().node(win.holder()).expect("the holder");
    assert!(
        !holder.flags().contains(NodeFlags::POPUP_OWNER),
        "an owner of none"
    );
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
    assert_eq!(
        win.take(),
        ["panel enter", "panel down", "dismiss 1 AnchorGone"]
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
        win.frame();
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
