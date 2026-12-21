//! A table that pins its first column (design 1.5 §3.7.1, §9 test 29):
//! while its columns overflow it, each row is two nodes, the pinned
//! column with the action keys at a fixed x and the other columns in a
//! sideways port that the head and the totals row share. A sideways scroll
//! moves three ports and paints nothing; while the columns fit, the table
//! is as one that pins nothing.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button, CursorIcon, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text, WheelPhase,
};
use kui_core::layout::{Align, Size};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::numeric::{MAX_NUM_BYTES, Num};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, EventCx, MEASURE, MeasureCx, PAINT, PLACE,
    PROPS, Phases, PlaceCx, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, QuadRec};
use kui_table::{
    Cell, Col, HoverBody, MAX_TOTALS, NavKeys, Picked, Resized, RowAct, RowAction, RowHit, RowInk,
    RowKey, Slot, SlotRowBody, Source, Table, TableBody, TableHeadBody, TableState, Tone, Totals,
    TotalsBody,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_widgets::{Component, Finish, Ui, Widget, WidgetInput, WidgetProps};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const ROW_H: f32 = 20.0;
const HEIGHT: f32 = 300.0;

/// A table this wide shows every column whole.
const WIDE: f32 = 1_200.0;

/// Rows the pool holds all of: such a table builds its rows on no resize,
/// so a frame's layout rounds count its own crossings alone.
const FEW: u32 = 10;

// ---------------------------------------------------------------------
// The rows: plain numbered items.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Item {
    id: i64,
    size: i64,
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Item>]>,
        picks: Local<Vec<Picked>>,
        hits: Local<Vec<RowHit>>,
        acts: Local<Vec<RowAct>>,
        // How many times `on_resize` fired, and the last: a fixed cell,
        // so firing allocates nothing.
        resized: Local<(u32, Option<Resized>)>,
        // The columns the table pins (none: the screen shows no table).
        pin: Local<Option<u8>>,
        // Its empty text: a change rebinds it.
        empty: Local<&'static str>,
        // Another table's state over the same rows, and whether the screen
        // shows it in the table's place (the same node takes it).
        other: TableState,
        swapped: Local<bool>,
        // The [`Outer`] the table stands in, if one, and the wheels it left
        // to that.
        outer: Local<Option<Wrap>>,
        left: Local<u32>,
    }
}

#[inline(never)]
fn item_row(state: &Shelf, key: RowKey) -> &Local<Item> {
    &state.rows[(key as usize).min(state.rows.len() - 1)]
}

/// The id in the first column, multiples of the size in the others.
fn item_cell(row: &Item, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::int(row.id), Tone::Plain),
        k => Cell::Num(Num::int(row.size * i64::from(k)), Tone::Plain),
    }
}

fn item_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, _row: &Item) -> RowInk {
    RowInk::default()
}

fn item_totals(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    match col {
        0 => Cell::Empty,
        k => Cell::Num(Num::wide(sums[0] * i128::from(k), 0), Tone::Plain),
    }
}

const TOTALS: Totals = Totals::new("All", item_totals);

fn on_pick(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), picked: Picked) {
    cx.update(st, |s, marks| {
        s.picks.edit(marks, |v| v.push(picked));
    });
}

fn on_activate(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), hit: RowHit) {
    cx.update(st, |s, marks| {
        s.hits.edit(marks, |v| v.push(hit));
    });
}

fn on_action(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), act: RowAct) {
    cx.update(st, |s, marks| {
        s.acts.edit(marks, |v| v.push(act));
    });
}

fn on_resize(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), resized: Resized) {
    cx.update(st, |s, marks| {
        s.resized.edit(marks, |(count, last)| {
            *count += 1;
            *last = Some(resized);
        });
    });
}

const fn col(id: u8, title: &'static str, chars: u8, priority: u8) -> Col {
    Col {
        id,
        title,
        chars,
        align: if id == 0 { Align::Min } else { Align::Max },
        priority,
    }
}

/// The last column in a lower tier: a table that pins nothing hides it
/// when narrow; a pinned one scrolls to it.
static COLS: [Col; 6] = [
    col(0, "ITEM", 6, 0),
    col(1, "ONE", 10, 0),
    col(2, "TWO", 10, 0),
    col(3, "THREE", 10, 0),
    col(4, "FOUR", 10, 0),
    col(5, "FIVE", 10, 1),
];

/// One key, 40 points wide: it spans `[keys_x + 6, keys_x + 46]` (a
/// cell's pad before it).
static ACTIONS: [RowAction; 1] = [RowAction {
    id: 7,
    label: "Open",
    width: 40.0,
    finish: Finish::Neutral,
    group: None,
}];
const KEY_PAD: f32 = 6.0;
const KEY_W: f32 = 40.0;

type Pick = Action<Shelf, (), Picked>;
type Hit = Action<Shelf, (), RowHit>;
type Act = Action<Shelf, (), RowAct>;
type Rsz = Action<Shelf, (), Resized>;
type Slots = SlotRowBody<Shelf, Item, Pick, Hit, Act>;
type Head = TableHeadBody<Shelf, (), Rsz>;
type Body0 = TableBody<Shelf, Item, Pick, Hit, Act, (), (), Rsz>;
type Hover = HoverBody<Shelf, Item>;
type Sums = TotalsBody<Shelf>;

#[derive(PartialEq)]
struct Screen {
    st: StateId<Shelf>,
    figures: StyleId,
    text: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let Some(pinned) = *ui.read(&ui.state(self.st).pin) else {
            return;
        };
        let empty = *ui.read(&ui.state(self.st).empty);
        let state = if *ui.read(&ui.state(self.st).swapped) {
            Shelf::other(self.st)
        } else {
            Shelf::table(self.st)
        };
        let table = Table::new(&COLS, Source::keyed(state, item_row), item_cell, item_ink)
            .styles(self.figures, self.text)
            .empty(empty)
            .row_actions(&ACTIONS)
            .resizable(true)
            .keys(NavKeys::ARROWS)
            .enter(true)
            .totals(TOTALS)
            .pinned(pinned)
            .on_pick(Action::new(self.st, (), on_pick))
            .on_activate(Action::new(self.st, (), on_activate))
            .on_action(Action::new(self.st, (), on_action))
            .on_resize(Action::new(self.st, (), on_resize));
        if let Some(wrap) = *ui.read(&ui.state(self.st).outer) {
            ui.add(Outer {
                st: self.st,
                wrap,
                first: table.pinned(0),
                table,
            });
        } else {
            ui.add(table);
        }
    }
}

/// How an [`Outer`] shows its table.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Wrap {
    /// As large as itself.
    Shown,
    /// Not measured: mounted, and hidden.
    Hidden,
    /// Mounted as one that pins nothing, then built again as the table in
    /// the same frame, before its first Measure: a container that picks
    /// what it shows by its size. The table has built twice by then, so the
    /// Build its own Measure asks for is refused until the next frame.
    Twice,
}

/// An outer sideways scroll's stand-in around the table: it takes the
/// wheels the table leaves, and counts them in the shelf.
#[derive(Clone, Copy, PartialEq)]
struct Outer<W> {
    st: StateId<Shelf>,
    wrap: Wrap,
    /// What [`Wrap::Twice`] names first.
    first: W,
    table: W,
}

struct OuterBody<W> {
    asked: std::cell::Cell<bool>,
    _table: std::marker::PhantomData<fn(W)>,
}

impl<W: Widget + Copy> Widget for Outer<W> {
    type Body = OuterBody<W>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::SCROLLS_X,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 210))
        }
    }

    fn make() -> OuterBody<W> {
        OuterBody {
            asked: std::cell::Cell::new(false),
            _table: std::marker::PhantomData,
        }
    }
}

impl<W: Widget + Copy> Body for OuterBody<W> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let outer = rd.widget::<Outer<W>>();
        let mut ui = Ui::new(cx.kids(), rd, outer.look);
        // One call site: the same node takes both.
        ui.add(if outer.wrap == Wrap::Twice && !self.asked.get() {
            outer.first
        } else {
            outer.table
        });
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let wrap = rd.widget::<Outer<W>>().wrap;
        if wrap == Wrap::Twice && !self.asked.get() {
            self.asked.set(true);
            assert!(cx.request_build(), "the frame's first round grants it");
            return c.max;
        }
        if wrap != Wrap::Hidden
            && let Some(table) = cx.first_child()
        {
            let _ = cx.measure(table, c);
        }
        c.max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(table) = cx.first_child() {
            cx.place(table, 0.0, 0.0);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Wheel { .. } = event else {
            return Handled::No;
        };
        let st = cx.widget::<Outer<W>>().expect("the outer node").st;
        cx.update(st, |s, marks| s.left.edit(marks, |left| *left += 1));
        Handled::Yes
    }
}

fn fonts() -> Arc<FontLibrary> {
    Arc::new(
        FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build(),
    )
}

