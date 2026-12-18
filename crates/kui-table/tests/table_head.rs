//! The table head's sort and resize (design 1.5 §3.7.2 and §3.7.3)
//! on an app-ordered table: a click on a title asks for an order and the
//! head marks the one the app names; a drag on a column's right edge
//! writes its width, which the head, the rows and the tiers lay out.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Button, CursorIcon, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::Align;
use kui_core::node::{NodeFlags, NodeId};
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId,
    TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, SlotRef};
use kui_table::{
    Cell, Col, Dir, MAX_COLS, RowAction, RowHit, RowInk, RowKey, Slot, SlotRowBody, SortSpec,
    Source, Table, TableBody, TableHeadBody, TableState, Tone,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextOverflow, TextStyle};
use kui_widgets::{Component, Ui};

const ROW_H: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
    amount: i64,
    /// Its colour, by its place in [`WORDS`].
    word: u8,
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        sorts: Local<Vec<SortSpec>>,
        hits: Local<Vec<RowHit>>,
    }
}

fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    &state.rows[(key as usize).min(state.rows.len() - 1)]
}

/// A row's cell in the column whose id is `col` (the ids of [`COLS`] and
/// [`MIXED`]).
fn shelf_cell(row: &Product, col: u8) -> Cell {
    match col {
        10 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        11 => Cell::Num(Num::scaled(Fixed::new(row.low + 10, 2)), Tone::Plain),
        12 => Cell::Num(Num::int(row.amount), Tone::Muted),
        13 => Cell::Word(row.word, Tone::Plain),
        _ => Cell::Empty,
    }
}

/// The colours a [`MIXED`] row names.
static WORDS: [&str; 4] = ["red", "green", "blue", "yellow"];

fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, _row: &Product) -> RowInk {
    RowInk::default()
}

fn on_sort(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), sort: SortSpec) {
    cx.update(st, |s, marks| {
        s.sorts.edit(marks, |v| v.push(sort));
    });
}

fn on_activate(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), hit: RowHit) {
    cx.update(st, |s, marks| {
        s.hits.edit(marks, |v| v.push(hit));
    });
}

static COLS: [Col; 3] = [
    Col {
        id: 10,
        title: "LOW",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 11,
        title: "TOP",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 12,
        title: "AMT",
        chars: 6,
        align: Align::Max,
        priority: 1,
    },
];

/// A column of each alignment: a colour under a title too long for it,
/// then centred and right-aligned figures.
static MIXED: [Col; 3] = [
    Col {
        id: 13,
        title: "COLOUR OF THE ITEM",
        chars: 6,
        align: Align::Min,
        priority: 0,
    },
    Col {
        id: 11,
        title: "TOP",
        chars: 10,
        align: Align::Center,
        priority: 0,
    },
    Col {
        id: 12,
        title: "AMT",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
];

/// Two keys at each row's right end.
static KEYS: [RowAction; 2] = [RowAction::new(1, "Open"), RowAction::new(2, "Hide")];

/// The table these tests mount: its columns and row keys, sortable (an
/// `on_sort` action) or not, resizable or not.
#[derive(Clone, Copy, PartialEq)]
struct Screen {
    shelf: StateId<Shelf>,
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    cols: &'static [Col],
    keys: &'static [RowAction],
    sortable: bool,
    resizable: bool,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = Table::new(self.cols, self.source, shelf_cell, shelf_ink)
            .styles(self.figures, self.text)
            .words(&WORDS)
            .row_actions(self.keys)
            .on_activate(Action::new(self.shelf, (), on_activate))
            .resizable(self.resizable);
        if self.sortable {
            ui.add(table.on_sort(Action::new(self.shelf, (), on_sort)));
        } else {
            ui.add(table);
        }
    }
}

/// The head body of a sortable table here.
type SortHead = TableHeadBody<Shelf, Action<Shelf, (), SortSpec>>;
/// The head body of a table with no `on_sort`.
type PlainHead = TableHeadBody<Shelf>;
/// A slot's body here (each table has an `on_activate`).
type Slots = SlotRowBody<Shelf, Product, (), Action<Shelf, (), RowHit>, ()>;

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shelf>,
    now: Instant,
    /// The table's columns: the helpers name widths by place in them.
    cols: &'static [Col],
}

impl Win {
    /// A table of [`COLS`] over 40 rows in a 16-slot pool, `width` points
    /// wide.
    fn new(sortable: bool, resizable: bool, width: u32) -> Self {
        Self::mount(&COLS, &[], sortable, resizable, width)
    }

