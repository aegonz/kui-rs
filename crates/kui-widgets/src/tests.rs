//! The builder on a window's phases, headless: keys, scopes, the
//! component skip, containers' props, parent data, and the flags and
//! reserve a rebind re-applies.

use std::cell::{Cell, RefCell};

use kui_core::cells::Local;
use kui_core::layout::{Align2, EdgeInsets, Flex, MainSize, Padding, ParentData, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PaintCx, Phases, Rd, StateId, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};

use crate::{Component, Container, Lay, Root, Ui, Widget, WidgetProps};

kui_core::state! {
    /// What the test screens show.
    struct Model {
        /// Read by every screen's view: a re-run that changes nothing.
        tick: Local<u64>,
        /// A node above the list.
        banner: Local<bool>,
        /// The list's ids, in order.
        ids: Local<Vec<u64>>,
        /// The column's gap.
        gap: Local<f32>,
        /// The first leaf's flex factor, if any.
        flex: Local<Option<u16>>,
        /// The leaf's props.
        leaf: Local<Leaf>,
        /// The card's props.
        card: Local<u64>,
        /// Read by the card's own view.
        inner: Local<u64>,
    }
}

thread_local! {
    /// The cards whose view ran, in order (each test runs on its own
    /// thread).
    static VIEWS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    /// What the `Flexed` shape's first call gave back at its last Build.
    static FIRST: Cell<Option<NodeId>> = const { Cell::new(None) };
}

/// The release tests that count refusals run one at a time, so each sees
/// its own count exactly (the count is the process's).
#[cfg(all(feature = "metrics", not(debug_assertions)))]
static COUNTED: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The refusals counted so far, with [`COUNTED`] held.
#[cfg(all(feature = "metrics", not(debug_assertions)))]
fn counted() -> (std::sync::MutexGuard<'static, ()>, u64) {
    let one = COUNTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (one, crate::metrics::refusals())
}

/// `flags` without the ones fixed at mount (the leaf's segment).
fn free(flags: NodeFlags) -> NodeFlags {
    NodeFlags::from_bits(flags.bits() & !NodeFlags::AT_MOUNT.bits())
}

/// The views run since the last call.
fn views() -> Vec<u64> {
    VIEWS.with_borrow_mut(std::mem::take)
}

/// A leaf: 10 points square, or as wide as its flex share. Its flags and
/// reserve follow its props (`OVERLAY` only at mount, where it is fixed);
/// its Paint reads them, so it declares a segment.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Leaf {
    id: u64,
    pointer: bool,
    /// `OVERLAY` with `POINTER`: what the node table refuses below a
    /// plain root.
    overlay: bool,
    glyphs: u32,
}

impl Leaf {
    const fn id(id: u64) -> Self {
        Self {
            id,
            pointer: false,
            overlay: false,
            glyphs: 0,
        }
    }
}

/// A leaf that asks for `POINTER` and `OVERLAY`: a pointer node in a
/// nested overlay, which the node table refuses below a plain root.
const NESTED: Leaf = Leaf {
    id: 1,
    pointer: true,
    overlay: true,
    glyphs: 12,
};

/// A leaf mounted with `OVERLAY` and no `POINTER`: a nested overlay the
/// node table takes. `OVERLAY` is fixed at mount, so a rebind to
/// [`NESTED`] asks only for `POINTER` in it.
const OVERLAID: Leaf = Leaf {
    id: 1,
    pointer: false,
    overlay: true,
    glyphs: 0,
};

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let width = if c.min.width > 0.0 { c.min.width } else { 10.0 };
        c.constrain(Size::new(width, 10.0))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        rd.widget::<Leaf>();
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        let mut flags = NodeFlags::NONE;
        if self.pointer {
            flags |= NodeFlags::POINTER;
        }
        if self.overlay {
            flags |= NodeFlags::OVERLAY;
        }
        MountSpec {
            flags,
            reserve: RecordReserve::NONE.glyph_run(self.glyphs),
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
        }
    }

    fn make() -> LeafBody {
        LeafBody
    }
}

/// A component whose view names two leaves, logs its runs and reads
/// [`Model::inner`].
#[derive(Debug, PartialEq)]
struct Card {
    st: StateId<Model>,
    n: u64,
}

impl Component for Card {
    fn view(&self, ui: &mut Ui<'_>) {
        VIEWS.with_borrow_mut(|views| views.push(self.n));
        let _ = ui.read(&ui.state(self.st).inner);
        ui.add(Leaf::id(100));
        ui.add(Leaf::id(101));
    }
}

