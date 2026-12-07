//! The builder's incremental-equals-fresh oracle, with nested steps
//! (w-design §9's fresh arm).
//!
//! A seeded run draws edits to a view spec: a tree of columns, rows,
//! paddings, components, leaves and keyed groups (`Ui::keyed`, no node of
//! their own), every child keyed by its id. Each edit is applied to a
//! live window, which re-runs the views that read it, and after it a
//! fresh window is mounted from the same spec. The two must agree on
//! every node (its place in the tree, its rect, its flags and its
//! reserve) and on the node table's totals (its live nodes, their
//! reserves summed and their rows). The edits insert, remove and move children at any depth,
//! change a leaf's props, a component's props or its child count, a
//! container's configuration or a child's flex factor, and change a
//! child's type under its key: every widget is named from one call site
//! and every container from another, so a leaf that becomes a card, or a
//! column that becomes a padding, keeps its key and its node is replaced.
//! The run counts the edits that changed something, by kind, and the
//! test holds a floor on each.
//!
//! Records and the palette join the comparison when widgets paint
//! (the theme and the molds); this run covers the builder's structure and
//! layout.

use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Flex, Padding, ParentData, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, ReserveTotals};
use kui_core::phase::{Body, Config, MeasureCx, Phases, Rd, StateId, lane};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::{Component, Container, Lay, Root, Ui, Widget, WidgetProps};

/// splitmix64: the run's draws.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A node of the view spec.
#[derive(Debug, Clone, PartialEq)]
enum Spec {
    /// A leaf `width` wide, its flags and reserve from `pointer`.
    Leaf { width: u16, pointer: bool },
    /// A column with `gap` between its children.
    Column { gap: u16, kids: Vec<Child> },
    /// A row with `gap` between its children.
    Row { gap: u16, kids: Vec<Child> },
    /// Its children inside `inset` on every edge.
    Padding { inset: u16, kids: Vec<Child> },
    /// A component: its own view names `leaves` leaves, `n` wide each.
    Card { n: u16, leaves: u16 },
    /// A keyed scope over `kids`, named under the parent itself.
    Group { kids: Vec<Child> },
}

/// A keyed child.
#[derive(Debug, Clone, PartialEq)]
struct Child {
    id: u64,
    /// Its flex factor in a flex parent (0: none).
    flex: u8,
    spec: Spec,
}

impl Spec {
    const fn kids(&self) -> Option<&Vec<Child>> {
        match self {
            Self::Column { kids, .. }
            | Self::Row { kids, .. }
            | Self::Padding { kids, .. }
            | Self::Group { kids } => Some(kids),
            Self::Leaf { .. } | Self::Card { .. } => None,
        }
    }

    const fn kids_mut(&mut self) -> Option<&mut Vec<Child>> {
        match self {
            Self::Column { kids, .. }
            | Self::Row { kids, .. }
            | Self::Padding { kids, .. }
            | Self::Group { kids } => Some(kids),
            Self::Leaf { .. } | Self::Card { .. } => None,
        }
    }
}

/// The view's leaf widget.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Leaf {
    width: u16,
    pointer: bool,
}

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let width = f32::from(rd.widget::<Leaf>().width);
        cx.constraints().constrain(Size::new(width, 10.0))
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        let flags = if self.pointer {
            NodeFlags::POINTER
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags,
            reserve: RecordReserve::NONE.glyph_run(u32::from(self.width)),
            ..MountSpec::new(NodeKind::new(1))
        }
    }

    fn make() -> LeafBody {
        LeafBody
    }
}

/// The view's component.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Card {
    n: u16,
    leaves: u16,
}

impl Component for Card {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().row().gap(1.0).show(|ui| {
            for i in 0..self.leaves {
                ui.add(
                    Leaf {
                        width: self.n,
                        pointer: false,
                    }
                    .key(u64::from(i)),
                );
            }
        });
    }
}

kui_core::state! {
    struct Model {
        spec: Local<Spec>,
    }
}

/// Name `widget`: one call site for every widget type, so a child whose
/// type changes keeps its key and the reconcile replaces its node.
fn add<W: Widget>(ui: &mut Ui<'_>, id: u64, data: ParentData, widget: W) {
    ui.add(widget.key(id).data(data));
}