    /// [`Self::new`], with the columns `cols` and the row keys `keys`.
    fn mount(
        cols: &'static [Col],
        keys: &'static [RowAction],
        sortable: bool,
        resizable: bool,
        width: u32,
    ) -> Self {
        Self::mount_at(cols, keys, sortable, resizable, width, 1.0)
    }

    /// [`Self::mount`] on a display of `scale` pixels a point, `width`
    /// pixels wide.
    fn mount_at(
        cols: &'static [Col],
        keys: &'static [RowAction],
        sortable: bool,
        resizable: bool,
        width: u32,
        scale: f32,
    ) -> Self {
        // The theme's sort marks are icons: the library has its feel's sets.
        let fonts = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build();
        let base = TextStyle::default().font_size(12.0).line_height(1.25);
        let mut declared = DeclaredStyles::new();
        let figures = declared.declare(&base.numeric().single_line());
        let text = declared.declare(&base.single_line().overflow(TextOverflow::Ellipsis));
        let config = Config {
            nodes: 256,
            rows: 128,
            text: Some(TextConfig::new(Arc::new(fonts), declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, 300, scale);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 16, ROW_H),
                rows: (0..40)
                    .map(|i| {
                        cx.local(Product {
                            low: 1_000 + i * 5,
                            amount: 100,
                            word: 0,
                        })
                    })
                    .collect(),
                sorts: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..40).map(Slot::row));
            });
            (themes, st)
        };
        let source = Source::keyed(Shelf::table(st), shelf_row);
        let phases = unrooted.root(themes.root(Screen {
            shelf: st,
            source,
            figures,
            text,
            cols,
            keys,
            sortable,
            resizable,
        }));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            now: Instant::now(),
            cols,
        };
        win.frame();
        // Counted, not timed: a stopped run still lands it (60 s of waits).
        let mut waits = 0_u32;
        loop {
            let engine = win.phases.text_mut().expect("text engine");
            engine.drain_numeric();
            if engine.numeric(figures).is_some() {
                break;
            }
            waits += 1;
            assert!(waits < 60_000, "the numeric table did not land");
            std::thread::sleep(Duration::from_millis(1));
        }
        win.frame();
        win
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    /// Every node whose body is a `B`.
    fn find_all<B: Body>(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        let mut found = Vec::new();
        while let Some(node) = stack.pop() {
            if self.phases.body::<B>(node).is_some() {
                found.push(node);
            }
            if let Some(children) = nodes.children(node) {
                stack.extend(children.iter());
            }
        }
        found
    }

    /// The first node whose body is a `B`.
    fn find<B: Body>(&self) -> Option<NodeId> {
        self.find_all::<B>().first().copied()
    }

    /// How many of the slots that show a row the last frame painted again.
    fn painted_rows(&self) -> usize {
        let painted: Vec<_> = self.delta.segments().iter().map(|w| w.id.index()).collect();
        self.find_all::<Slots>()
            .into_iter()
            .filter(|node| painted.contains(&node.index()))
            .count()
    }

    fn head(&self) -> NodeId {
        self.find::<SortHead>()
            .or_else(|| self.find::<PlainHead>())
            .expect("a head")
    }

    /// The box of the column at `place`, as the head last laid it out.
    fn col_box(&self, place: u8) -> [f32; 2] {
        let head = self.head();
        self.phases
            .body::<SortHead>(head)
            .map(|b| b.col_box(place))
            .or_else(|| {
                self.phases
                    .body::<PlainHead>(head)
                    .map(|b| b.col_box(place))
            })
            .flatten()
            .expect("the column is shown")
    }

    fn send(&mut self, inputs: &[Input]) {
        let mut pending = Pending::new();
        for input in inputs {
            pending.push(*input);
        }
        self.phases.dispatch(&mut pending, self.now);
    }

    fn stamp(&mut self) -> Stamp {
        self.now += Duration::from_millis(16);
        Stamp::at(self.now)
    }

    fn move_to(&mut self, at: Point) {
        let stamp = self.stamp();
        self.send(&[Input::Move { at, stamp }]);
    }

    fn down(&mut self, at: Point) {
        let stamp = self.stamp();
        self.send(&[Input::Down {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        }]);
    }

    fn up(&mut self, at: Point) {
        let stamp = self.stamp();
        self.send(&[Input::Up {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        }]);
    }

    /// A primary click at `at`, the pointer then away.
    fn click(&mut self, at: Point) {
        self.move_to(at);
        self.down(at);
        self.up(at);
        self.move_to(Point::new(-10.0, -10.0));
    }

    /// A primary double click at `at`, the pointer then away.
    fn double_click(&mut self, at: Point) {
        self.move_to(at);
        self.down(at);
        self.up(at);
        self.down(at);
        self.up(at);
        self.move_to(Point::new(-10.0, -10.0));
    }

    /// A click in the middle of the title of the column at `place`.
    fn click_title(&mut self, place: u8) {
        let [x0, x1] = self.col_box(place);
        self.click(Point::new(0.5 * (x0 + x1), 0.5 * ROW_H));
    }

    /// A drag of the right edge of the column at `place` by `dx`, then a
    /// frame.
    fn drag_edge(&mut self, place: u8, dx: f32) {
        let x = self.col_box(place)[1];
        let y = 0.5 * ROW_H;
        self.move_to(Point::new(x, y));
        self.down(Point::new(x, y));
        self.move_to(Point::new(x + dx, y));
        self.up(Point::new(x + dx, y));
        self.frame();
    }

    fn sorts(&mut self) -> Vec<SortSpec> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("shelf")
            .sorts
            .get(&lease)
            .clone()
    }

    fn set_sort(&mut self, sort: SortSpec) {
        let mut lease = self.phases.lease();
        lease.update(self.st, |s, marks| {
            s.table.set_sort(marks, sort);
        });
    }

    /// Each column's width of its own (`0` for none), by its place in the
    /// table's columns: the state keeps them by [`Col::id`].
    fn widths(&mut self) -> [u16; MAX_COLS] {
        let lease = self.phases.lease();
        let table = &lease.state(self.st).expect("shelf").table;
        let mut widths = [0; MAX_COLS];
        for (width, col) in widths.iter_mut().zip(self.cols) {
            *width = table.column_width(&lease, col.id).unwrap_or(0);
        }
        widths
    }

    /// The glyphs the head's segment drew in the last frame.
    fn head_glyphs(&self) -> usize {
        self.head_recs().len()
    }

    /// Each glyph the head's segment drew in the last frame: where, and
    /// which.
    fn head_recs(&self) -> Vec<([f32; 2], SlotRef)> {
        let head = self.head();
        let Some(write) = self
            .delta
            .segments()
            .iter()
            .find(|w| w.id.index() == head.index())
        else {
            return Vec::new();
        };
        self.delta
            .runs_of(write)
            .iter()
            .filter_map(|run| self.delta.run_records::<GlyphRec>(run))
            .flatten()
            .map(|g| (g.origin, g.slot))
            .collect()
    }

    /// The head's glyphs as the painter holds them: a frame writes only
    /// the segments that changed, and a FULL one replays them all.
    fn held_head_recs(&mut self) -> Vec<([f32; 2], SlotRef)> {
        self.delta.reset();
        self.phases.frame(true, &mut self.delta);
        self.head_recs()
    }

    /// The head's glyphs once the table shows `sort`.
    fn head_recs_at(&mut self, sort: SortSpec) -> Vec<([f32; 2], SlotRef)> {
        self.set_sort(sort);
        self.frame();
        self.held_head_recs()
    }

    /// The shapes the window's text engine has made.
    fn shapes(&self) -> u64 {
        self.phases.text().expect("text engine").shape_invocations()
    }

    /// Set every column's width at once, by its place in the table's
    /// columns.
    fn set_widths(&mut self, widths: [u16; MAX_COLS]) {
        let cols = self.cols;
        let mut lease = self.phases.lease();
        lease.update(self.st, |s, marks| {
            let by_id = cols.iter().zip(widths).map(|(col, width)| (col.id, width));
            s.table.set_column_widths(marks, by_id);
        });
    }
}