/// What a screen's view names.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    /// A banner (if set), a leaf, a keyed list, a leaf.
    List,
    /// A row 100 wide: the model's leaf, with the model's flex (from one
    /// call site either way), and a leaf.
    Flexed,
    /// A leaf with the model's props.
    Leaf,
    /// A card with the model's props, and a leaf.
    Card,
    /// A scope that names a leaf (if the banner is set), a helper that
    /// names two leaves called twice through `scope`, and a leaf.
    Scoped,
    /// Two keyed scopes a list item, each naming two leaves.
    Keyed,
    /// Two loops under one parent over the same ids.
    TwoLoops,
    /// A helper that names a leaf, called twice with no scope.
    Twice,
    /// A helper that names a column of one leaf, called twice with no
    /// scope.
    TwiceNested,
    /// One explicit key named twice in a loop.
    TwiceKeyed,
    /// A column: a row (or, with the banner, a padding) of two leaves,
    /// then a leaf with flex 2 (or a card with flex 1), each pair from one
    /// call site, so the banner changes the types under their keys.
    Retyped,
    /// Each container call, chained keys and factors, and components
    /// under tight constraints (`the_containers_lay_out_as_named`).
    Kinds,
    /// A column: the model's leaf while the banner is set, then a leaf.
    Mounted,
    /// A scope whose closure panics, caught in the view, then a leaf.
    Unwound,
}

/// A screen: its view follows its shape and the model.
#[derive(Debug, PartialEq)]
struct Screen {
    st: Option<StateId<Model>>,
    shape: Shape,
}

/// Names a leaf: a helper.
fn one_leaf(ui: &mut Ui<'_>, id: u64) {
    ui.add(Leaf::id(id));
}

/// Names a column of one leaf: a helper.
fn one_column(ui: &mut Ui<'_>, id: u64) {
    ui.column().show(|ui| {
        ui.add(Leaf::id(id));
    });
}

/// Names `container` over two leaves: one call site for every container
/// type.
fn framed<C: Container>(ui: &mut Ui<'_>, container: C) {
    ui.container(container).show(|ui| {
        ui.add(Leaf::id(1));
        ui.add(Leaf::id(2));
    });
}

/// Names `widget` with parent data `data`: one call site for every widget
/// type.
fn one<W: Widget>(ui: &mut Ui<'_>, widget: W, data: ParentData) {
    ui.add(widget.data(data));
}

/// Names two leaves: a helper.
fn two_leaves(ui: &mut Ui<'_>, id: u64) {
    ui.add(Leaf::id(id));
    ui.add(Leaf::id(id + 1));
}

/// The `Retyped` shape: with the banner, a padding and a card take the
/// keys a row and a leaf had.
fn retyped(ui: &mut Ui<'_>, st: StateId<Model>, banner: bool) {
    ui.column().show(|ui| {
        if banner {
            let insets = EdgeInsets::all(2.0);
            framed(ui, Padding { insets });
            one(ui, Card { st, n: 1 }, ParentData::flex(1));
        } else {
            framed(ui, Flex::row());
            let leaf = Leaf {
                id: 5,
                pointer: true,
                overlay: false,
                glyphs: 4,
            };
            one(ui, leaf, ParentData::flex(2));
        }
    });
}