fn styles() -> (DeclaredStyles, StyleId, StyleId) {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line());
    (declared, figures, text)
}

/// Build, Measure, Place and Paint visits.
fn lanes(v: kui_core::visits::Visits) -> (u64, u64, u64, u64) {
    (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT))
}

fn painted_in(delta: &FrameDelta, node: NodeId) -> bool {
    delta
        .segments()
        .iter()
        .any(|w| w.id.index() == node.index())
}

fn segment_quads(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    let Some(write) = delta
        .segments()
        .iter()
        .find(|w| w.id.index() == node.index())
    else {
        return Vec::new();
    };
    delta
        .runs_of(write)
        .iter()
        .filter_map(|run| delta.run_records::<QuadRec>(run))
        .flatten()
        .copied()
        .collect()
}

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shelf>,
    now: Instant,
    scale: f32,
    /// Kept: a queue allocates its room when made.
    pending: Pending,
}

impl Win {
    /// A table `width` points wide of `rows` rows in a 16-slot pool, at
    /// `scale`, pinning `pinned` columns.
    fn mount_at(width: f32, scale: f32, rows: u32, pinned: u8) -> Self {
        let (declared, figures, text) = styles();
        let config = Config {
            nodes: 512,
            rows: 128,
            text: Some(TextConfig::new(fonts(), declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(px(width, scale), px(HEIGHT, scale), scale);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 16, ROW_H),
                rows: (0..rows)
                    .map(|i| {
                        cx.local(Item {
                            id: i64::from(i),
                            size: 1_000 + i64::from(i),
                        })
                    })
                    .collect(),
                picks: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
                acts: cx.local(Vec::new()),
                resized: cx.local((0, None)),
                pin: cx.local(Some(pinned)),
                empty: cx.local("Nothing"),
                other: TableState::new(cx, 16, ROW_H),
                swapped: cx.local(false),
                outer: cx.local(None),
                left: cx.local(0),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..rows).map(Slot::row));
                s.other.set_rows(marks, (0..rows).map(Slot::row));
                s.table.set_totals(marks, {
                    let mut sums = [0; MAX_TOTALS];
                    sums[0] = 5;
                    sums
                });
            });
            (themes, st)
        };
        let phases = unrooted.root(themes.root(Screen { st, figures, text }));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            now: Instant::now(),
            scale,
            pending: Pending::new(),
        };
        win.frame();
        kui_table::ab::wait_for_numeric(&mut win.phases, figures);
        win.frame();
        win.frame();
        win
    }

    fn mount(width: f32, pinned: u8) -> Self {
        Self::mount_at(width, 1.0, 40, pinned)
    }

    /// A pinned table split into panes: 360 points wide, its columns
    /// overflow it.
    fn split() -> Self {
        let win = Self::mount(360.0, 1);
        assert!(win.is_split(), "the columns overflow 360 points");
        win
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    fn replay(&mut self) {
        self.delta.reset();
        self.phases.replay(&mut self.delta);
    }

    /// The table `width` points wide, then a frame.
    fn resize(&mut self, width: f32) {
        self.phases
            .set_viewport(px(width, self.scale), px(HEIGHT, self.scale), self.scale);
        self.frame();
    }

    fn update<T>(&mut self, write: impl FnOnce(&mut Shelf, &mut kui_core::phase::Marks) -> T) -> T {
        let mut out = None;
        self.phases.lease().update(self.st, |s, marks| {
            out = Some(write(s, marks));
        });
        out.expect("shelf")
    }

    fn all(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut found = Vec::new();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            found.push(node);
            if let Some(children) = nodes.children(node) {
                let kids: Vec<_> = children.iter().collect();
                stack.extend(kids.into_iter().rev());
            }
        }
        found
    }

    fn of<B: Body>(&self) -> Vec<NodeId> {
        self.all()
            .into_iter()
            .filter(|&n| self.phases.body::<B>(n).is_some())
            .collect()
    }

    fn table(&self) -> NodeId {
        self.of::<Body0>()[0]
    }

    fn is_split(&self) -> bool {
        self.phases
            .body::<Body0>(self.table())
            .expect("the table")
            .is_split()
    }

    fn parent(&self, node: NodeId) -> NodeId {
        self.phases
            .nodes()
            .node(node)
            .and_then(|n| n.parent())
            .expect("a parent")
    }

    /// The slot nodes that draw the first column: every slot while whole.
    fn pinned_slots(&self) -> Vec<NodeId> {
        self.of::<Slots>()
            .into_iter()
            .filter(|&n| self.slot_box(n, 0).is_some())
            .collect()
    }

    /// The slot nodes in the sideways port.
    fn main_slots(&self) -> Vec<NodeId> {
        self.of::<Slots>()
            .into_iter()
            .filter(|&n| self.slot_box(n, 0).is_none() && self.slot_box(n, 1).is_some())
            .collect()
    }

    fn slot_box(&self, node: NodeId, place: u8) -> Option<[f32; 2]> {
        self.phases
            .body::<Slots>(node)
            .and_then(|b| b.col_box(place))
    }

    /// The `B` node that draws the first column, and the other (none
    /// while whole).
    fn halves<B: Body>(&self, first: impl Fn(&B) -> bool) -> (NodeId, Option<NodeId>) {
        let found = self.of::<B>();
        let pinned = found
            .iter()
            .copied()
            .find(|&n| self.phases.body::<B>(n).is_some_and(&first))
            .expect("a pinned half");
        (pinned, found.into_iter().find(|&n| n != pinned))
    }

    /// The heads.
    fn heads(&self) -> (NodeId, Option<NodeId>) {
        self.halves::<Head>(|b| b.col_box(0).is_some())
    }

    fn head_box(&self, node: NodeId, place: u8) -> Option<[f32; 2]> {
        self.phases
            .body::<Head>(node)
            .and_then(|b| b.col_box(place))
    }

    /// Where the keys begin, as the pinned head laid them out.
    fn keys_x(&self) -> f32 {
        let (head, _) = self.heads();
        self.phases.body::<Head>(head).expect("the head").keys_x()
    }

    /// The totals rows.
    fn totals(&self) -> (NodeId, Option<NodeId>) {
        self.halves::<Sums>(|b| b.col_box(0).is_some())
    }

    /// The three sideways ports: the head's, the rows' and the totals
    /// row's.
    fn ports(&self) -> [NodeId; 3] {
        let (_, head) = self.heads();
        let (_, totals) = self.totals();
        let main = self.main_slots()[0];
        [
            self.parent(head.expect("the scrolled head")),
            self.parent(self.parent(main)),
            self.parent(totals.expect("the scrolled totals")),
        ]
    }

    /// `node`'s origin in the window, its ancestors' child offsets
    /// included: where it draws and takes hits.
    fn origin(&self, node: NodeId) -> [f32; 2] {
        let nodes = self.phases.nodes();
        let mut at = [0.0, 0.0];
        let mut cur = Some(node);
        while let Some(id) = cur {
            let rect = self.phases.rect(id).expect("mounted");
            at[0] += rect[0];
            at[1] += rect[1];
            cur = nodes.node(id).and_then(|n| n.parent());
            if let Some(up) = cur {
                let [dx, dy] = self.phases.child_offset(up);
                at[0] += dx;
                at[1] += dy;
            }
        }
        at
    }

    fn sideways(&mut self) -> f32 {
        let lease = self.phases.lease();
        lease.state(self.st).expect("shelf").table.sideways(&lease)
    }

    fn set_sideways(&mut self, x: f32) -> bool {
        self.update(|s, marks| s.table.set_sideways(marks, x))
    }

    fn extent(&mut self) -> kui_widgets::ScrollExtent {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("shelf")
            .table
            .sideways_extent(&lease)
    }

    /// The most the other columns scroll: their width past the port's.
    fn max_x(&mut self) -> f32 {
        let e = self.extent();
        (e.content.width - e.viewport.width).max(0.0)
    }

    fn send(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, self.now);
    }

    /// A second's pause: the next press starts a click of its own.
    fn pause(&mut self) {
        self.now += Duration::from_secs(1);
    }

    /// A double click at `at`, after a pause.
    fn double_click(&mut self, at: Point) {
        self.pause();
        self.click(at);
        self.click(at);
    }

    fn stamp(&mut self) -> Stamp {
        self.now += Duration::from_millis(16);
        Stamp::at(self.now)
    }

    fn move_to(&mut self, at: Point) {
        let stamp = self.stamp();
        self.send(Input::Move { at, stamp });
    }

    fn down(&mut self, at: Point) {
        let (button, modifiers, stamp) = (Button::Primary, Modifiers::NONE, self.stamp());
        self.send(Input::Down {
            button,
            at,
            modifiers,
            stamp,
        });
    }

    fn up(&mut self, at: Point) {
        let (button, modifiers, stamp) = (Button::Primary, Modifiers::NONE, self.stamp());
        self.send(Input::Up {
            button,
            at,
            modifiers,
            stamp,
        });
    }

    fn click(&mut self, at: Point) {
        self.move_to(at);
        self.down(at);
        self.up(at);
    }

    fn wheel(&mut self, dx: f32, dy: f32, phase: WheelPhase) {
        let stamp = self.stamp();
        self.send(Input::Wheel {
            delta: Point::new(dx, dy),
            phase,
            stamp,
        });
    }

    fn key(&mut self, key: NamedKey) {
        for pressed in [true, false] {
            let stamp = self.stamp();
            self.send(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: Text::EMPTY,
                command: None,
                stamp,
            });
        }
    }

    /// The y of row `row`'s middle in the window, the rows unscrolled.
    fn row_y(&self, row: u32) -> f32 {
        let (head, _) = self.heads();
        let head_h = self.phases.rect(head).expect("the head")[3];
        #[expect(clippy::cast_precision_loss, reason = "a few rows")]
        let y = head_h + (row as f32 + 0.5) * ROW_H;
        y
    }

    /// The window x of the middle of column `place` in a slot of the
    /// sideways port, from the port's place and the offset asked: not
    /// from the child offsets the table set.
    fn main_x(&mut self, place: u8) -> f32 {
        let [_, body, _] = self.ports();
        let port_x = self.phases.abs_rect(body).expect("the port")[0];
        let [x0, x1] = self
            .slot_box(self.main_slots()[0], place)
            .expect("a scrolled column");
        port_x - self.sideways() + 0.5 * (x0 + x1)
    }

    /// How far down the rows are scrolled: the row at the top and the
    /// points past it.
    fn down_by(&mut self) -> (u32, f32) {
        let lease = self.phases.lease();
        let pos = lease.state(self.st).expect("shelf").table.pos(&lease);
        (pos.row, pos.within)
    }

    /// A list the actions wrote.
    fn fired<T: Clone>(&mut self, list: impl Fn(&Shelf) -> &Local<Vec<T>>) -> Vec<T> {
        let lease = self.phases.lease();
        list(lease.state(self.st).expect("shelf"))
            .get(&lease)
            .clone()
    }

    fn hits(&mut self) -> Vec<RowHit> {
        self.fired(|s| &s.hits)
    }

    /// The y of the hover's row fill, from a full replay: `None` while no
    /// row is hovered.
    fn hover_y(&mut self) -> Option<f32> {
        self.replay();
        let hover = self.of::<Hover>()[0];
        let quads = segment_quads(&self.delta, hover);
        quads.first().map(|q| q.rect[1])
    }

    /// The table pinning `pin` columns, or none shown (`None`: it
    /// unmounts), then a frame.
    fn show(&mut self, pin: Option<u8>) {
        self.update(|s, marks| s.pin.set(marks, pin));
        self.frame();
    }

    /// The table over the shelf's other table state (`true`) or its own,
    /// then a frame.
    fn swap(&mut self, other: bool) {
        self.update(|s, marks| s.swapped.set(marks, other));
        self.frame();
    }

    /// The table in an [`Outer`], then a frame.
    fn wrap(&mut self, wrap: Wrap) {
        self.update(|s, marks| s.outer.set(marks, Some(wrap)));
        self.frame();
    }

    /// The wheels the table left to the [`Outer`].
    fn left(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("shelf").left.get(&lease)
    }

    /// The table's empty text `text` (a rebind), then a frame.
    fn set_empty(&mut self, text: &'static str) {
        self.update(|s, marks| s.empty.set(marks, text));
        self.frame();
    }

    /// Whether the table node scrolls sideways: a sideways wheel sequence
    /// begun at its edge stays with it.
    fn scrolls_x(&self) -> bool {
        self.phases
            .nodes()
            .node(self.table())
            .expect("the table")
            .flags()
            .contains(NodeFlags::SCROLLS_X)
    }

    /// The width of its own the column whose id is `id` has (`0` for
    /// none). [`COLS`]' ids are their places.
    fn width(&mut self, id: u8) -> u16 {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("shelf")
            .table
            .column_width(&lease, id)
            .unwrap_or(0)
    }

    /// The column whose id is `id` `width` points wide, as a resize writes
    /// it.
    fn set_width(&mut self, id: u8, width: u16) {
        self.update(|s, marks| s.table.set_column_width(marks, id, Some(width)));
    }

    /// How many times `on_resize` fired, and the last.
    fn resized(&mut self) -> (u32, Option<Resized>) {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("shelf").resized.get(&lease)
    }
}