/// Name `container` over `kids`: one call site for every container type,
/// as [`add`].
fn contain<C: Container>(ui: &mut Ui<'_>, id: u64, data: ParentData, container: C, kids: &[Child]) {
    ui.build()
        .container(container)
        .key(id)
        .data(data)
        .show(|ui| name_kids(ui, kids));
}

/// Name `kids` under the builder's current parent.
fn name_kids(ui: &mut Ui<'_>, kids: &[Child]) {
    for child in kids {
        if let Spec::Group { kids } = &child.spec {
            ui.keyed(child.id, |ui| name_kids(ui, kids));
            continue;
        }
        let data = match child.flex {
            0 => ParentData::NONE,
            flex => ParentData::flex(u16::from(flex)),
        };
        match &child.spec {
            &Spec::Leaf { width, pointer } => add(ui, child.id, data, Leaf { width, pointer }),
            &Spec::Card { n, leaves } => add(ui, child.id, data, Card { n, leaves }),
            Spec::Column { gap, kids } => {
                contain(
                    ui,
                    child.id,
                    data,
                    Flex::column().gap(f32::from(*gap)),
                    kids,
                );
            }
            Spec::Row { gap, kids } => {
                contain(ui, child.id, data, Flex::row().gap(f32::from(*gap)), kids);
            }
            Spec::Padding { inset, kids } => {
                let insets = EdgeInsets::all(f32::from(*inset));
                contain(ui, child.id, data, Padding { insets }, kids);
            }
            Spec::Group { .. } => unreachable!("named above"),
        }
    }
}

/// The screen: one view of the whole spec, read from the model.
#[derive(PartialEq)]
struct Screen(Option<StateId<Model>>);

impl Component for Screen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let spec = ui.read(&ui.state(self.0.expect("attached")).spec);
        name_kids(
            ui,
            &[Child {
                id: 0,
                flex: 0,
                spec: spec.clone(),
            }],
        );
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
}

impl Window {
    fn new(spec: Spec) -> Self {
        let config = Config {
            nodes: 4096,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(1200, 1200, 2.0);
        let st = unrooted.lease().insert_state(|cx| Model {
            spec: cx.local(spec),
        });
        let phases = unrooted.root(Root::new(Screen(Some(st))));
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
        };
        window.frame();
        window
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn set(&mut self, spec: Spec) {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |model, marks| model.spec.set(marks, spec));
        self.frame();
    }

    /// Every node below the root, depth first: its depth, rect, flags,
    /// reserve and child count.
    fn shape(&self) -> Vec<(usize, [f32; 4], NodeFlags, RecordReserve, usize)> {
        let nodes = self.phases.nodes();
        let mut out = Vec::new();
        let mut stack = vec![(self.phases.root(), 0)];
        while let Some((node, depth)) = stack.pop() {
            let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
            let at = nodes.node(node).expect("mounted");
            let rect = self.phases.rect(node).expect("laid out");
            out.push((depth, rect, at.flags(), at.reserve(), children.len()));
            stack.extend(children.into_iter().rev().map(|child| (child, depth + 1)));
        }
        out
    }

    /// What the node table holds in all: its live nodes, their reserves
    /// summed and their rows (a node left mounted but unlinked shows
    /// here, not in [`Self::shape`]).
    fn totals(&self) -> (usize, ReserveTotals, u32) {
        let nodes = self.phases.nodes();
        (nodes.len(), nodes.reserve_totals(), nodes.live_rows())
    }
}

/// The containers of `spec`, depth first, as paths of child indexes from
/// the root (the root itself is `[]`).
fn containers(spec: &Spec) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut stack = vec![(spec, Vec::new())];
    while let Some((spec, path)) = stack.pop() {
        if let Some(kids) = spec.kids() {
            for (i, child) in kids.iter().enumerate() {
                let mut down = path.clone();
                down.push(i);
                stack.push((&child.spec, down));
            }
            out.push(path);
        }
    }
    out
}