const fn asc(col: u8) -> SortSpec {
    SortSpec {
        col: Some(col),
        dir: Dir::Asc,
    }
}

const fn desc(col: u8) -> SortSpec {
    SortSpec {
        col: Some(col),
        dir: Dir::Desc,
    }
}

/// A click on a title asks for its column, the least first; on the column
/// the head marks, the other way. The table orders nothing: until the app
/// names the order on glass, a click asks for the same one again.
#[test]
fn a_click_on_a_title_asks_for_its_column_and_on_the_marked_one_turns_it() {
    let mut w = Win::new(true, false, 600);
    w.click_title(1);
    assert_eq!(w.sorts(), [asc(11)]);
    w.click_title(1);
    assert_eq!(w.sorts(), [asc(11), asc(11)], "nothing is on glass yet");
    w.set_sort(asc(11));
    w.click_title(1);
    w.set_sort(desc(11));
    w.click_title(1);
    w.click_title(0);
    assert_eq!(
        w.sorts(),
        [asc(11), asc(11), desc(11), asc(11), asc(10)],
        "the marked column turns, another starts with the least"
    );
    // A press past the last column (the filler) asks for nothing.
    let x = w.col_box(2)[1] + 20.0;
    w.click(Point::new(x, 0.5 * ROW_H));
    assert_eq!(w.sorts().len(), 5);
}