/// Points at `scale`, as whole device pixels.
fn px(points: f32, scale: f32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a window's size"
    )]
    let px = (points * scale).round() as u32;
    px
}

// ---------------------------------------------------------------------
// The panes.

/// Test 29: a sideways scroll moves the other columns, not the pinned
/// column or the action keys. It runs the three ports' Props, writes their
/// three rows and paints nothing.
///
/// Breaks if the pinned column draws inside the sideways port, or the
/// offset is applied in Paint.
#[test]
fn pinned_column_stays() {
    let mut win = Win::split();
    for &slot in &win.main_slots() {
        assert_eq!(
            win.slot_box(slot, 0),
            None,
            "no scrolled slot draws column 0"
        );
        assert!(win.slot_box(slot, 5).is_some(), "no tier hides column 5");
    }
    let pinned: Vec<_> = win.pinned_slots();
    let main: Vec<_> = win.main_slots();
    assert_eq!(pinned.len(), main.len(), "two halves a row");
    let pinned_at: Vec<_> = pinned.iter().map(|&n| win.origin(n)).collect();
    let main_at: Vec<_> = main.iter().map(|&n| win.origin(n)).collect();
    let keys_x = win.keys_x();
    let max = win.max_x();
    assert!(max > 40.0, "the other columns overflow by {max}");

    let before = win.phases.visits();
    assert!(win.set_sideways(30.0));
    win.frame();
    let v = win.phases.visits().since(before);
    assert_eq!(lanes(v), (0, 0, 0, 0), "a sideways scroll paints nothing");
    assert_eq!(v.lane(PROPS), 3, "the three ports move");
    assert_eq!(win.delta.rows().len(), 3, "three translation rows");
    for w in win.delta.rows() {
        assert_eq!(w.row.affine[2][0], -30.0, "each moves the columns back 30");
    }
    assert_eq!(win.sideways(), 30.0);
    for (&n, &at) in pinned.iter().zip(&pinned_at) {
        assert_eq!(win.origin(n), at, "a pinned slot stays");
    }
    for (&n, &at) in main.iter().zip(&main_at) {
        assert_eq!(
            win.origin(n),
            [at[0] - 30.0, at[1]],
            "a scrolled slot moves"
        );
    }
    assert_eq!(win.keys_x(), keys_x, "the keys stay");
    for port in win.ports() {
        assert_eq!(win.phases.child_offset(port), [-30.0, 0.0]);
    }
}

/// While its columns fit, a pinned table is one that pins nothing: the
/// same nodes, reading the same cells in every lane; a tick repaints one
/// node.
///
/// Breaks if a table whose columns fit mounts or reads anything for the
/// panes, whether a resize drag holds them among it.
#[test]
fn fits_mounts_no_panes() {
    let mut plain = Win::mount(WIDE, 0);
    let mut pinned = Win::mount(WIDE, 1);
    assert!(!pinned.is_split());
    assert!(pinned.main_slots().is_empty(), "no scrolled slot");
    let a = plain.all();
    let b = pinned.all();
    assert_eq!(a.len(), b.len(), "the same nodes");
    for (&x, &y) in a.iter().zip(&b) {
        for lane in [BUILD, MEASURE, PLACE, PAINT, PROPS] {
            let rx: Vec<u32> = plain.phases.reads(x, lane).collect();
            let ry: Vec<u32> = pinned.phases.reads(y, lane).collect();
            assert_eq!(rx, ry, "a node's reads in lane {lane}");
        }
    }
    // Control: split, its Measure reads the hold.
    let measure_reads = |win: &Win| win.phases.reads(win.table(), MEASURE).count();
    let whole = measure_reads(&pinned);
    let split = Win::split();
    assert_eq!(measure_reads(&split), whole + 1, "the drag's hold");
    for win in [&mut plain, &mut pinned] {
        let before = win.phases.visits();
        win.update(|s, marks| {
            s.rows[2].edit(marks, |p| p.size += 1);
        });
        win.frame();
        let v = win.phases.visits().since(before);
        assert_eq!(lanes(v), (0, 0, 0, 1), "a tick repaints one node");
        assert_eq!(v.lane(PROPS), 0);
    }
}