fn at_path<'s>(spec: &'s mut Spec, path: &[usize]) -> &'s mut Spec {
    path.iter().fold(spec, |spec, &i| {
        &mut spec.kids_mut().expect("a container on the path")[i].spec
    })
}

fn leaf(rng: &mut Rng) -> Spec {
    Spec::Leaf {
        width: 5 + rng.below(40) as u16,
        pointer: rng.below(2) == 0,
    }
}

fn card(rng: &mut Rng) -> Spec {
    Spec::Card {
        n: 4 + rng.below(8) as u16,
        leaves: 1 + rng.below(3) as u16,
    }
}

/// A flex factor: none two times in three.
fn flex(rng: &mut Rng) -> u8 {
    if rng.below(3) == 0 {
        1 + rng.below(3) as u8
    } else {
        0
    }
}

/// A new child's spec: a leaf, a card, a small container of leaves, or a
/// keyed group of them.
fn fresh(rng: &mut Rng, ids: &mut u64) -> Spec {
    let mut kids = |rng: &mut Rng| {
        (0..rng.below(3))
            .map(|_| {
                *ids += 1;
                Child {
                    id: *ids,
                    flex: flex(rng),
                    spec: leaf(rng),
                }
            })
            .collect()
    };
    match rng.below(7) {
        0 | 1 => leaf(rng),
        2 => card(rng),
        3 => Spec::Column {
            gap: rng.below(4) as u16,
            kids: kids(rng),
        },
        4 => Spec::Row {
            gap: rng.below(4) as u16,
            kids: kids(rng),
        },
        5 => Spec::Padding {
            inset: rng.below(4) as u16,
            kids: kids(rng),
        },
        _ => Spec::Group { kids: kids(rng) },
    }
}

/// What a run reached: the edits of each kind it made, and the deepest
/// spec it built.
#[derive(Debug, Default, Clone, Copy)]
struct Reach {
    inserts: u32,
    removes: u32,
    moves: u32,
    props: u32,
    /// A widget or a container replaced by one of another type under its
    /// key.
    retypes: u32,
    configs: u32,
    flexes: u32,
    depth: usize,
}

impl Reach {
    fn add(&mut self, other: Self) {
        self.inserts += other.inserts;
        self.removes += other.removes;
        self.moves += other.moves;
        self.props += other.props;
        self.retypes += other.retypes;
        self.configs += other.configs;
        self.flexes += other.flexes;
        self.depth = self.depth.max(other.depth);
    }
}

/// The call site `spec` is named from ([`add`] 0, [`contain`] 1) and its
/// body type there, if it names a node: a column and a row are one
/// ([`Flex`]), a group none.
const fn body(spec: &Spec) -> Option<(u8, u8)> {
    match spec {
        Spec::Leaf { .. } => Some((0, 0)),
        Spec::Card { .. } => Some((0, 1)),
        Spec::Column { .. } | Spec::Row { .. } => Some((1, 0)),
        Spec::Padding { .. } => Some((1, 1)),
        Spec::Group { .. } => None,
    }
}

/// `spec`'s depth in containers (a leaf or a card is 0).
fn depth(spec: &Spec) -> usize {
    spec.kids().map_or(0, |kids| {
        1 + kids.iter().map(|kid| depth(&kid.spec)).max().unwrap_or(0)
    })
}