/// The order the app names marks its column at the title's trailing
/// edge, one icon; a change repaints the head alone, with no Build,
/// Measure, Place or Props. Control: by key, nothing is marked.
#[test]
fn a_sort_change_repaints_the_head_alone() {
    let mut w = Win::new(true, false, 600);
    // `Win::new`'s second frame settles the numeric table landing; with
    // figures keeping their width on landing, the painter's cutoff suppresses
    // any unchanged head segment write, so read the held titles via FULL.
    assert_eq!(
        w.head_glyphs(),
        0,
        "numeric table landing keeps column widths and writes no new head segment"
    );
    let titles = w.held_head_recs().len();
    assert!(titles > 0, "control: the head drew its titles");
    for (sort, mark) in [
        (asc(11), 1),
        (desc(11), 1),
        (asc(12), 1),
        (SortSpec::KEYS, 0),
    ] {
        w.set_sort(sort);
        let before = w.phases.visits();
        w.frame();
        let v = w.phases.visits().since(before);
        assert_eq!(
            (
                v.lane(BUILD),
                v.lane(MEASURE),
                v.lane(PLACE),
                v.lane(PROPS),
                v.lane(PAINT)
            ),
            (0, 0, 0, 0, 1),
            "{sort:?}"
        );
        assert_eq!(w.head_glyphs(), titles + mark, "{sort:?}");
    }
}

/// Without `on_sort` the head takes no pointer and keeps no room for a
/// mark: its titles have the whole column, and a press there is the
/// table's.
#[test]
fn a_head_with_no_sort_action_takes_no_click() {
    let mut w = Win::new(false, false, 600);
    let head = w.head();
    let flags = w.phases.nodes().node(head).expect("mounted").flags();
    assert!(!flags.contains(NodeFlags::POINTER), "{flags:?}");
    let s = Win::new(true, false, 600);
    let sortable = s.phases.nodes().node(s.head()).expect("mounted").flags();
    assert!(
        sortable.contains(NodeFlags::POINTER),
        "control: {sortable:?}"
    );
    w.click_title(1);
    assert!(w.sorts().is_empty());
}

/// A resizable head shows the column-resize cursor within 3 points of a
/// column's right edge, and the default cursor elsewhere on it.
#[test]
fn the_resize_cursor_shows_on_a_columns_edge_only() {
    let y = 0.5 * ROW_H;
    for resizable in [true, false] {
        let mut w = Win::new(false, resizable, 600);
        let [x0, x1] = w.col_box(0);
        // The cursor the window shows: `take_cursor` answers changes only.
        let mut shown = CursorIcon::Default;
        for (x, edge) in [
            (0.5 * (x0 + x1), false),
            (x1 - 2.5, true),
            (x1 + 2.5, true),
            (x1 - 4.0, false),
            (x1, true),
            (x1 + 4.0, false),
        ] {
            w.move_to(Point::new(x, y));
            if let Some(icon) = w.phases.take_cursor() {
                shown = icon;
            }
            let want = if edge && resizable {
                CursorIcon::ColResize
            } else {
                CursorIcon::Default
            };
            assert_eq!(shown, want, "resizable {resizable}, at {x}");
        }
    }
}

/// A drag on a column's right edge writes its width, in whole points from
/// its width rounded up, and the head and the rows lay their columns out
/// from it: a press in the widened column's new room is its row's. Every
/// text here fits its column, and a text that fits keeps its one shape at
/// any width, so the drag shapes nothing.
#[test]
fn a_drag_on_an_edge_writes_the_width_and_the_rows_follow() {
    let close = |a: [f32; 2], b: [f32; 2]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3);
    let mut w = Win::new(true, true, 600);
    let [x0, x1] = w.col_box(0);
    let next = w.col_box(1);
    let at = Point::new(x1 + 10.0, ROW_H + 5.0);
    w.double_click(at);
    w.frame();
    let before = w.phases.visits();
    let shapes = w.shapes();
    w.drag_edge(0, 30.4);
    let v = w.phases.visits().since(before);
    assert_eq!(v.lane(BUILD), 0, "a width builds nothing");
    assert_eq!(w.shapes(), shapes, "texts that fit keep their shapes");
    // The head and the rows in view (12 of the 16 slots at 300 points)
    // paint their columns again, though no size changed.
    assert!(w.head_glyphs() > 0, "the head paints its titles again");
    assert!(w.painted_rows() >= 12, "{} rows", w.painted_rows());
    // From the column's width rounded up, a whole point a point.
    let wide = (x1 - x0).ceil() + 30.0;
    assert_eq!(f32::from(w.widths()[0]), wide);
    assert_eq!(w.widths()[1..], [0; 31]);
    assert!(close(w.col_box(0), [x0, x0 + wide]), "{:?}", w.col_box(0));
    let moved = [x0 + wide, x0 + wide + next[1] - next[0]];
    assert!(close(w.col_box(1), moved), "{:?}", w.col_box(1));
    for slot in w.find_all::<Slots>() {
        let laid = w.phases.body::<Slots>(slot).and_then(|b| b.col_box(1));
        assert!(
            laid.is_some_and(|b| close(b, moved)),
            "a row lays column 1 at {laid:?}"
        );
    }
    // A double click on the row at x1 + 10 was column 1's (the control,
    // before the drag); now it is column 0's.
    w.double_click(at);
    let hits = {
        let lease = w.phases.lease();
        lease.state(w.st).expect("shelf").hits.get(&lease).clone()
    };
    let cols: Vec<u8> = hits.iter().map(|h| h.col).collect();
    assert_eq!(cols, [11, 10], "{hits:?}");
}