/// A table that narrows past its columns splits in one frame, with one
/// layout round more; a steady frame then does nothing, and a further
/// narrowing builds nothing. Widened again, it goes back to whole once.
/// (Its rows fit its pool: past it, the rows build on any resize, which
/// takes a round of its own.)
///
/// Breaks if a split table does not keep its shape (it builds every
/// frame).
#[test]
fn overflow_crossing_builds_once() {
    let mut win = Win::mount_at(WIDE, 1.0, FEW, 1);
    let before = win.phases.visits();
    win.resize(360.0);
    assert!(win.is_split());
    assert_eq!(win.phases.visits().since(before).rounds(), 1, "one rebuild");
    for width in [360.0, 340.0] {
        let before = win.phases.visits();
        win.resize(width);
        let v = win.phases.visits().since(before);
        assert_eq!((v.lane(BUILD), v.rounds()), (0, 0), "split at {width}");
        assert!(win.is_split());
    }
    let before = win.phases.visits();
    win.resize(WIDE);
    assert!(!win.is_split());
    assert!(win.main_slots().is_empty());
    assert_eq!(win.phases.visits().since(before).rounds(), 1, "one rebuild");
    let before = win.phases.visits();
    win.frame();
    assert_eq!(lanes(win.phases.visits().since(before)), (0, 0, 0, 0));
}

/// The columns' width with the keys, as a whole table lays them out.
fn natural_width() -> f32 {
    let win = Win::mount(WIDE, 1);
    let (head, _) = win.heads();
    let width = win.phases.rect(win.table()).expect("the table")[2];
    let last = win.head_box(head, 5).expect("the last column")[1];
    last + (width - win.keys_x())
}

/// A split table goes back to whole only once its columns fit with 2
/// points to spare: a width about the edge does not rebuild each frame.
///
/// Breaks if the split has no slack.
#[test]
fn a_split_keeps_two_points_of_slack() {
    let natural = natural_width();
    let fits = natural.floor() + 1.0;
    let mut win = Win::mount_at(WIDE, 1.0, FEW, 1);
    win.resize(fits);
    assert!(!win.is_split(), "{natural} fits {fits}");
    win.resize(natural.floor() - 1.0);
    assert!(win.is_split(), "{natural} overflows");
    let before = win.phases.visits();
    win.resize(fits);
    assert!(win.is_split(), "within the slack it stays split");
    assert_eq!(win.phases.visits().since(before).rounds(), 0);
    win.resize(natural.ceil() + 2.0);
    assert!(!win.is_split(), "past the slack it goes whole");
}

/// A tick of a row in a split table repaints its two halves, and nothing
/// else.
///
/// Breaks if a half reads what the other's tick writes, or the tick
/// reaches layout.
#[test]
fn split_tick_paints_two() {
    let mut win = Win::split();
    let before = win.phases.visits();
    // A change both halves draw: a half that draws what it drew before
    // writes no records.
    win.update(|s, marks| {
        s.rows[2].edit(marks, |p| {
            p.id += 100;
            p.size += 1;
        });
    });
    win.frame();
    let v = win.phases.visits().since(before);
    assert_eq!(lanes(v), (0, 0, 0, 2), "a tick repaints both halves");
    assert_eq!(v.lane(PROPS), 0);
    let y = win.origin(win.pinned_slots()[2])[1];
    for half in [win.pinned_slots(), win.main_slots()] {
        let painted: Vec<_> = half
            .into_iter()
            .filter(|&n| painted_in(&win.delta, n))
            .collect();
        assert_eq!(painted.len(), 1, "one slot a half");
        assert_eq!(win.origin(painted[0])[1], y, "row 2's");
    }
}

/// A press over the scrolled columns lands in the column under the
/// pointer, wherever the sideways scroll is; one over the pinned column
/// lands there.
///
/// Breaks if the port's hit offset does not follow its translation.
#[test]
fn press_hits_column_under_pointer() {
    let mut win = Win::split();
    let y = win.row_y(3);
    let [_, body, _] = win.ports();
    let [port_x, _, port_w, _] = win.phases.abs_rect(body).expect("the port");
    for x in [0.0, 25.0, win.max_x()] {
        win.set_sideways(x);
        win.frame();
        let mut shown = 0;
        for place in 1_u8..6 {
            let at = Point::new(win.main_x(place), y);
            // Only a column whose middle the port shows.
            if at.x < port_x + 1.0 || at.x > port_x + port_w - 1.0 {
                continue;
            }
            shown += 1;
            win.double_click(at);
            win.frame();
            let hit = *win.hits().last().expect("a double click activates");
            assert_eq!((hit.key, hit.col), (3, place), "column {place} at x {x}");
        }
        assert!(shown >= 2, "the port shows {shown} columns at x {x}");
    }
    // The pinned column, at the start of the row.
    win.double_click(Point::new(10.0, y));
    win.frame();
    let hit = *win.hits().last().expect("a double click activates");
    assert_eq!((hit.key, hit.col), (3, 0));
    assert!(
        !win.fired(|s| &s.picks).is_empty(),
        "the presses picked the row"
    );
}

/// The pointer that crosses from a row's pinned half to its scrolled one
/// keeps the hover on that row: the hover node paints once at most, and
/// moving on within the scrolled half paints it no more.
///
/// Breaks if the scrolled half takes no hover.
#[test]
fn hover_crosses_pinned_edge() {
    let mut win = Win::split();
    let y = win.row_y(4);
    win.move_to(Point::new(10.0, y));
    win.frame();
    let row_y = win.hover_y().expect("the pinned half hovers its row");
    let hover = win.of::<Hover>()[0];
    let x = win.main_x(2);
    win.move_to(Point::new(x, y));
    win.frame();
    let mut paints = u32::from(painted_in(&win.delta, hover));
    win.move_to(Point::new(x + 4.0, y));
    win.frame();
    paints += u32::from(painted_in(&win.delta, hover));
    assert!(paints <= 1, "the hover paints once at most");
    assert_eq!(win.hover_y(), Some(row_y), "the row stays hovered");
    let under = win
        .phases
        .hovered()
        .last()
        .expect("a node under the pointer");
    assert!(win.main_slots().contains(&under), "the scrolled half");
}