/// The `Kinds` shape: each container call, chained keys and factors, and
/// components under tight constraints.
fn kinds(ui: &mut Ui<'_>, st: StateId<Model>) {
    ui.column().show(|ui| {
        // A row and a column, each laying out along its own axis.
        ui.row().show(|ui| {
            ui.add(Leaf::id(1));
            ui.add(Leaf::id(2));
        });
        ui.column().show(|ui| {
            ui.add(Leaf::id(3));
            ui.add(Leaf::id(4));
        });
        // A stack in a fixed box: its children at its bottom right.
        ui.sized(SizedBox::fixed(Size::new(40.0, 20.0))).show(|ui| {
            ui.stack().align(Align2::RIGHT_BOTTOM).show(|ui| {
                ui.add(Leaf::id(5));
                ui.add(Leaf::id(6));
            });
        });
        ui.sized(SizedBox::fixed(Size::new(100.0, 40.0)))
            .show(|ui| {
                ui.align(Align2::CENTER_CENTER).show(|ui| {
                    ui.add(Leaf::id(7));
                });
            });
        // Keys and factors chained in both orders, and a card with a flex
        // share.
        ui.sized(SizedBox::width(100.0)).show(|ui| {
            ui.row().main_size(MainSize::Max).show(|ui| {
                ui.add(Leaf::id(8).key(8).flex(1));
                ui.add(Leaf::id(9).flex(1).key(9));
                ui.add((Card { st, n: 1 }).flex(2));
            });
        });
        ui.sized(SizedBox::fixed(Size::new(60.0, 30.0))).show(|ui| {
            ui.add(Card { st, n: 2 });
        });
        ui.padding(EdgeInsets::all(5.0)).show(|ui| {
            ui.add(Leaf::id(10));
        });
    });
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let model = ui.state(st);
        let _ = ui.read(&model.tick);
        match self.shape {
            Shape::List => {
                let gap = *ui.read(&model.gap);
                ui.column().gap(gap).show(|ui| {
                    if *ui.read(&model.banner) {
                        ui.add(Leaf::id(0));
                    }
                    ui.add(Leaf::id(1));
                    ui.column().show(|ui| {
                        for &id in ui.read(&model.ids) {
                            ui.add(Leaf::id(id).key(id));
                        }
                    });
                    ui.add(Leaf::id(2));
                });
            }
            Shape::Flexed => {
                ui.sized(SizedBox::width(100.0)).show(|ui| {
                    ui.row().main_size(MainSize::Max).show(|ui| {
                        let flex = *ui.read(&model.flex);
                        let leaf = *ui.read(&model.leaf);
                        let first =
                            ui.add(leaf.data(flex.map_or(ParentData::NONE, ParentData::flex)));
                        FIRST.set(first);
                        ui.add(Leaf::id(2));
                    });
                });
            }
            Shape::Leaf => {
                ui.add(*ui.read(&model.leaf));
            }
            Shape::Mounted => {
                ui.column().show(|ui| {
                    if *ui.read(&model.banner) {
                        ui.add(*ui.read(&model.leaf));
                    }
                    ui.add(Leaf::id(2));
                });
            }
            Shape::Card => {
                ui.column().show(|ui| {
                    ui.add(Card {
                        st,
                        n: *ui.read(&model.card),
                    });
                    ui.add(Leaf::id(1));
                });
            }
            Shape::Scoped => {
                ui.column().show(|ui| {
                    if *ui.read(&model.banner) {
                        ui.scope(|ui| one_leaf(ui, 0));
                    }
                    ui.scope(|ui| two_leaves(ui, 10));
                    ui.scope(|ui| two_leaves(ui, 20));
                    ui.add(Leaf::id(1));
                });
            }
            Shape::Keyed => {
                ui.column().show(|ui| {
                    for &id in ui.read(&model.ids) {
                        ui.keyed(id, |ui| two_leaves(ui, id * 10));
                    }
                });
            }
            Shape::TwoLoops => {
                ui.column().show(|ui| {
                    for &id in ui.read(&model.ids) {
                        ui.add(Leaf::id(id).key(id));
                    }
                    for &id in ui.read(&model.ids) {
                        ui.add(Leaf::id(id + 1000).key(id));
                    }
                });
            }
            Shape::Twice => {
                ui.column().show(|ui| {
                    one_leaf(ui, 1);
                    one_leaf(ui, 2);
                });
            }
            Shape::TwiceNested => {
                ui.column().show(|ui| {
                    one_column(ui, 1);
                    one_column(ui, 2);
                });
            }
            Shape::Retyped => retyped(ui, st, *ui.read(&model.banner)),
            Shape::Kinds => kinds(ui, st),
            Shape::Unwound => {
                // The scope's own seed is the outer one mixed with its
                // site, never the outer one: a leak would show.
                let outer = ui.seed();
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ui.scope(|_| panic!("a scope that unwinds"));
                }));
                assert!(caught.is_err(), "the scope's closure panicked");
                assert_eq!(ui.seed(), outer, "the outer seed is back");
                ui.add(Leaf::id(1));
            }
            Shape::TwiceKeyed => {
                ui.column().show(|ui| {
                    for id in [7, 7] {
                        ui.add(Leaf::id(id).key(id));
                    }
                });
            }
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

/// A window showing a [`Screen`], 400 points square at scale 1.
struct Window {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
}

impl Window {
    fn new(shape: Shape, ids: Vec<u64>) -> Self {
        let config = Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 400, 1.0);
        let st = unrooted.lease().insert_state(|cx| Model {
            tick: cx.local(0),
            banner: cx.local(false),
            ids: cx.local(ids),
            gap: cx.local(4.0),
            flex: cx.local(None),
            leaf: cx.local(Leaf::id(1)),
            card: cx.local(1),
            inner: cx.local(0),
        });
        let phases = unrooted.root(Root::new(Screen {
            st: Some(st),
            shape,
        }));
        let mut window = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
        };
        window.frame();
        views();
        window
    }

    fn frame(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    fn edit<R>(
        &mut self,
        write: impl FnOnce(&mut Model, &mut kui_core::phase::Marks) -> R,
    ) -> Visits {
        let st = self.st;
        self.phases.lease().update(st, write);
        self.frame()
    }

    fn tick(&mut self) -> Visits {
        self.edit(|model, marks| model.tick.edit(marks, |tick| *tick += 1))
    }

    fn children(&self, node: NodeId) -> Vec<NodeId> {
        let children = self.phases.nodes().children(node).expect("mounted");
        children.iter().collect()
    }

    /// The root's one child: the view's top node.
    fn top(&self) -> NodeId {
        let top = self.children(self.phases.root());
        assert_eq!(top.len(), 1, "one top node");
        top[0]
    }

    /// `node`'s width: its rect is its offset, then its size.
    fn width(&self, node: NodeId) -> f32 {
        self.phases.rect(node).expect("laid out")[2]
    }
}