/// A drag never makes a column narrower than the head's least, and a
/// drag the system takes back leaves the column as it was.
#[test]
fn a_drag_stops_at_the_least_and_a_cancel_puts_the_width_back() {
    let mut w = Win::new(false, true, 600);
    w.drag_edge(1, -500.0);
    assert_eq!(w.widths()[1], 24, "2 pads and 12 points");
    // A drag of column 0's edge, then a cancel: column 0 has none of its
    // own again, and column 1 keeps its own.
    let x = w.col_box(0)[1];
    let y = 0.5 * ROW_H;
    w.move_to(Point::new(x, y));
    w.down(Point::new(x, y));
    w.move_to(Point::new(x + 40.0, y));
    assert_ne!(w.widths()[0], 0, "control: the drag wrote it");
    let stamp = w.stamp();
    w.send(&[Input::Cancel { stamp }]);
    assert_eq!(w.widths()[..2], [0, 24]);
}

/// The priority tiers count each column at its own width: widening the
/// first column in a table that shows all three drops the one of least
/// priority, and `set_column_widths` gives the layout back.
#[test]
fn tiers_count_each_columns_own_width() {
    let mut w = Win::new(false, true, 300);
    let table = w
        .find::<TableBody<Shelf, Product, (), Action<Shelf, (), RowHit>, ()>>()
        .expect("the table");
    let shown = |w: &Win| {
        w.phases
            .body::<TableBody<Shelf, Product, (), Action<Shelf, (), RowHit>, ()>>(table)
            .expect("the table")
            .active_cols_mask()
    };
    assert_eq!(shown(&w), 0b111, "control: all three fit");
    {
        let mut lease = w.phases.lease();
        lease.update(w.st, |s, marks| {
            s.table.set_column_widths(marks, [(COLS[0].id, 200)]);
        });
    }
    // In the frame that sets the widths.
    w.frame();
    assert_eq!(shown(&w), 0b011, "the amount column drops");
    {
        let mut lease = w.phases.lease();
        lease.update(w.st, |s, marks| {
            s.table.set_column_widths(marks, [(COLS[0].id, 0)]);
        });
    }
    w.frame();
    assert_eq!(shown(&w), 0b111);
}

/// A width an app sets under the head's least is kept as set and laid out
/// at that least: two pads and 12 points.
#[test]
fn a_set_width_under_the_least_lays_out_at_the_least() {
    let mut w = Win::new(false, true, 600);
    let [x0, x1] = w.col_box(0);
    assert!((x1 - x0 - 24.0).abs() > 1.0, "control: {x0} {x1}");
    {
        let mut lease = w.phases.lease();
        lease.update(w.st, |s, marks| {
            s.table.set_column_widths(marks, [(COLS[0].id, 5)]);
        });
    }
    w.frame();
    let [x0, x1] = w.col_box(0);
    assert!((x1 - x0 - 24.0).abs() < 1e-3, "{x0} {x1}");
    assert_eq!(w.widths()[0], 5, "kept as set");
}

/// The glyphs of `recs` whose origin is inside `[x0, x1)`.
fn within(recs: &[([f32; 2], SlotRef)], [x0, x1]: [f32; 2]) -> Vec<([f32; 2], SlotRef)> {
    recs.iter()
        .filter(|(o, _)| o[0] >= x0 && o[0] < x1)
        .copied()
        .collect()
}

/// The glyphs of `recs` that `titles` does not hold: the mark.
fn marks(recs: &[([f32; 2], SlotRef)], titles: &[([f32; 2], SlotRef)]) -> Vec<([f32; 2], SlotRef)> {
    recs.iter()
        .filter(|rec| !titles.contains(rec))
        .copied()
        .collect()
}