/// A sideways scroll under a resting pointer keeps the hover on its row:
/// the host's re-test after the frame finds the same row's scrolled half.
///
/// Breaks if the scrolled slots move without their hit offset.
#[test]
fn sideways_scroll_keeps_the_resting_hover() {
    let mut win = Win::split();
    let y = win.row_y(5);
    let at = Point::new(win.main_x(2), y);
    win.move_to(at);
    win.frame();
    let row_y = win.hover_y().expect("hovered");
    let hover = win.of::<Hover>()[0];
    win.wheel(-12.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(win.sideways(), 12.0);
    win.now += Duration::from_millis(16);
    win.phases.rehover(win.now);
    win.frame();
    assert!(!painted_in(&win.delta, hover), "the hover does not move");
    assert_eq!(win.hover_y(), Some(row_y));
}

/// The action keys stay at the right of the row however far the columns
/// scroll, and a press on one fires its action.
///
/// Breaks if the keys are drawn in the scrolled half.
#[test]
fn action_keys_stay_right() {
    let mut win = Win::split();
    let width = win.phases.rect(win.table()).expect("the table")[2];
    let keys_x = win.keys_x();
    assert!(keys_x + KEY_PAD + KEY_W < width, "the key is in the table");
    let max = win.max_x();
    let y = win.row_y(1);
    for x in [0.0, max] {
        win.set_sideways(x);
        win.frame();
        assert_eq!(win.keys_x(), keys_x);
        win.pause();
        win.click(Point::new(keys_x + KEY_PAD + 0.5 * KEY_W, y));
        win.frame();
    }
    let acts = win.fired(|s| &s.acts);
    assert_eq!(acts.len(), 2, "a press on the key fires it: {acts:?}");
    assert!(acts.iter().all(|a| (a.key, a.action) == (1, 7)));
}

/// A sideways wheel over the rows passes their own (downward) scroll and
/// reaches the table, which moves the other columns, clamped to their
/// width: a wheel past either end stops there.
///
/// Breaks if the offset is not clamped.
#[test]
fn sideways_wheel_clamps_and_bubbles() {
    let mut win = Win::split();
    let max = win.max_x();
    let at = Point::new(win.main_x(2), win.row_y(2));
    win.move_to(at);
    win.wheel(-25.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(win.sideways(), 25.0);
    win.wheel(-100_000.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(win.sideways(), max, "clamped at the end");
    win.wheel(100_000.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(win.sideways(), 0.0, "clamped at the start");
    // Asked past the end, drawn at it.
    win.set_sideways(1.0e6);
    win.frame();
    assert_eq!(win.sideways(), max);
    // Drawn on whole pixels.
    assert_eq!(
        win.phases.child_offset(win.ports()[1]),
        [(-max).round(), 0.0]
    );
}

/// A wheel sequence keeps the axis its first moving wheel took: a sideways
/// start begun at the edge stays sideways, and a downward one stays down,
/// though later wheels lean the other way.
///
/// Breaks if each wheel picks its own axis.
#[test]
fn sideways_wheel_clamps_at_the_edges() {
    let mut win = Win::split();
    let at = Point::new(win.main_x(2), win.row_y(2));
    win.move_to(at);
    // Sideways, begun at the start's edge (toward it: nothing moves).
    win.wheel(0.0, 0.0, WheelPhase::Began);
    win.wheel(8.0, 0.0, WheelPhase::Changed);
    win.wheel(-10.0, -6.0, WheelPhase::Changed);
    win.wheel(-1.0, -9.0, WheelPhase::Changed);
    win.wheel(0.0, 0.0, WheelPhase::Ended);
    win.frame();
    assert_eq!(win.sideways(), 11.0, "the sequence moves sideways alone");
    assert_eq!(win.down_by(), (0, 0.0), "and not down");
    // Down, then leaning sideways.
    win.wheel(0.0, 0.0, WheelPhase::Began);
    win.wheel(0.0, -10.0, WheelPhase::Changed);
    win.wheel(-12.0, -2.0, WheelPhase::Changed);
    win.wheel(0.0, 0.0, WheelPhase::Ended);
    win.wheel(-30.0, -3.0, WheelPhase::MomentumBegan);
    win.wheel(0.0, 0.0, WheelPhase::MomentumEnded);
    win.frame();
    assert_eq!(win.sideways(), 11.0, "a downward sequence leaves x");
    assert_ne!(win.down_by(), (0, 0.0), "it moved down");
}

/// Over the head the table takes a wheel itself (the rows' scroll is not
/// on its path): a sequence that begins down keeps down through a
/// sideways lean, its lift and momentum that leans sideways too.
///
/// Breaks if momentum after a lift opens a lock of its own.
#[test]
fn a_head_wheel_keeps_its_axis_through_momentum() {
    let mut win = Win::split();
    win.move_to(Point::new(10.0, 0.5 * ROW_H));
    win.wheel(0.0, 0.0, WheelPhase::Began);
    win.wheel(0.0, -10.0, WheelPhase::Changed);
    win.wheel(-12.0, -2.0, WheelPhase::Changed);
    win.wheel(0.0, 0.0, WheelPhase::Ended);
    win.wheel(-30.0, -3.0, WheelPhase::MomentumBegan);
    win.wheel(-30.0, -1.0, WheelPhase::Momentum);
    win.wheel(0.0, 0.0, WheelPhase::MomentumEnded);
    win.frame();
    assert_eq!(win.sideways(), 0.0, "the sequence leaves x");
    assert_eq!(win.down_by(), (0, 16.0), "it moved down by its dy alone");
}

/// A fingers' wheel that comes after a sequence lifted with no momentum
/// opens a lock of its own, though no `Began` reached the table first (it
/// went to a leaf that unmounted): a sideways one moves sideways.
///
/// Breaks if a lifted lock outlives its sequence.
#[test]
fn a_lifted_lock_opens_on_the_next_wheel() {
    let mut win = Win::split();
    win.move_to(Point::new(10.0, 0.5 * ROW_H));
    win.wheel(0.0, 0.0, WheelPhase::Began);
    win.wheel(0.0, -10.0, WheelPhase::Changed);
    win.wheel(0.0, 0.0, WheelPhase::Ended);
    win.frame();
    assert_eq!(win.down_by(), (0, 10.0), "control: down");
    win.wheel(-12.0, 0.0, WheelPhase::Changed);
    win.wheel(-6.0, -1.0, WheelPhase::Changed);
    win.wheel(0.0, 0.0, WheelPhase::Ended);
    win.frame();
    assert_eq!(win.sideways(), 18.0, "the next sequence moves sideways");
    assert_eq!(win.down_by(), (0, 10.0), "and not down");
}

/// The head's and the totals row's columns line up with the rows' at any
/// offset, also at a fractional scale where the offset snaps to device
/// pixels.
///
/// Breaks if one port snaps apart from the others.
#[test]
fn head_and_totals_follow_body() {
    for scale in [1.0, 1.5] {
        let mut win = Win::mount_at(360.0, scale, 40, 1);
        assert!(win.is_split());
        for x in [0.0, 10.3, 33.7] {
            win.set_sideways(x);
            win.frame();
            let ports = win.ports();
            let offsets = ports.map(|p| win.phases.child_offset(p));
            assert_eq!(offsets[0], offsets[1], "head and rows at {x}, x{scale}");
            assert_eq!(offsets[2], offsets[1], "totals and rows at {x}, x{scale}");
            let snapped = offsets[1][0] * scale;
            assert_eq!(snapped, snapped.round(), "on device pixels");
            let xs = ports.map(|p| win.phases.abs_rect(p).expect("a port")[0]);
            assert_eq!(xs[0], xs[1]);
            assert_eq!(xs[2], xs[1]);
            let (_, head) = win.heads();
            let (_, totals) = win.totals();
            let main = win.main_slots()[0];
            for place in 1..6 {
                let row = win.slot_box(main, place);
                assert_eq!(win.head_box(head.expect("head"), place), row);
                let sum = win
                    .phases
                    .body::<Sums>(totals.expect("totals"))
                    .and_then(|b| b.col_box(place));
                assert_eq!(sum, row);
            }
        }
    }
}

/// Each port clips its pane to its own box: the head's and the totals
/// row's a row tall, the rows' as tall as their viewport.
///
/// Breaks if the head's and the totals row's ports clip to the rows'.
#[test]
fn each_port_clips_to_its_own_box() {
    let mut win = Win::split();
    assert!(win.set_sideways(30.0));
    win.frame();
    let by_height = |a: &[f32; 2], b: &[f32; 2]| a[1].total_cmp(&b[1]);
    let mut clips: Vec<[f32; 2]> = win
        .delta
        .rows()
        .iter()
        .map(|w| [w.row.params[2], w.row.params[3]])
        .collect();
    clips.sort_by(by_height);
    let mut boxes: Vec<[f32; 2]> = win
        .ports()
        .iter()
        .map(|&port| {
            let rect = win.phases.rect(port).expect("a port");
            [rect[2], rect[3]]
        })
        .collect();
    boxes.sort_by(by_height);
    assert_eq!(clips, boxes, "each clip is its port's box");
    assert_eq!([boxes[0][1], boxes[1][1]], [ROW_H, ROW_H], "two a row tall");
    assert!(boxes[2][1] > ROW_H, "the rows' viewport");
}

/// The totals row reserves the widest sum a column can draw, a grouped
/// `i128`: `MAX_NUM_BYTES` glyphs each (a pinned table's other columns
/// widen with no cap, so such a figure fits its track).
///
/// Breaks if a totals column reserves less than the widest figure.
#[test]
fn totals_reserve_the_widest_sum() {
    let win = Win::split();
    let (pinned, main) = win.totals();
    let glyphs = |node: NodeId| {
        win.phases
            .nodes()
            .node(node)
            .expect("mounted")
            .reserve()
            .glyphs()
    };
    let widest = u32::try_from(MAX_NUM_BYTES).expect("a small number");
    assert!(glyphs(pinned) >= widest, "the pinned column's");
    assert!(
        glyphs(main.expect("the scrolled totals")) >= 5 * widest,
        "the five others'"
    );
}

/// Only the rows' port publishes what the sideways scroll spans: the
/// other columns' width and the rows' port.
///
/// Breaks if another port publishes its own.
#[test]
fn the_rows_port_owns_the_extent() {
    let mut win = Win::split();
    let [_, body, _] = win.ports();
    let rect = win.phases.rect(body).expect("the port");
    let pane = win
        .phases
        .rect(win.parent(win.main_slots()[0]))
        .expect("pane");
    let e = win.extent();
    assert_eq!((e.viewport.width, e.viewport.height), (rect[2], rect[3]));
    assert_eq!(e.content.width, pane[2]);
}

/// The offset clamps in the frame a column narrows or the table widens,
/// and goes back to 0 when the table goes back to whole.
///
/// Breaks if a narrower extent leaves the offset past its end, or a whole
/// table keeps the offset.
#[test]
fn sideways_clamps_and_resets() {
    let mut win = Win::split();
    let max = win.max_x();
    win.set_sideways(max);
    win.frame();
    win.set_width(3, 40);
    win.frame();
    let narrower = win.max_x();
    assert!(narrower < max, "a narrower column scrolls less");
    assert_eq!(win.sideways(), narrower, "clamped in the frame");
    assert_eq!(
        win.phases.child_offset(win.ports()[1]),
        [(-narrower).round(), 0.0]
    );
    win.resize(WIDE);
    assert!(!win.is_split());
    assert_eq!(win.sideways(), 0.0, "whole: back to the start");
    win.resize(360.0);
    assert!(win.is_split());
    assert_eq!(win.sideways(), 0.0, "split again from the start");
    assert_eq!(win.phases.child_offset(win.ports()[1]), [0.0, 0.0]);
}

/// A table whose columns fit holds the offset at 0: asked to scroll
/// sideways while whole (or while it pins nothing), it stores nothing and
/// splits at the start.
///
/// Breaks if a whole table keeps an offset for its next split.
#[test]
fn a_whole_table_stores_no_offset() {
    let mut plain = Win::mount(360.0, 0);
    assert!(!plain.set_sideways(40.0), "a table that pins nothing");
    let mut win = Win::mount(WIDE, 1);
    assert!(!win.is_split());
    assert!(!win.set_sideways(40.0), "nothing to scroll: nothing stored");
    win.frame();
    assert_eq!(win.sideways(), 0.0);
    win.resize(360.0);
    assert!(win.is_split());
    assert_eq!(win.sideways(), 0.0, "split at the start");
    assert_eq!(win.phases.child_offset(win.ports()[1]), [0.0, 0.0]);
    assert!(win.set_sideways(40.0), "control: split, it stores one");
    win.frame();
    assert_eq!(win.sideways(), 40.0);
}

/// Flipping `pinned` on a mounted table, both ways. Unpinned, it drops the
/// panes, the sideways flag and the offset; pinned again, it splits from
/// the start with the flag back. A rebind while split keeps the flag, and
/// a whole pinned table has none: it has nothing to scroll sideways, so an
/// outer scroll keeps a sideways sequence begun over it.
///
/// Breaks if the flag outlives the panes, or a rebind drops it.
#[test]
fn flipping_pinned_on_a_mounted_table() {
    let mut win = Win::split();
    assert!(win.scrolls_x(), "split: the sideways flag");
    assert!(win.set_sideways(40.0));
    win.frame();
    assert_eq!(win.sideways(), 40.0);

    win.show(Some(0));
    assert!(!win.is_split());
    assert!(win.main_slots().is_empty(), "no panes");
    assert!(!win.scrolls_x(), "no flag");

    win.show(Some(1));
    assert!(win.is_split());
    assert!(win.scrolls_x(), "the flag again");
    assert_eq!(win.sideways(), 0.0, "split again from the start");
    assert_eq!(win.phases.child_offset(win.ports()[1]), [0.0, 0.0]);

    win.set_empty("None");
    assert!(win.is_split());
    assert!(win.scrolls_x(), "a rebind keeps it");

    win.resize(WIDE);
    assert!(!win.is_split());
    assert!(!win.scrolls_x(), "whole: no flag");
    win.set_empty("Nothing");
    assert!(!win.scrolls_x(), "nor after a rebind");
    win.resize(360.0);
    assert!(win.scrolls_x(), "split: the flag");
}

/// A resize drag on a split table costs the window, not the rows: a step
/// of it lays out and paints as much with 4,000 rows as with 40 (the
/// pool's slots, each half once), and builds nothing.
///
/// Breaks if the drag lays out every row or rebuilds.
#[test]
fn split_resize_window_bounded() {
    let steps = |rows: u32| {
        let mut win = Win::mount_at(360.0, 1.0, rows, 1);
        assert!(win.is_split());
        let (_, head) = win.heads();
        let head = head.expect("the scrolled head");
        let edge = win.origin(head)[0] + win.head_box(head, 3).expect("column 3")[1];
        let y = 0.5 * ROW_H;
        win.move_to(Point::new(edge, y));
        win.down(Point::new(edge, y));
        let mut costs = Vec::new();
        for step in 1..=4_u8 {
            let before = win.phases.visits();
            win.move_to(Point::new(edge + 5.0 * f32::from(step), y));
            win.frame();
            let v = win.phases.visits().since(before);
            assert_eq!(v.lane(BUILD), 0, "a drag builds nothing");
            costs.push(lanes(v));
        }
        win.up(Point::new(edge + 20.0, y));
        win.frame();
        assert!(win.is_split());
        costs
    };
    let few = steps(40);
    assert_eq!(steps(4_000), few, "the same with a hundred times the rows");
    assert!(few.iter().all(|c| c.1 < 2 * 16 + 32), "measures {few:?}");
}

/// A drag that takes a whole table's columns past its width splits it as
/// they overflow, during the drag and in one rebuild, so no column is
/// pushed under the action keys: the head that holds the pointer stays (it
/// lays out the pinned column now), the moves after go on writing the
/// dragged column's width, and the up fires once. One that brings a split
/// table's columns back inside keeps it split until the pointer goes up
/// (the scrolled head that holds the pointer would go with the panes).
///
/// Breaks if a drag holds a whole table whole, or lets a split one go
/// whole before its up.
#[test]
fn a_drag_splits_as_it_overflows_and_holds_a_split_until_up() {
    let natural = natural_width();
    let mut win = Win::mount_at(WIDE, 1.0, FEW, 1);
    win.resize(natural + 8.0);
    assert!(!win.is_split());
    let (head, _) = win.heads();
    let [x0, edge] = win.head_box(head, 2).expect("column 2");
    let start = (edge - x0).ceil() as u16;
    let y = 0.5 * ROW_H;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge + 60.0, y));
    let before = win.phases.visits();
    win.frame();
    assert!(win.is_split(), "split as the columns overflow");
    assert_eq!(win.phases.visits().since(before).rounds(), 1, "one rebuild");
    assert_eq!(
        win.phases.captor(),
        Some(head),
        "the head holds the pointer"
    );
    assert_eq!(win.heads().0, head, "and lays out the pinned column");
    assert_eq!(win.width(2), start + 60, "control: the drag wrote it");
    win.move_to(Point::new(edge + 70.0, y));
    win.frame();
    assert_eq!(win.width(2), start + 70, "the moves after write it too");
    assert_eq!(win.resized().0, 0, "a move fires nothing");
    win.up(Point::new(edge + 70.0, y));
    win.frame();
    assert!(win.is_split(), "split after the up");
    let fired = Resized {
        col: 2,
        width: Some(start + 70),
    };
    assert_eq!(win.resized(), (1, Some(fired)), "the up fires once");

    // Back: the column narrows past the slack.
    let (_, main_head) = win.heads();
    let main_head = main_head.expect("the scrolled head");
    let edge = win.origin(main_head)[0] + win.head_box(main_head, 2).expect("column 2")[1];
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge - 70.0, y));
    win.frame();
    win.frame();
    assert!(win.is_split(), "split while the drag holds it");
    win.up(Point::new(edge - 70.0, y));
    win.frame();
    assert!(!win.is_split(), "whole at the pointer's up");
}