/// The lanes a frame ran, as visit counts for Build, Measure, Place and
/// Paint.
fn lanes(visits: Visits) -> [u64; 4] {
    [BUILD, MEASURE, PLACE, PAINT].map(|lane| visits.lane(lane))
}

/// An `if` that adds a node above the list moves no other node and mounts
/// only its own: every other node keeps its id, the list's items included.
#[test]
fn an_if_moves_no_other_node() {
    let mut w = Window::new(Shape::List, vec![5, 6, 7]);
    let column = w.top();
    let before = w.children(column);
    let items = w.children(before[1]);
    let count = w.phases.nodes().len();
    w.edit(|model, marks| model.banner.set(marks, true));
    let after = w.children(column);
    assert_eq!(after.len(), 4);
    assert_eq!(&after[1..], &before[..], "the others kept, in order");
    assert_eq!(w.children(after[2]), items, "no list item moved");
    assert_eq!(w.phases.nodes().len(), count + 1, "one mount");
    w.edit(|model, marks| model.banner.set(marks, false));
    assert_eq!(w.children(column), before);
}

/// A keyed list between two fixed siblings, reordered, moves its items
/// and mounts none; an item that leaves is unmounted, and one that comes
/// back is a new node.
#[test]
fn a_keyed_list_reorders_without_mounting() {
    let mut w = Window::new(Shape::List, vec![5, 6, 7]);
    let column = w.top();
    let siblings = w.children(column);
    let list = siblings[1];
    let items = w.children(list);
    let count = w.phases.nodes().len();
    w.edit(|model, marks| model.ids.set(marks, vec![7, 5, 6]));
    assert_eq!(w.children(list), [items[2], items[0], items[1]]);
    assert_eq!(w.children(column), siblings, "the fixed siblings kept");
    assert_eq!(w.phases.nodes().len(), count, "nothing mounted");
    w.edit(|model, marks| model.ids.set(marks, vec![7, 6]));
    assert_eq!(w.children(list), [items[2], items[1]]);
    assert!(!w.phases.nodes().contains(items[0]));
    w.edit(|model, marks| model.ids.set(marks, vec![7, 6, 5]));
    let back = w.children(list);
    assert_eq!(back[..2], [items[2], items[1]]);
    assert_ne!(back[2], items[0], "a new node");
}

/// A component is the one whole-subtree skip, and the builder never
/// nests into it (`Ui::add` takes no closure): a re-run of the screen with
/// the card's props equal compares the screen's own nodes and skips the
/// card whole (its view does not run, and its leaves are not compared). The positive control:
/// new props re-run the card's view, which compares its two leaves.
#[test]
fn an_equal_component_is_skipped_whole() {
    let mut w = Window::new(Shape::Card, Vec::new());
    let column = w.top();
    let card = w.children(column)[0];
    let leaves = w.children(card);
    assert_eq!(leaves.len(), 2, "the card's own view names its leaves");
    let visits = w.tick();
    assert_eq!(views(), [] as [u64; 0], "the card's view did not run");
    assert_eq!(
        (visits.compares(), visits.skips()),
        (3, 3),
        "the column, the card and the leaf: the screen's own nodes"
    );
    assert_eq!(lanes(visits), [1, 0, 0, 0], "the screen's Build alone");
    let visits = w.edit(|model, marks| model.card.set(marks, 2));
    assert_eq!(views(), [2]);
    assert_eq!(
        (visits.compares(), visits.skips()),
        (5, 4),
        "the screen's 3, the card unequal, then its 2 leaves equal"
    );
    assert_eq!(w.children(card), leaves, "its leaves kept");
}

/// A change only the card reads re-runs the card's view alone: not the
/// screen's, which does not read it.
#[test]
fn a_component_reading_a_change_rebuilds_alone() {
    let mut w = Window::new(Shape::Card, Vec::new());
    let visits = w.edit(|model, marks| model.inner.set(marks, 9));
    assert_eq!(views(), [1]);
    assert_eq!(lanes(visits)[0], 1, "one Build: the card's");
    assert_eq!((visits.compares(), visits.skips()), (2, 2), "its leaves");
}