/// A sortable head keeps each title where its column's alignment puts it,
/// as a head with no sort action does: the mark's room bounds a title
/// only, so a title too long for its column is cut shorter, leaving the
/// room (16 points) before the column's right pad. Compared by where each
/// glyph goes: the two windows number their glyphs apart.
#[test]
fn titles_stay_where_their_alignment_puts_them_with_sorting_on() {
    for cols in [&COLS[..], &MIXED[..]] {
        let mut plain = Win::mount(cols, &[], false, false, 600);
        let mut sortable = Win::mount(cols, &[], true, false, 600);
        let a = plain.held_head_recs();
        let b = sortable.held_head_recs();
        for place in 0..3 {
            let column = plain.col_box(place);
            assert_eq!(sortable.col_box(place), column, "control: the same columns");
            let at = |recs: &[([f32; 2], SlotRef)]| -> Vec<[f32; 2]> {
                within(recs, column).iter().map(|(o, _)| *o).collect()
            };
            let (p, s) = (at(&a), at(&b));
            assert!(!p.is_empty(), "control: a title in column {place}");
            if cols[usize::from(place)].title.len() > 3 {
                // Cut at the left of the room, from the same first glyph.
                assert_eq!(s[0], p[0], "{s:?} {p:?}");
                assert!(s.len() < p.len(), "{s:?} {p:?}");
                assert!(
                    s.iter().all(|o| o[0] < column[1] - 6.0 - 16.0),
                    "{s:?} in {column:?}"
                );
            } else {
                assert_eq!(s, p, "column {place} of {cols:?}");
            }
        }
    }
}

/// The mark names the order, one glyph going up and another down, and sits
/// beside its title inside its column: before a right-aligned title, after
/// a left-aligned or centred one.
#[test]
fn the_mark_names_its_order_beside_its_title() {
    let mut w = Win::mount(&MIXED, &[], true, false, 600);
    // An order by a column the table does not show: the titles, no mark.
    let titles = w.head_recs_at(SortSpec::asc(99));
    let mut ups = Vec::new();
    for (place, col) in (0_u8..).zip(MIXED.iter()) {
        let column = w.col_box(place);
        let up = marks(&w.head_recs_at(SortSpec::asc(col.id)), &titles);
        let down = marks(&w.head_recs_at(SortSpec::desc(col.id)), &titles);
        assert_eq!((up.len(), down.len()), (1, 1), "{up:?} {down:?}");
        assert_ne!(up[0].1, down[0].1, "up and down are two glyphs");
        ups.push(up[0].1);
        let title = within(&titles, column);
        let first = title
            .iter()
            .map(|(o, _)| o[0])
            .fold(f32::INFINITY, f32::min);
        let last = title
            .iter()
            .map(|(o, _)| o[0])
            .fold(f32::NEG_INFINITY, f32::max);
        for (x, mark) in [(up[0].0[0], "up"), (down[0].0[0], "down")] {
            assert!(
                x >= column[0] && x < column[1],
                "{mark} at {x} in {column:?}"
            );
            match col.align {
                Align::Max => assert!(x < first, "{mark} at {x}, before the title at {first}"),
                _ => assert!(x > last, "{mark} at {x}, after the title at {last}"),
            }
        }
    }
    assert!(ups.iter().all(|&up| up == ups[0]), "{ups:?}");
}

/// A press on a column's edge is the edge's, even inside a sortable
/// title: one that does not move writes no width, and one that moves less
/// than a drag's slop writes it 2 points wider; neither sorts, though a
/// click follows its up.
#[test]
fn a_press_on_an_edge_sorts_nothing() {
    let mut w = Win::new(true, true, 600);
    let [x0, x1] = w.col_box(0);
    let y = 0.5 * ROW_H;
    w.click(Point::new(x1 - 1.0, y));
    w.frame();
    assert!(w.sorts().is_empty(), "{:?}", w.sorts());
    assert_eq!(w.widths()[0], 0, "no move, no width");
    let at = Point::new(x1 - 1.0, y);
    w.move_to(at);
    w.down(at);
    w.move_to(Point::new(x1 + 1.0, y));
    w.up(Point::new(x1 + 1.0, y));
    w.frame();
    assert!(w.sorts().is_empty(), "{:?}", w.sorts());
    assert_eq!(f32::from(w.widths()[0]), (x1 - x0).ceil() + 2.0);
    // Control: a click in the title's middle sorts.
    w.click_title(0);
    assert_eq!(w.sorts(), [asc(10)]);
}

/// Columns five, six and seven figures wide: on a display of two pixels a
/// point, some lay out on a half point.
static ODD: [Col; 3] = [
    Col {
        id: 10,
        title: "LOW",
        chars: 5,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 11,
        title: "TOP",
        chars: 6,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 12,
        title: "AMT",
        chars: 7,
        align: Align::Max,
        priority: 0,
    },
];