/// A resize drag on a scrolled column follows the pointer in the window. A
/// column narrowed at the end of the scroll pulls the panes back by as
/// much, and one widened with the offset asked past the end pushes them
/// on: either way the width moves by the pointer's move alone, not by that
/// and the head's move under it.
///
/// Breaks if the drag is measured in the scrolled head's own space.
#[test]
fn a_scrolled_drag_follows_the_pointer() {
    for (asked, step) in [(None, -1.0_f32), (Some(1.0e6), 1.0)] {
        let mut win = Win::split();
        let max = win.max_x();
        assert!(win.set_sideways(asked.unwrap_or(max)));
        win.frame();
        assert_eq!(win.sideways(), max, "at the end");
        let (_, head) = win.heads();
        let head = head.expect("the scrolled head");
        let [x0, x1] = win.head_box(head, 4).expect("column 4");
        let edge = win.origin(head)[0] + x1;
        let y = 0.5 * ROW_H;
        win.move_to(Point::new(edge, y));
        win.down(Point::new(edge, y));
        for k in 1..=10_u8 {
            win.move_to(Point::new(edge + step * f32::from(k), y));
            win.frame();
        }
        win.up(Point::new(edge + 10.0 * step, y));
        win.frame();
        let start = (x1 - x0).ceil();
        assert_eq!(
            f32::from(win.width(4)),
            start + 10.0 * step,
            "the width moves by the pointer's 10 points ({step} each)"
        );
        assert_eq!(win.sideways(), win.max_x(), "still at the end");
    }
}

/// Both heads of a split table fire `on_resize` once, at a drag's up:
/// the scrolled head for its columns, the pinned head for the pinned one,
/// each with the column's id and the width it has then.
///
/// Breaks if a head of a split table skips the action.
#[test]
fn a_pinned_tables_drags_fire_on_resize() {
    let mut win = Win::split();
    let (pinned, head) = win.heads();
    let head = head.expect("the scrolled head");
    let y = 0.5 * ROW_H;
    let [x0, x1] = win.head_box(head, 3).expect("column 3");
    let edge = win.origin(head)[0] + x1;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge + 8.0, y));
    win.frame();
    assert_eq!(win.resized().0, 0, "a move fires nothing");
    win.up(Point::new(edge + 8.0, y));
    win.frame();
    let width = (x1 - x0).ceil() as u16 + 8;
    assert_eq!(win.width(3), width, "control: the drag wrote it");
    let fired = Resized {
        col: 3,
        width: Some(width),
    };
    assert_eq!(win.resized(), (1, Some(fired)), "the scrolled head");
    // The pinned column, narrower: the table stays split. The press is a
    // point inside its edge, left of the sideways port, which starts there.
    let [p0, p1] = win.head_box(pinned, 0).expect("column 0");
    let edge = win.origin(pinned)[0] + p1 - 1.0;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge - 4.0, y));
    win.frame();
    win.up(Point::new(edge - 4.0, y));
    win.frame();
    assert!(win.is_split(), "still split");
    let width = (p1 - p0).ceil() as u16 - 4;
    assert_eq!(win.width(0), width, "control: the drag wrote it");
    let fired = Resized {
        col: 0,
        width: Some(width),
    };
    assert_eq!(win.resized(), (2, Some(fired)), "the pinned head");
}