/// One edit at a random container of `spec`; ids come from `ids`.
fn edit(spec: &mut Spec, rng: &mut Rng, ids: &mut u64, reach: &mut Reach) {
    let sites = containers(spec);
    let path = &sites[rng.below(sites.len())];
    let parent = at_path(spec, path);
    let len = parent.kids().map_or(0, Vec::len);
    match rng.below(8) {
        // Insert a new child.
        0 | 1 => {
            *ids += 1;
            let child = Child {
                id: *ids,
                flex: flex(rng),
                spec: fresh(rng, ids),
            };
            let at = rng.below(len + 1);
            parent.kids_mut().expect("a container").insert(at, child);
            reach.inserts += 1;
        }
        // Remove one.
        2 if len > 0 => {
            parent
                .kids_mut()
                .expect("a container")
                .remove(rng.below(len));
            reach.removes += 1;
        }
        // Move one.
        3 if len > 1 => {
            let kids = parent.kids_mut().expect("a container");
            let (from, to) = (rng.below(len), rng.below(len));
            let child = kids.remove(from);
            kids.insert(to, child);
            if from != to {
                reach.moves += 1;
            }
        }
        // New props on a child, or a child of another type under the
        // same key: a leaf becomes a card or back, a column or a row
        // becomes a padding or back (its children kept), a group or a
        // container becomes something new.
        4 if len > 0 => {
            let child = &mut parent.kids_mut().expect("a container")[rng.below(len)];
            let retype = rng.below(3) == 0;
            let new = match &child.spec {
                Spec::Leaf { .. } if retype => card(rng),
                Spec::Card { .. } if retype => leaf(rng),
                Spec::Leaf { .. } => leaf(rng),
                Spec::Card { .. } => card(rng),
                Spec::Column { kids, .. } | Spec::Row { kids, .. } if retype => Spec::Padding {
                    inset: rng.below(4) as u16,
                    kids: kids.clone(),
                },
                Spec::Padding { kids, .. } if retype => Spec::Column {
                    gap: rng.below(4) as u16,
                    kids: kids.clone(),
                },
                _ => fresh(rng, ids),
            };
            // A retype is a node replaced by one of another body type under
            // its key: named from the same site (from another site, it has
            // another key, a mount and a drop). New props keep the body.
            let (was, is) = (body(&child.spec), body(&new));
            match (was, is) {
                (Some((was_at, was)), Some((is_at, is))) if was_at == is_at && was != is => {
                    reach.retypes += 1;
                }
                (Some(_), _) if was == is && new != child.spec => reach.props += 1,
                _ => {}
            }
            child.spec = new;
        }
        // The container's own configuration (a group has none).
        5 => match parent {
            Spec::Column { gap, .. } | Spec::Row { gap, .. } => {
                let new = rng.below(5) as u16;
                reach.configs += u32::from(*gap != new);
                *gap = new;
            }
            Spec::Padding { inset, .. } => {
                let new = rng.below(5) as u16;
                reach.configs += u32::from(*inset != new);
                *inset = new;
            }
            Spec::Group { .. } => {}
            Spec::Leaf { .. } | Spec::Card { .. } => unreachable!("a container"),
        },
        // A child's flex factor: counted where it changes and a column or
        // a row reads it (a group's own factor is never read).
        _ if len > 0 => {
            let laid = matches!(parent, Spec::Column { .. } | Spec::Row { .. });
            let child = &mut parent.kids_mut().expect("a container")[rng.below(len)];
            let new = flex(rng);
            let read = laid && !matches!(child.spec, Spec::Group { .. });
            reach.flexes += u32::from(read && child.flex != new);
            child.flex = new;
        }
        _ => {}
    }
    reach.depth = reach.depth.max(depth(spec));
}

fn run(seed: u64, steps: usize) -> Reach {
    let mut rng = Rng(seed);
    let mut ids = 0;
    let mut reach = Reach::default();
    let mut spec = Spec::Column {
        gap: 2,
        kids: Vec::new(),
    };
    let mut live = Window::new(spec.clone());
    for step in 0..steps {
        // A batch of 1 to 3 edits, then one frame.
        for _ in 0..=rng.below(3) {
            edit(&mut spec, &mut rng, &mut ids, &mut reach);
        }
        live.set(spec.clone());
        let fresh = Window::new(spec.clone());
        assert_eq!(
            (live.shape(), live.totals()),
            (fresh.shape(), fresh.totals()),
            "seed {seed}, step {step}: incremental differs from fresh for {spec:#?}"
        );
    }
    reach
}

#[test]
fn incremental_equals_fresh_over_nested_edits() {
    let mut reach = Reach::default();
    for seed in 0..8 {
        reach.add(run(seed, 60));
    }
    // The floor: each kind of edit made often, and specs four containers
    // deep.
    let counts = [
        reach.inserts,
        reach.removes,
        reach.moves,
        reach.props,
        reach.retypes,
        reach.configs,
        reach.flexes,
    ];
    assert!(counts.iter().all(|&count| count >= 20), "{reach:?}");
    assert!(reach.depth >= 4, "{reach:?}");
}