/// A drag starts from a column's laid-out width rounded up: on a display
/// of two pixels a point the width may end on a half point, and a point
/// out writes the next whole point past it, plus one.
#[test]
fn a_drag_starts_from_the_laid_width_rounded_up() {
    let mut w = Win::mount_at(&ODD, &[], false, true, 600, 2.0);
    let place = (0..3_u8)
        .find(|&place| {
            let [x0, x1] = w.col_box(place);
            (x1 - x0).fract() != 0.0
        })
        .expect("control: a column laid out on a half point");
    let [x0, x1] = w.col_box(place);
    w.drag_edge(place, 1.0);
    assert_eq!(
        f32::from(w.widths()[usize::from(place)]),
        (x1 - x0).ceil() + 1.0,
        "laid out {}",
        x1 - x0
    );
}

/// A drag that ends where it began leaves the width as it was: none of its
/// own stays none, and one the app set stays as set.
#[test]
fn a_drag_back_to_where_it_began_leaves_the_width_as_it_was() {
    let mut w = Win::new(false, true, 600);
    let y = 0.5 * ROW_H;
    let [x0, x1] = w.col_box(0);
    w.move_to(Point::new(x1, y));
    w.down(Point::new(x1, y));
    w.move_to(Point::new(x1 + 1.0, y));
    assert_eq!(
        f32::from(w.widths()[0]),
        (x1 - x0).ceil() + 1.0,
        "control: the drag wrote it"
    );
    w.move_to(Point::new(x1 + 0.3, y));
    w.up(Point::new(x1 + 0.3, y));
    w.frame();
    assert_eq!(w.widths()[0], 0);
    assert!((w.col_box(0)[1] - x1).abs() < 1e-3, "{:?}", w.col_box(0));
    let mut set = [0; MAX_COLS];
    set[1] = 70;
    w.set_widths(set);
    w.frame();
    let x = w.col_box(1)[1];
    w.move_to(Point::new(x, y));
    w.down(Point::new(x, y));
    w.move_to(Point::new(x - 1.0, y));
    assert_eq!(w.widths()[1], 69, "control: the drag wrote it");
    w.move_to(Point::new(x, y));
    w.up(Point::new(x, y));
    assert_eq!(w.widths()[1], 70);
}

/// The up ends a drag: a move over the head after it writes no width, and
/// away from an edge the cursor is the default again.
#[test]
fn the_up_ends_a_drag() {
    let mut w = Win::new(false, true, 600);
    w.drag_edge(0, 10.0);
    let widths = w.widths();
    // Control: on the moved edge, the resize cursor.
    let edge = w.col_box(0)[1];
    w.move_to(Point::new(edge, 0.5 * ROW_H));
    assert_eq!(
        w.phases.take_cursor(),
        Some(CursorIcon::ColResize),
        "control: on the edge"
    );
    let [x0, x1] = w.col_box(1);
    w.move_to(Point::new(0.5 * (x0 + x1), 0.5 * ROW_H));
    w.move_to(Point::new(0.5 * (x0 + x1) + 5.0, 0.5 * ROW_H));
    w.frame();
    assert_eq!(w.widths(), widths);
    assert_eq!(w.phases.take_cursor(), Some(CursorIcon::Default));
}

/// A press within reach of the edge two columns share resizes the column
/// on its left, even inside the right one's sortable title, and sorts
/// nothing.
#[test]
fn a_press_on_a_shared_edge_resizes_the_left_column() {
    let mut w = Win::new(true, true, 600);
    let [x0, x1] = w.col_box(0);
    let next = w.col_box(1);
    let at = Point::new(x1 + 2.5, 0.5 * ROW_H);
    assert!(
        at.x > next[0] && at.x < next[1],
        "control: in column 1's title"
    );
    w.move_to(at);
    w.down(at);
    w.move_to(Point::new(at.x + 6.0, at.y));
    w.up(Point::new(at.x + 6.0, at.y));
    w.frame();
    assert_eq!(f32::from(w.widths()[0]), (x1 - x0).ceil() + 6.0);
    assert_eq!(w.widths()[1], 0);
    assert!(w.sorts().is_empty(), "{:?}", w.sorts());
}