/// A table unmounted while a resize drag holds it split drops the hold
/// when it mounts again (no Up or Cancel reaches a head that is gone):
/// its narrower columns fit, and it splits and goes back to whole across
/// the edge.
///
/// Breaks if a fresh table body keeps its state's hold.
#[test]
fn a_remount_drops_a_held_drag() {
    let natural = natural_width();
    let mut win = Win::mount_at(WIDE, 1.0, FEW, 1);
    win.resize(natural - 8.0);
    assert!(win.is_split());
    let (_, head) = win.heads();
    let head = head.expect("the scrolled head");
    let edge = win.origin(head)[0] + win.head_box(head, 2).expect("column 2")[1];
    let y = 0.5 * ROW_H;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge - 30.0, y));
    win.frame();
    assert!(win.is_split(), "held split");
    win.show(None);
    win.up(Point::new(edge - 30.0, y));
    win.frame();
    win.show(Some(1));
    assert!(!win.is_split(), "mounted again, its narrower columns fit");
    win.resize(360.0);
    assert!(win.is_split(), "split across the edge");
    win.resize(WIDE);
    assert!(!win.is_split(), "and whole again");
}

/// A table that stops pinning while a resize drag on its pinned column
/// holds it split drops the hold: the head that holds the pointer stays
/// (it lays out every column now) and ends the drag at the up. Pinned
/// again, it splits, and goes back to whole across the edge.
///
/// Breaks if the hold outlives the table's pinning: neither the panes'
/// going nor the up ends it.
#[test]
fn an_unpinned_drag_drops_its_hold() {
    let mut win = Win::split();
    let (head, _) = win.heads();
    let edge = win.origin(head)[0] + win.head_box(head, 0).expect("column 0")[1] - 1.0;
    let y = 0.5 * ROW_H;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge - 4.0, y));
    win.frame();
    assert!(win.is_split(), "held split");
    win.show(Some(0));
    assert!(!win.is_split());
    assert_eq!(win.phases.captor(), Some(head), "the head stays");
    win.up(Point::new(edge - 4.0, y));
    win.frame();
    win.show(Some(1));
    assert!(win.is_split(), "pinned again at 360 points, it splits");
    win.resize(WIDE);
    assert!(!win.is_split(), "and fits again, whole");
}

/// The same on a whole table, which has no panes to go: the up of a drag
/// that began while the table pinned ends its hold, though the table pins
/// nothing by then. Pinned again, it splits, and goes back to whole across
/// the edge.
///
/// Breaks if an up ends the hold only on a table that pins.
#[test]
fn an_up_after_unpinning_ends_a_whole_tables_hold() {
    let natural = natural_width();
    let mut win = Win::mount_at(WIDE, 1.0, FEW, 1);
    win.resize(natural + 8.0);
    assert!(!win.is_split());
    let (head, _) = win.heads();
    let edge = win.head_box(head, 2).expect("column 2")[1];
    let y = 0.5 * ROW_H;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge - 10.0, y));
    win.frame();
    assert!(win.width(2) > 0, "control: the drag wrote a width");
    assert!(!win.is_split(), "narrower, it stays whole");
    win.show(Some(0));
    win.up(Point::new(edge - 10.0, y));
    win.frame();
    win.show(Some(1));
    win.resize(360.0);
    assert!(win.is_split(), "pinned again, it splits");
    win.resize(WIDE);
    assert!(!win.is_split(), "and fits again, whole");
}

/// A drag on the scrolled head of a split table whose app stops pinning
/// midway drops its hold with the panes: their head, which held the
/// pointer, is gone and hears no up. Pinned again, the table splits, and
/// goes back to whole across the edge.
///
/// Breaks if the hold outlives the head that set it.
#[test]
fn a_drag_on_the_scrolled_head_drops_its_hold_with_the_panes() {
    let mut win = Win::split();
    let (_, head) = win.heads();
    let head = head.expect("the scrolled head");
    let edge = win.origin(head)[0] + win.head_box(head, 3).expect("column 3")[1];
    let y = 0.5 * ROW_H;
    win.move_to(Point::new(edge, y));
    win.down(Point::new(edge, y));
    win.move_to(Point::new(edge + 10.0, y));
    win.frame();
    assert_eq!(
        win.phases.captor(),
        Some(head),
        "control: the scrolled head holds the pointer"
    );
    win.show(Some(0));
    assert!(!win.is_split(), "control: the panes went");
    win.up(Point::new(edge + 10.0, y));
    win.frame();
    win.show(Some(1));
    assert!(win.is_split(), "pinned again at 360 points, it splits");
    win.resize(WIDE);
    assert!(!win.is_split(), "and fits again, whole");
}