/// A container reads its configuration as props: a new gap re-runs that
/// column's Measure and Place, and of the view only the Paint of the
/// leaves it moves, which draw at their new offset (the leaves keep their
/// sizes; the column keeps its size). The control: an equal gap after a
/// re-run of the screen runs none of them.
#[test]
fn a_gap_change_reruns_that_containers_measure_and_place_only() {
    let mut w = Window::new(Shape::List, vec![5]);
    let visits = w.tick();
    assert_eq!(lanes(visits), [1, 0, 0, 0], "an equal gap: Build only");
    let visits = w.edit(|model, marks| model.gap.set(marks, 8.0));
    assert_eq!(
        lanes(visits),
        [1, 1, 1, 2],
        "the screen's Build, the column's Measure and Place, and the Paint of the two leaves \
         it moved, which draw at their new offset"
    );
    let column = w.top();
    let rows: Vec<f32> = w
        .children(column)
        .iter()
        .map(|&node| w.phases.rect(node).expect("laid out")[1])
        .collect();
    assert_eq!(rows, [0.0, 18.0, 36.0], "10 tall each, 8 apart");
}

/// A flex factor is the call's: given, the leaf takes the row's free
/// width, and the next call's leaf has none (nothing carries over to it);
/// dropped at the same site, the leaf is sized by itself again.
#[test]
fn a_flex_factor_is_the_calls_not_a_setting() {
    let mut w = Window::new(Shape::Flexed, Vec::new());
    let row = w.children(w.top())[0];
    let [first, second] = w.children(row)[..] else {
        panic!("two leaves");
    };
    assert_eq!((w.width(first), w.width(second)), (10.0, 10.0));
    w.edit(|model, marks| model.flex.set(marks, Some(1)));
    assert_eq!(w.children(row), [first, second], "kept");
    assert_eq!((w.width(first), w.width(second)), (90.0, 10.0));
    w.edit(|model, marks| model.flex.set(marks, None));
    assert_eq!((w.width(first), w.width(second)), (10.0, 10.0));
}

/// A widget's flags and reserve follow its props: a rebind re-applies
/// both (`Kids::child_named` says which), a mount takes them from the
/// spec, and an equal rebind leaves them.
#[test]
fn a_rebind_reapplies_the_flags_and_reserve() {
    let mut w = Window::new(Shape::Leaf, Vec::new());
    let leaf = w.top();
    let at = |w: &Window| {
        let node = w.phases.nodes().node(leaf).expect("mounted");
        (free(node.flags()), node.reserve())
    };
    assert_eq!(at(&w), (NodeFlags::NONE, RecordReserve::NONE.glyph_run(0)));
    let wide = Leaf {
        id: 1,
        pointer: true,
        overlay: false,
        glyphs: 12,
    };
    let visits = w.edit(|model, marks| model.leaf.set(marks, wide));
    assert_eq!(w.top(), leaf, "kept");
    assert_eq!(
        at(&w),
        (NodeFlags::POINTER, RecordReserve::NONE.glyph_run(12))
    );
    assert_eq!(lanes(visits)[3], 1, "its Paint, which reads the props");
    w.tick();
    assert_eq!(
        at(&w),
        (NodeFlags::POINTER, RecordReserve::NONE.glyph_run(12))
    );
    w.edit(|model, marks| model.leaf.set(marks, Leaf::id(1)));
    assert_eq!(at(&w), (NodeFlags::NONE, RecordReserve::NONE.glyph_run(0)));
}

/// A helper that names nodes, called twice under one parent through
/// `Ui::scope`: each call's nodes keep apart and keep their ids.
#[test]
fn a_scoped_helper_called_twice_keeps_its_nodes() {
    let mut w = Window::new(Shape::Scoped, Vec::new());
    let leaves = w.children(w.top());
    assert_eq!(leaves.len(), 5);
    w.tick();
    assert_eq!(w.children(w.top()), leaves);
}

/// A scope gives its parent's seed back when it ends: a scope that an
/// `if` adds moves no node named after it, and mounts only its own.
#[test]
fn a_scope_an_if_adds_moves_no_other_node() {
    let mut w = Window::new(Shape::Scoped, Vec::new());
    let before = w.children(w.top());
    let count = w.phases.nodes().len();
    w.edit(|model, marks| model.banner.set(marks, true));
    let after = w.children(w.top());
    assert_eq!(&after[1..], &before[..], "the others kept, in order");
    assert_eq!(w.phases.nodes().len(), count + 1, "one mount");
}

