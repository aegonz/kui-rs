//! E2a's trial (design 1.4 §5.2): a `Scroll` inside a menu pop-up, which
//! no test ran before. Sixty plain rows in a `Scroll` in a menu pop-up,
//! scrolled by the wheel: the window's records and rows equal those of a
//! fresh build opened at that offset, a press at the port's cut edges hits
//! the row drawn there and none past them, and the draws are counted (all
//! rows painted once at the opening, none at a wheel step).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{Input, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PROPS, PaintCx,
    Phases, Rd, StateId, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, DeltaFlags, FrameDelta, Paint, QuadRec, RowLocal};
use kui_types::Color;
use kui_widgets::popup::Anchor;
use kui_widgets::{
    AppRoot, Button, Component, Lay, Popover, Popup, PopupState, ScrollPortBody, ScrollState, Ui,
    Widget, WidgetProps,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1024,
    edits: 256,
    ids: 256,
};

/// The menu's rows, each this high and wide.
const ROWS: u32 = 60;
const ROW_H: f32 = 24.0;
const ROW_W: f32 = 160.0;
/// The port's height: the list is cut to it.
const PORT_H: f32 = 200.0;
/// The wheel's step: not a whole number of rows, so the port's top edge
/// cuts a row.
const WHEEL: f32 = 101.0;

kui_core::state! {
    struct Page {
        menu: Local<PopupState>,
    }
}

/// One plain row: `ROW_W` by `ROW_H`, a segment of its own painting one
/// quad as wide as its index tells, so a row out of place shows in the
/// records. It counts its paints.
#[derive(PartialEq)]
struct Row {
    index: u32,
    paints: ByPtr<Arc<AtomicU32>>,
}

struct RowBody;

impl Body for RowBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(ROW_W, ROW_H))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let row = rd.widget::<Row>();
        row.paints.fetch_add(1, Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss, reason = "an index below 60")]
        let width = 40.0 + row.index as f32;
        cx.fill_rect([0.0, 1.0, width, ROW_H - 2.0], Paint::Literal(Color::RED));
    }
}

impl Widget for Row {
    type Body = RowBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 1)).segment(SegmentSpec::default())
        }
    }

    fn make() -> RowBody {
        RowBody
    }
}

fn pressed(_cx: &mut ActionCx<'_>, _st: StateId<Page>, (): (), (): ()) {}

#[derive(PartialEq)]
struct PageView {
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    paints: ByPtr<Arc<AtomicU32>>,
}

impl Component for PageView {
    fn view(&self, ui: &mut Ui<'_>) {
        let page = ui.state(self.st);
        let menu = *ui.read(&page.menu);
        ui.column().show(|ui| {
            let Some(anchor) = ui.add(Button::new(Action::new(self.st, (), pressed))) else {
                return;
            };
            let closed = PopupState::closer(Page::menu(self.st));
            ui.popup(&menu, Popup::menu(Anchor::node(anchor), closed))
                .show(|ui| {
                    ui.popover(Popover::new()).show(|ui| {
                        ui.sized(SizedBox::fixed(Size::new(ROW_W, PORT_H)))
                            .show(|ui| {
                                ui.scroll(self.scroll).show(|ui| {
                                    ui.column().show(|ui| {
                                        for index in 0..ROWS {
                                            let row = Row {
                                                index,
                                                paints: self.paints.share(),
                                            };
                                            ui.add(row.key(u64::from(index)));
                                        }
                                    });
                                });
                            });
                    });
                });
        });
    }
}

/// The rows a window's frames wrote, as a renderer keeps them.
#[derive(Default)]
struct RowMirror {
    rows: BTreeMap<u32, RowLocal>,
}

impl RowMirror {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.rows.clear();
        }
        for &id in delta.removed_rows() {
            self.rows.remove(&id.index());
        }
        for write in delta.rows() {
            self.rows.insert(write.id.index(), write.row);
        }
    }
}

/// What the window shows: every row, and every segment's quads.
#[derive(Debug, PartialEq)]
struct Snap {
    rows: Vec<(u32, RowLocal)>,
    segments: Vec<(u32, Vec<QuadRec>)>,
}

struct Window {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    mirror: RowMirror,
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    paints: Arc<AtomicU32>,
}