/// A split table scrolled sideways that unmounts and mounts again whole
/// has nothing to scroll that way: it shows no offset and stores none, a
/// sideways wheel over it goes on to an outer scroll, and split again it
/// starts at the start, as a table that never unmounted does.
///
/// Breaks if a table mounted again whole keeps the offset or the extent
/// its last panes left.
#[test]
fn a_table_mounted_again_whole_has_nothing_to_scroll_sideways() {
    let mut win = Win::split();
    win.wrap(Wrap::Shown);
    assert!(win.is_split(), "control: split in the outer node");
    assert!(win.set_sideways(40.0));
    win.frame();
    assert_eq!(win.sideways(), 40.0, "control: scrolled");
    win.move_to(Point::new(200.0, win.row_y(2)));
    win.wheel(-5.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(
        (win.sideways(), win.left()),
        (45.0, 0),
        "control: split, the table takes the wheel"
    );
    let remount_whole = |win: &mut Win| {
        win.show(None);
        win.resize(WIDE);
        win.show(Some(1));
        assert!(!win.is_split(), "control: mounted again, whole");
    };
    remount_whole(&mut win);
    assert_eq!(win.sideways(), 0.0, "whole: no offset shows");
    // Before any wheel, which would store the start itself.
    win.resize(360.0);
    assert!(win.is_split(), "control: split again");
    assert_eq!(win.sideways(), 0.0, "from the start");
    assert_eq!(win.phases.child_offset(win.ports()[1]), [0.0, 0.0]);

    assert!(win.set_sideways(40.0));
    win.frame();
    remount_whole(&mut win);
    assert!(!win.set_sideways(10.0), "whole: none is stored");
    win.move_to(Point::new(200.0, win.row_y(2)));
    win.wheel(-25.0, 0.0, WheelPhase::None);
    win.frame();
    assert_eq!(win.left(), 1, "the wheel goes on to the outer node");
    assert_eq!(win.sideways(), 0.0, "and moves nothing here");
}

/// A split table scrolled sideways that unmounts and mounts again split
/// shows the offset it had, in its first frame: a tab left and come back
/// to.
///
/// Breaks if a fresh table body drops its state's offset whatever its
/// shape.
#[test]
fn a_table_mounted_again_split_keeps_its_sideways_offset() {
    let mut win = Win::split();
    assert!(win.set_sideways(40.0));
    win.frame();
    win.show(None);
    win.show(Some(1));
    assert!(win.is_split(), "control: mounted again, split");
    assert_eq!(win.sideways(), 40.0);
    assert_eq!(win.phases.child_offset(win.ports()[1]), [-40.0, 0.0]);
}

/// So does one that mounts hidden and shows later, and one whose split
/// waits a frame, since it built twice in the frame that mounted it: it
/// is placed before it knows its shape.
///
/// Breaks if a table drops the offset before a Measure laid out the shape
/// it wants.
#[test]
fn a_table_that_splits_after_its_first_place_keeps_its_offset() {
    for wrap in [Wrap::Hidden, Wrap::Twice] {
        let mut win = Win::split();
        assert!(win.set_sideways(40.0));
        win.frame();
        win.show(None);
        win.update(|s, marks| s.outer.set(marks, Some(wrap)));
        win.show(Some(1));
        assert!(!win.is_split(), "control: not split in its first frame");
        if wrap == Wrap::Hidden {
            win.wrap(Wrap::Shown);
        } else {
            win.frame();
        }
        assert!(win.is_split(), "control: split now ({wrap:?})");
        assert_eq!(win.sideways(), 40.0, "{wrap:?}");
        assert_eq!(win.phases.child_offset(win.ports()[1]), [-40.0, 0.0]);
    }
}

/// A whole table given another table state, one whose panes left it
/// scrolled sideways, drops that offset too, though nothing it lays out
/// changes: split, it starts at the start.
///
/// Breaks if only a mount drops the offset, or a swap waits for a Place
/// that a layout left as it was never runs.
#[test]
fn a_whole_table_given_a_scrolled_state_starts_at_the_start() {
    let mut win = Win::split();
    assert!(win.set_sideways(40.0));
    win.frame();
    win.swap(true);
    win.resize(WIDE);
    assert!(!win.is_split(), "control: whole, over the other state");
    let table = win.table();
    win.swap(false);
    assert_eq!(win.table(), table, "control: the same node");
    assert!(!win.is_split(), "control: whole, over its own again");
    assert_eq!(win.sideways(), 0.0, "whole: no offset shows");
    win.resize(360.0);
    assert!(win.is_split());
    assert_eq!(win.sideways(), 0.0, "split from the start");
}

/// The pinned column's edge resizes from either side, as a whole table's
/// edges do, scrolled or not: a press within 3 points right of it, over
/// the sideways port, grips it (not a scrolled column whose edge the port
/// hides there, within 3 points too), and the cursor there shows the
/// resize.
///
/// Breaks if the scrolled head takes a press at its left edge for its
/// own columns.
#[test]
fn the_pinned_columns_edge_grips_from_the_port_side() {
    for scrolled in [false, true] {
        let mut win = Win::split();
        let (pinned, head) = win.heads();
        let head = head.expect("the scrolled head");
        // Unscrolled, 2 points into the port. Scrolled, column 1's right
        // edge is a point left of the port's left edge (within half a point
        // of that: the port draws on whole pixels), and the press a point
        // right of it: both edges are in reach, the pinned one nearer.
        let into = if scrolled { 1.0 } else { 2.0 };
        if scrolled {
            let x1 = win.head_box(head, 1).expect("column 1")[1];
            assert!(win.set_sideways(x1 + 1.0));
            win.frame();
            assert_eq!(win.sideways(), x1 + 1.0, "control: scrolled past it");
        }
        let [p0, p1] = win.head_box(pinned, 0).expect("column 0");
        let seam = win.origin(pinned)[0] + p1;
        let y = 0.5 * ROW_H;
        let at = Point::new(seam + into, y);
        win.move_to(at);
        assert_eq!(
            win.phases.take_cursor(),
            Some(CursorIcon::ColResize),
            "the cursor (scrolled: {scrolled})"
        );
        win.down(at);
        win.move_to(Point::new(seam + into - 4.0, y));
        win.frame();
        win.up(Point::new(seam + into - 4.0, y));
        win.frame();
        let width = (p1 - p0).ceil() as u16 - 4;
        assert_eq!(
            win.width(0),
            width,
            "the pinned column (scrolled: {scrolled})"
        );
        assert_eq!(win.width(1), 0, "column 1 keeps its own");
        let fired = Resized {
            col: 0,
            width: Some(width),
        };
        assert_eq!(win.resized(), (1, Some(fired)));
    }
}

/// `Enter` on a split table activates the cursor's row, as on a whole one:
/// the pinned half paints the row the cursor names.
///
/// Breaks if the split table's slots are not the ones `Enter` asks.
#[test]
fn enter_activates_split() {
    let mut win = Win::split();
    win.pause();
    win.click(Point::new(10.0, win.row_y(2)));
    win.frame();
    win.key(NamedKey::ArrowDown);
    win.frame();
    win.key(NamedKey::Enter);
    win.frame();
    let hit = *win.hits().last().expect("Enter activates");
    assert_eq!(hit.key, 3);
}

// ---------------------------------------------------------------------
// Allocations.

/// Once warm, a sideways scroll allocates nothing: a wheel, its frame and
/// the three ports' Props.
///
/// Breaks if a port or the wheel allocates.
#[test]
fn a_sideways_scroll_allocates_nothing_once_warm() {
    let mut win = Win::split();
    let at = Point::new(win.main_x(2), win.row_y(2));
    win.move_to(at);
    let steps = [-7.0, -9.0, 5.0, -11.0, 3.0];
    for dx in steps {
        win.wheel(dx, 0.0, WheelPhase::None);
        win.frame();
    }
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let x0 = win.sideways();
    assert_eq!(x0, 19.0, "the steps go 19 points along");
    let start = Snapshot::now();
    for dx in steps {
        win.wheel(dx, 0.0, WheelPhase::None);
        win.frame();
    }
    let counted = Snapshot::now().since(start).region(0);
    assert_eq!(win.sideways(), 38.0, "control: it scrolled");
    assert_eq!(counted.allocs, 0, "a sideways scroll allocates nothing");
}

/// Once warm, a resize drag on a split table allocates nothing.
///
/// Breaks if the drag's layout of the panes allocates.
#[test]
fn a_pinned_drag_allocates_nothing_once_warm() {
    let mut win = Win::split();
    let (_, head) = win.heads();
    let head = head.expect("the scrolled head");
    let edge = win.origin(head)[0] + win.head_box(head, 3).expect("column 3")[1];
    let y = 0.5 * ROW_H;
    let drag = |win: &mut Win| {
        win.move_to(Point::new(edge, y));
        win.down(Point::new(edge, y));
        for dx in [4.0, 8.0, 12.0, 8.0, 4.0, 0.0] {
            win.move_to(Point::new(edge + dx, y));
            win.frame();
        }
        win.up(Point::new(edge, y));
        win.frame();
    };
    drag(&mut win);
    drag(&mut win);
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let before = win.phases.visits();
    let start = Snapshot::now();
    drag(&mut win);
    let counted = Snapshot::now().since(start).region(0);
    assert!(
        win.phases.visits().since(before).lane(MEASURE) > 0,
        "control: it laid out"
    );
    assert_eq!(counted.allocs, 0, "a pinned drag allocates nothing");
}

/// Once warm, a resize drag on a split table whose up fires `on_resize`
/// allocates nothing: its press, moves, frames and the up.
///
/// Breaks if the up's word allocates.
#[test]
fn a_pinned_drag_that_fires_on_resize_allocates_nothing() {
    let mut win = Win::split();
    let (_, head) = win.heads();
    let head = head.expect("the scrolled head");
    let edge = win.origin(head)[0] + win.head_box(head, 3).expect("column 3")[1];
    let y = 0.5 * ROW_H;
    // In by 12 points and back out (column 3 ends near the port's right
    // edge): each drag changes the width, so each up fires.
    let drags = |win: &mut Win| {
        for (from, dx) in [(edge, -12.0), (edge - 12.0, 12.0)] {
            win.move_to(Point::new(from, y));
            win.down(Point::new(from, y));
            for k in [0.25, 0.5, 1.0] {
                win.move_to(Point::new(from + k * dx, y));
                win.frame();
            }
            win.up(Point::new(from + dx, y));
            win.frame();
        }
    };
    drags(&mut win);
    drags(&mut win);
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let (fired, _) = win.resized();
    let start = Snapshot::now();
    drags(&mut win);
    let counted = Snapshot::now().since(start).region(0);
    assert_eq!(win.resized().0, fired + 2, "control: each up fired");
    assert_eq!(
        counted.allocs, 0,
        "a pinned drag and its word allocate nothing: {} bytes",
        counted.alloc_bytes
    );
}

/// The price of a crossing pair, whole to split and back: the allocations
/// of its two resizes' frames, counted apart from the test's own checks (a
/// check walks the tree into vectors: 19 allocations split, 14 whole). The
/// first pair mounts the panes' nodes for the first time and grows what
/// later pairs reuse, bounded by [`FIRST_PAIR`]; once warm (three pairs) a
/// pair allocates nothing. Printed, with its time (advisory).
///
/// Breaks if a warm crossing allocates at all (per row, per frame or per
/// rebuild), or a first one far more than it does.
#[test]
fn a_crossing_pair_is_priced() {
    let mut win = Win::mount(WIDE, 1);
    let pair = |win: &mut Win| {
        let start = Snapshot::now();
        win.resize(360.0);
        let split = Snapshot::now().since(start).region(0);
        assert!(win.is_split());
        let start = Snapshot::now();
        win.resize(WIDE);
        let whole = Snapshot::now().since(start).region(0);
        assert!(!win.is_split());
        (
            split.allocs + whole.allocs,
            split.alloc_bytes + whole.alloc_bytes,
        )
    };
    let first = pair(&mut win);
    let _ = pair(&mut win);
    let _ = pair(&mut win);
    let t0 = Instant::now();
    let warm = pair(&mut win);
    let took = t0.elapsed();
    eprintln!(
        "a whole to split to whole pair: first {first:?}, warm {warm:?} (allocations, bytes), \
         {took:?} (advisory)"
    );
    assert!(
        first.0 <= FIRST_PAIR,
        "the first pair's allocations {first:?}"
    );
    assert_eq!(warm, (0, 0), "a warm pair allocates nothing");
}

/// The most a first crossing pair allocates: 136 measured (130 for the
/// first split, 6 for the first return to whole).
const FIRST_PAIR: u64 = 150;