/// `Ui::keyed` seeds a list item's scope with its id: the item's nodes
/// keep their ids, in their new order, on a reorder.
#[test]
fn a_keyed_scope_keeps_its_items_nodes_on_a_reorder() {
    let mut w = Window::new(Shape::Keyed, vec![1, 2]);
    let leaves = w.children(w.top());
    assert_eq!(leaves.len(), 4);
    let count = w.phases.nodes().len();
    w.edit(|model, marks| model.ids.set(marks, vec![2, 1]));
    assert_eq!(
        w.children(w.top()),
        [leaves[2], leaves[3], leaves[0], leaves[1]]
    );
    assert_eq!(w.phases.nodes().len(), count);
}

/// Two loops under one parent over the same ids: the explicit keys mix
/// in their call site, so they do not collide.
#[test]
fn two_loops_with_the_same_ids_do_not_collide() {
    let mut w = Window::new(Shape::TwoLoops, vec![1, 2]);
    let leaves = w.children(w.top());
    assert_eq!(leaves.len(), 4);
    w.edit(|model, marks| model.ids.set(marks, vec![2, 1]));
    assert_eq!(
        w.children(w.top()),
        [leaves[1], leaves[0], leaves[3], leaves[2]]
    );
}

/// A helper called twice under one parent with no scope reaches its call
/// site twice: a debug build stops, naming the site.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "was reached twice under one parent")]
fn a_site_reached_twice_stops_a_debug_build() {
    Window::new(Shape::Twice, Vec::new());
}

/// A helper that names a container, called twice with no scope: the
/// first container's nested builder keeps its own keys, so the outer one
/// still knows the first container's when the second is named, and a
/// debug build stops.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "was reached twice under one parent")]
fn a_site_reached_twice_around_a_nested_builder_stops_a_debug_build() {
    Window::new(Shape::TwiceNested, Vec::new());
}

/// An explicit key named twice from one site stops a debug build too.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "the key 7 was given twice at")]
fn a_key_named_twice_stops_a_debug_build() {
    Window::new(Shape::TwiceKeyed, Vec::new());
}

/// In a release build, a site reached twice matches by position: the two
/// nodes, and a container's children, are kept in order across a re-run.
/// The same for a helper naming a container and for an explicit key named
/// twice.
#[test]
#[cfg(not(debug_assertions))]
fn a_site_reached_twice_matches_by_position_in_release() {
    for shape in [Shape::Twice, Shape::TwiceNested, Shape::TwiceKeyed] {
        let mut w = Window::new(shape, Vec::new());
        let nodes = w.children(w.top());
        assert_eq!(nodes.len(), 2, "{shape:?}");
        let below: Vec<_> = nodes.iter().map(|&node| w.children(node)).collect();
        let count = w.phases.nodes().len();
        w.tick();
        assert_eq!(w.children(w.top()), nodes, "{shape:?}");
        let again: Vec<_> = nodes.iter().map(|&node| w.children(node)).collect();
        assert_eq!(again, below, "{shape:?}");
        assert_eq!(w.phases.nodes().len(), count, "{shape:?}: nothing mounted");
    }
}

/// A child whose type changes under its key (each pair named from one
/// call site, in a generic helper) is replaced: a new node with the new
/// spec's flags and reserve and the call's parent data, the old one
/// unmounted with its children, and a new container's children named
/// afresh under it.
#[test]
fn a_type_change_under_one_key_replaces_the_node() {
    let mut w = Window::new(Shape::Retyped, Vec::new());
    let column = w.top();
    let at = |w: &Window, node| {
        let node = w.phases.nodes().node(node).expect("mounted");
        (free(node.flags()), node.reserve())
    };
    let height = |w: &Window, node| w.phases.rect(node).expect("laid out")[3];
    let [frame, leaf] = w.children(column)[..] else {
        panic!("two children");
    };
    let inner = w.children(frame);
    assert_eq!(inner.len(), 2);
    let leafs = (NodeFlags::POINTER, RecordReserve::NONE.glyph_run(4));
    assert_eq!(at(&w, leaf), leafs);
    assert_eq!(
        height(&w, leaf),
        390.0,
        "flex 2: the column's 400 less the row's 10"
    );
    w.edit(|model, marks| model.banner.set(marks, true));
    let [padded, card] = w.children(column)[..] else {
        panic!("two children");
    };
    assert!(padded != frame && card != leaf, "both replaced");
    for old in [frame, leaf].into_iter().chain(inner.iter().copied()) {
        assert!(!w.phases.nodes().contains(old), "unmounted");
    }
    let named = w.children(padded);
    assert_eq!(named.len(), 2, "the new container's children");
    assert!(
        named.iter().all(|node| !inner.contains(node)),
        "named afresh"
    );
    assert_eq!(at(&w, card), (NodeFlags::NONE, RecordReserve::NONE));
    assert_eq!(views(), [1], "the card's own view ran");
    assert_eq!(height(&w, card), 386.0, "flex 1: 400 less the padding's 14");
    w.edit(|model, marks| model.banner.set(marks, false));
    let [_, leaf] = w.children(column)[..] else {
        panic!("two children");
    };
    assert_eq!(at(&w, leaf), leafs);
}