impl Window {
    /// A window whose menu's list starts scrolled `y` down.
    fn new(y: f32) -> Self {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(600, 600, 1.0);
        let (themes, st, scroll) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Page {
                menu: cx.local(PopupState::new()),
            });
            let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, y));
            (themes, st, scroll)
        };
        let paints = Arc::new(AtomicU32::new(0));
        let view = PageView {
            st,
            scroll,
            paints: ByPtr::new(Arc::clone(&paints)),
        };
        let mut window = Self {
            phases: unrooted.root(AppRoot::new(themes, view)),
            delta: FrameDelta::with_capacity(DELTA),
            pending: Pending::new(),
            mirror: RowMirror::default(),
            st,
            scroll,
            paints,
        };
        window.settle();
        window
    }

    /// One frame and its re-test, as a window runs them; its visits.
    fn frame(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.mirror.apply(&self.delta);
        let visits = self.phases.visits().since(before);
        let now = Instant::now();
        self.phases.rehover(now);
        self.phases.dispatch(&mut self.pending, now);
        visits
    }

    fn settle(&mut self) {
        for _ in 0..2 {
            self.frame();
        }
    }

    /// Open the menu: its frame's visits.
    fn open(&mut self) -> Visits {
        let st = self.st;
        self.phases
            .lease()
            .update(st, |page, marks| page.menu.edit(marks, PopupState::open));
        let visits = self.frame();
        self.frame();
        visits
    }

    fn send(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, Instant::now());
    }

    fn rows(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut rows = Vec::new();
        for root in nodes.roots().iter() {
            let Some(order) = nodes.preorder(root) else {
                continue;
            };
            rows.extend(order.filter(|&node| self.phases.body::<RowBody>(node).is_some()));
        }
        rows
    }

    /// The scroll port the rows are in.
    fn port(&self, row: NodeId) -> NodeId {
        (self.phases.nodes().ancestors(row))
            .find(|&node| self.phases.body::<ScrollPortBody>(node).is_some())
            .expect("the rows are in a scroll port")
    }

    /// `node`'s origin in the window: its and its ancestors' offsets, and
    /// the offsets its ancestors give their children.
    fn origin(&self, node: NodeId) -> Point {
        let mut at = Point::new(0.0, 0.0);
        for (i, hop) in self.phases.nodes().ancestors(node).enumerate() {
            let [x, y, _, _] = self.phases.rect(hop).expect("mounted");
            at = Point::new(at.x + x, at.y + y);
            if i > 0 {
                let [dx, dy] = self.phases.child_offset(hop);
                at = Point::new(at.x + dx, at.y + dy);
            }
        }
        at
    }

    fn snap(&self) -> Snap {
        let mut delta = FrameDelta::with_capacity(DELTA);
        self.phases.replay(&mut delta);
        let mut segments: Vec<(u32, Vec<QuadRec>)> = (delta.segments().iter())
            .map(|write| {
                let quads = (delta.runs_of(write).iter())
                    .filter_map(|run| delta.run_records::<QuadRec>(run))
                    .flatten()
                    .copied()
                    .collect();
                (write.id.index(), quads)
            })
            .collect();
        segments.sort_by_key(|segment| segment.0);
        Snap {
            rows: self
                .mirror
                .rows
                .iter()
                .map(|(&id, &row)| (id, row))
                .collect(),
            segments,
        }
    }
}

const fn counts(visits: Visits) -> [u64; 5] {
    [
        visits.lane(BUILD),
        visits.lane(MEASURE),
        visits.lane(PLACE),
        visits.lane(PAINT),
        visits.lane(PROPS),
    ]
}

/// The trial: the list scrolls by the wheel in the menu's pop-up as on a
/// page, cut at the port's edges.
#[test]
fn a_scroll_in_a_menu_pop_up_scrolls_as_a_fresh_build_draws_it() {
    let mut w = Window::new(0.0);
    assert!(w.rows().is_empty(), "closed: no list");
    let opening = w.open();
    let rows = w.rows();
    assert_eq!(rows.len(), ROWS as usize, "the list is up");
    assert_eq!(
        w.paints.load(Ordering::Relaxed),
        ROWS,
        "every row painted once, those past the port too"
    );
    assert!(counts(opening)[3] >= u64::from(ROWS), "{opening:?}");

    // The wheel over the port's middle.
    let port = w.port(rows[0]);
    let top = w.origin(port);
    let inside = Point::new(top.x + 20.0, top.y + PORT_H / 2.0);
    w.send(Input::Move {
        at: inside,
        stamp: Stamp::at(Instant::now()),
    });
    w.settle();
    let paints = w.paints.load(Ordering::Relaxed);
    w.send(Input::Wheel {
        delta: Point::new(0.0, -WHEEL),
        phase: WheelPhase::None,
        stamp: Stamp::at(Instant::now()),
    });
    let step = w.frame();
    assert_eq!(
        counts(step),
        [0, 0, 0, 0, 1],
        "only the port's Props: {step:?}"
    );
    assert!(w.delta.segments().is_empty(), "no segment written");
    assert_eq!(w.delta.rows().len(), 1, "one row write: the port's");
    assert_eq!(w.paints.load(Ordering::Relaxed), paints, "no row painted");
    w.settle();
    let y = ScrollState::get_offset(&w.phases.lease(), w.scroll)[1];
    assert!((y - WHEEL).abs() < f32::EPSILON, "scrolled {y}");
    assert_eq!(w.origin(port), top, "the port stays");

    // The port's top edge cuts row 4 (96..120 at 101); its bottom edge row
    // 12 (288..312 at 301). Past either edge no row is hit, though the list
    // lies there.
    let x = top.x + 20.0;
    let hit = |w: &mut Window, y: f32| w.phases.hit(Point::new(x, y));
    let row = |content_y: f32| Some(rows[(content_y / ROW_H) as usize]);
    assert_eq!(
        hit(&mut w, top.y + 0.5),
        row(WHEEL + 0.5),
        "the cut top row"
    );
    assert_eq!(hit(&mut w, top.y + PORT_H - 0.5), row(WHEEL + PORT_H - 0.5));
    for outside in [top.y - 0.5, top.y + PORT_H + 0.5] {
        let at = hit(&mut w, outside);
        assert!(
            at.is_none_or(|node| !rows.contains(&node)),
            "{outside}: {at:?}"
        );
    }

    // A fresh window, its list opened at that offset, shows the same.
    let mut fresh = Window::new(y);
    fresh.open();
    fresh.send(Input::Move {
        at: inside,
        stamp: Stamp::at(Instant::now()),
    });
    fresh.settle();
    assert_eq!(fresh.rows(), rows, "the same nodes");
    assert_eq!(w.snap(), fresh.snap(), "incremental == fresh");
}