/// A drag never hides a column: widening a column past the room the shown
/// columns leave before the row's keys (or its right pad) stops there, so
/// the same columns stay shown and the last one ends within a point of
/// where the keys begin; released there, its edge is still in reach to
/// drag back.
#[test]
fn a_drag_stops_where_the_columns_fill_the_row() {
    type Body = TableBody<Shelf, Product, (), Action<Shelf, (), RowHit>, ()>;
    for (keys, width, place) in [
        (&[][..], 300, 2),
        (&[][..], 300, 0),
        (&KEYS[..], 400, 2),
        (&KEYS[..], 400, 0),
    ] {
        let mut w = Win::mount(&COLS, keys, false, true, width);
        let table = w.find::<Body>().expect("the table");
        let shown = |w: &Win| {
            w.phases
                .body::<Body>(table)
                .expect("the table")
                .active_cols_mask()
        };
        assert_eq!(shown(&w), 0b111, "control: all three fit at {width}");
        let room = {
            let head = w.head();
            w.phases.body::<PlainHead>(head).expect("the head").keys_x()
        };
        {
            let [_, before] = w.col_box(2);
            w.drag_edge(place, 200.0);
            assert_eq!(shown(&w), 0b111, "dragging column {place}");
            let [_, end] = w.col_box(2);
            assert!(end > before + 1.0, "control: it grew: {before} to {end}");
            // Whole points, and a sliver under the room: within a point.
            assert!(end <= room && end >= room - 1.0, "{end} before {room}");
            let widths = w.widths();
            w.drag_edge(place, 30.0);
            assert_eq!(w.widths(), widths, "no further");
            w.drag_edge(place, -40.0);
            assert!(w.widths()[usize::from(place)] < widths[usize::from(place)]);
        }
    }
}

/// A column with no room for a figure (its two pads), laid out under the
/// head's least.
static SLIM: [Col; 2] = [
    Col {
        id: 10,
        title: "LOW",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 12,
        title: "A",
        chars: 0,
        align: Align::Max,
        priority: 0,
    },
];

/// A column laid out under the head's least, on a row the columns fill
/// or leave less than the least's room in: a drag out of it writes
/// nothing (any width it wrote would be laid out at the least, past the
/// room), so no column drops.
#[test]
fn a_column_under_the_least_on_a_full_row_does_not_grow() {
    for back in [0.0, -3.0] {
        a_column_under_the_least_does_not_grow(back);
    }
}

/// [`a_column_under_the_least_on_a_full_row_does_not_grow`], the first
/// column backed off `back` points from filling the row.
fn a_column_under_the_least_does_not_grow(back: f32) {
    type Body = TableBody<Shelf, Product, (), Action<Shelf, (), RowHit>, ()>;
    let mut w = Win::mount(&SLIM, &[], false, true, 300);
    let table = w.find::<Body>().expect("the table");
    let shown = |w: &Win| {
        w.phases
            .body::<Body>(table)
            .expect("the table")
            .active_cols_mask()
    };
    let [x0, x1] = w.col_box(1);
    assert!(x1 - x0 < 24.0, "control: under the least: {x0} {x1}");
    // The first column fills the row.
    w.drag_edge(0, 400.0);
    let room = {
        let head = w.head();
        w.phases.body::<PlainHead>(head).expect("the head").keys_x()
    };
    let end = w.col_box(1)[1];
    assert!(
        end <= room && end >= room - 1.0,
        "control: {end} before {room}"
    );
    if back < 0.0 {
        w.drag_edge(0, back);
        let left = room - w.col_box(1)[1];
        // Room for a wider column, not for the least.
        let wider = (x1 - x0).ceil() + 1.0 - (x1 - x0);
        assert!(
            left > wider && left < 24.0 - (x1 - x0),
            "control: {left} left"
        );
    }
    let widths = w.widths();
    w.drag_edge(1, 1.0);
    assert_eq!(shown(&w), 0b11, "no column drops ({back})");
    assert_eq!(w.widths(), widths, "nothing written ({back})");
    assert!(w.col_box(1)[1] <= room);
}

/// Rows lays its columns out from the widths too: a drag that cuts a
/// column's words shapes them at its new width before any row needs one,
/// so a row that turns to another word paints with no shape.
#[test]
fn rows_shape_the_words_at_a_new_width() {
    let mut w = Win::mount(&MIXED, &[], false, true, 600);
    // Narrower: the colours no longer fit, and a cut word has its own shape.
    w.drag_edge(0, -25.0);
    let [x0, x1] = w.col_box(0);
    assert!(x1 - x0 < 32.0, "control: {x0} {x1}");
    let shapes = w.shapes();
    {
        let mut lease = w.phases.lease();
        lease.update(w.st, |s, marks| {
            for row in s.rows.iter_mut() {
                row.edit(marks, |p| p.word = 1);
            }
        });
    }
    w.frame();
    assert!(
        w.painted_rows() >= 12,
        "control: the rows painted their new word"
    );
    assert_eq!(
        w.shapes(),
        shapes,
        "Rows shaped every word at the new width"
    );
}