/// Each container call lays its children out as its name says, keys and
/// factors chain in either order, and a component is laid out where it
/// sits: a flex share or a fixed box reaches its view's nodes. A re-run
/// keeps every node.
#[test]
fn the_containers_lay_out_as_named() {
    let mut w = Window::new(Shape::Kinds, Vec::new());
    let [row, column, cornered, sized, flexed, boxed, padded] = w.children(w.top())[..] else {
        panic!("seven children");
    };
    let rect = |w: &Window, node| w.phases.rect(node).expect("laid out");
    let offsets = |w: &Window, node| {
        w.children(node)
            .iter()
            .map(|&child| [rect(w, child)[0], rect(w, child)[1]])
            .collect::<Vec<_>>()
    };
    assert_eq!(offsets(&w, row), [[0.0, 0.0], [10.0, 0.0]], "a row");
    assert_eq!(offsets(&w, column), [[0.0, 0.0], [0.0, 10.0]], "a column");
    let stack = w.children(cornered)[0];
    assert_eq!(
        rect(&w, stack)[2..],
        [40.0, 20.0],
        "the stack fills its box"
    );
    let corner = [[30.0, 10.0], [30.0, 10.0]];
    assert_eq!(offsets(&w, stack), corner, "a stack, aligned");
    let align = w.children(sized)[0];
    assert_eq!(offsets(&w, align), [[45.0, 15.0]], "centred in 100 by 40");
    let shared = w.children(flexed)[0];
    let [a, b, card] = w.children(shared)[..] else {
        panic!("three children");
    };
    assert_eq!((w.width(a), w.width(b), w.width(card)), (25.0, 25.0, 50.0));
    for leaf in w.children(card) {
        assert_eq!(w.width(leaf), 50.0, "the card's share reaches its view");
    }
    let boxed = w.children(boxed)[0];
    for leaf in w.children(boxed) {
        assert_eq!(
            rect(&w, leaf)[2..],
            [60.0, 30.0],
            "the box reaches the view"
        );
    }
    assert_eq!(offsets(&w, padded), [[5.0, 5.0]], "padded");
    assert_eq!(rect(&w, padded)[2..], [20.0, 20.0], "the padding's size");
    let count = w.phases.nodes().len();
    w.tick();
    assert_eq!(w.children(shared), [a, b, card]);
    assert_eq!(w.phases.nodes().len(), count, "nothing mounted");
}

/// A rebind whose props give another flag fixed at mount (the leaf,
/// mounted without `OVERLAY`, asks for it) stops a debug build: the node
/// would keep the flag it was mounted with. A widget keys itself by it.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "key the widget to remount")]
fn a_rebind_changing_a_flag_fixed_at_mount_stops_a_debug_build() {
    let mut w = Window::new(Shape::Mounted, Vec::new());
    w.edit(|model, marks| model.banner.set(marks, true));
    w.edit(|model, marks| model.leaf.set(marks, OVERLAID));
}

/// A rebind whose new flags the node table refuses (the leaf, mounted as
/// a nested overlay below a plain root, asks for `POINTER` in it) stops a
/// debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "the node table refused the node named at")]
fn a_refused_flags_change_stops_a_debug_build() {
    let mut w = Window::new(Shape::Mounted, Vec::new());
    w.edit(|model, marks| {
        model.leaf.set(marks, OVERLAID);
        model.banner.set(marks, true);
    });
    w.edit(|model, marks| model.leaf.set(marks, NESTED));
}

/// In a release build, a refused flags change leaves the node named: it
/// keeps its old flags and takes its new props and reserve. With the
/// `metrics` feature, the refusal is counted once.
#[test]
#[cfg(not(debug_assertions))]
fn a_refused_flags_change_keeps_the_node_in_release() {
    #[cfg(feature = "metrics")]
    let (_one, before) = counted();
    let mut w = Window::new(Shape::Mounted, Vec::new());
    w.edit(|model, marks| {
        model.leaf.set(marks, OVERLAID);
        model.banner.set(marks, true);
    });
    let column = w.top();
    let [leaf, second] = w.children(column)[..] else {
        panic!("two leaves");
    };
    w.edit(|model, marks| model.leaf.set(marks, NESTED));
    #[cfg(feature = "metrics")]
    assert_eq!(crate::metrics::refusals() - before, 1, "counted");
    w.tick();
    #[cfg(feature = "metrics")]
    assert_eq!(crate::metrics::refusals() - before, 1, "once");
    assert_eq!(w.children(column), [leaf, second], "kept");
    let node = w.phases.nodes().node(leaf).expect("mounted");
    assert_eq!(
        (
            node.flags().contains(NodeFlags::OVERLAY),
            free(node.flags()),
            node.reserve()
        ),
        (true, NodeFlags::NONE, RecordReserve::NONE.glyph_run(12))
    );
}

/// A scope whose closure unwinds gives its builder the outer seed back
/// (its drop guard), and the builder goes on naming: the view asserts the
/// seed, and its leaf is mounted.
#[test]
fn a_scope_that_unwinds_restores_the_seed() {
    let mut w = Window::new(Shape::Unwound, Vec::new());
    let leaf = w.top();
    w.tick();
    assert_eq!(w.top(), leaf, "kept");
}

/// A node the node table refuses to mount (a leaf that asks for `POINTER`
/// and `OVERLAY` below a plain root) stops a debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "the node table refused the node named at")]
fn a_refused_mount_stops_a_debug_build() {
    let mut w = Window::new(Shape::Mounted, Vec::new());
    w.edit(|model, marks| {
        model.leaf.set(marks, NESTED);
        model.banner.set(marks, true);
    });
}

/// In a release build, a refused mount names nothing: the call's siblings
/// are kept and nothing is mounted, frame after frame. With the `metrics`
/// feature, each Build's refusal is counted.
#[test]
#[cfg(not(debug_assertions))]
fn a_refused_mount_names_nothing_in_release() {
    #[cfg(feature = "metrics")]
    let (_one, before) = counted();
    let mut w = Window::new(Shape::Mounted, Vec::new());
    let column = w.top();
    let kept = w.children(column);
    let count = w.phases.nodes().len();
    w.edit(|model, marks| {
        model.leaf.set(marks, NESTED);
        model.banner.set(marks, true);
    });
    #[cfg(feature = "metrics")]
    assert_eq!(crate::metrics::refusals() - before, 1, "counted");
    assert_eq!(w.children(column), kept, "kept");
    assert_eq!(w.phases.nodes().len(), count, "nothing mounted");
    w.tick();
    #[cfg(feature = "metrics")]
    assert_eq!(crate::metrics::refusals() - before, 2, "counted again");
    assert_eq!(w.children(column), kept, "kept");
    assert_eq!(w.phases.nodes().len(), count, "nothing mounted");
    // Named again without the flags it was refused for, it mounts.
    w.edit(|model, marks| model.leaf.set(marks, Leaf::id(1)));
    #[cfg(feature = "metrics")]
    assert_eq!(crate::metrics::refusals() - before, 2, "no more");
    assert_eq!(w.children(column).len(), 2, "mounted");
}

#[test]
fn themes_root_installs_theme_look_and_exposes_component() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Tag(u32);

    impl Component for Tag {
        fn view(&self, _ui: &mut Ui<'_>) {}
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = crate::probe::THEME.install(&mut unrooted.lease());
    let root = themes.root(Tag(42));
    assert_eq!(root.look(), themes.look());
    assert_ne!(root.look(), crate::Look::BARE);
    assert_eq!(*root.component(), Tag(42));
    let phases = unrooted.root(root);
    assert_eq!(
        phases.body::<Root<Tag>>(phases.root()).map(Root::component),
        Some(&Tag(42))
    );
}

/// The controls that hold a name, or will, are not `Copy`: a name is a
/// [`crate::Text`]. Each line stops compiling, as ambiguous, once its type
/// is `Copy`.
#[test]
fn a_control_that_may_hold_a_name_is_not_copy() {
    use crate::list::List;
    use crate::{BusyBar, Glyph, GlyphKey, Icon, Led, Popup, Spinner};
    trait AmbiguousIfCopy<A> {
        fn some_item() {}
    }
    impl<T: ?Sized> AmbiguousIfCopy<()> for T {}
    impl<T: Copy> AmbiguousIfCopy<u8> for T {}
    <GlyphKey as AmbiguousIfCopy<_>>::some_item();
    <Icon<Glyph> as AmbiguousIfCopy<_>>::some_item();
    <List as AmbiguousIfCopy<_>>::some_item();
    <Popup<Model, ()> as AmbiguousIfCopy<_>>::some_item();
    <Led as AmbiguousIfCopy<_>>::some_item();
    <Spinner as AmbiguousIfCopy<_>>::some_item();
    <BusyBar as AmbiguousIfCopy<_>>::some_item();
}

/// A key keeps the name it is made with.
#[test]
fn an_icon_key_keeps_its_name() {
    use crate::{Glyph, GlyphKey};
    let named = |name: &'static str| GlyphKey::new(Glyph::Close, name, ());
    assert_eq!(named("Close"), named("Close"));
    assert_ne!(named("Close"), named("Clear"));
}
