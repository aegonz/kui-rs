//! Column widths by column id, and the word a resize drag gives at its end
//! (`TableState::column_width`, `Table::on_resize`): a width belongs to its
//! column's id, so it follows the column through the app's column changes
//! and is kept while the column is away or the table is not mounted; the
//! head fires `on_resize` once, at a drag's up, when the width changed.
//! Its own test binary: the counting allocator counts every thread.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{Button, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::Align;
use kui_core::node::NodeId;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    Action, ActionCx, Body, Config, MEASURE, Marks, PAINT, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_table::{
    Cell, Col, Resized, RowInk, RowKey, Slot, SlotRowBody, SortSpec, Source, Table, TableBody,
    TableHeadBody, TableState, Tone,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_widgets::{Component, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const ROW_H: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
    amount: i64,
}

/// What the table's `on_resize` fired: how many times, and the last. A
/// fixed cell, so firing allocates nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Fired {
    count: u32,
    last: Option<Resized>,
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        // Which of `SETS` the table shows; `HIDDEN` mounts no table.
        set: Local<u8>,
        sorts: Local<u32>,
        resized: Local<Fired>,
        // The columns the table pins.
        pin: Local<u8>,
    }
}

fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    &state.rows[(key as usize).min(state.rows.len() - 1)]
}

fn shelf_cell(row: &Product, col: u8) -> Cell {
    match col {
        10 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        11 => Cell::Num(Num::scaled(Fixed::new(row.low + 10, 2)), Tone::Plain),
        12 => Cell::Num(Num::int(row.amount), Tone::Muted),
        _ => Cell::Empty,
    }
}

fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, _row: &Product) -> RowInk {
    RowInk::default()
}

fn on_sort(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), _sort: SortSpec) {
    cx.update(st, |s, marks| {
        s.sorts.edit(marks, |n| *n += 1);
    });
}

fn on_resize(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), resized: Resized) {
    cx.update(st, |s, marks| {
        s.resized.edit(marks, |f| {
            f.count += 1;
            f.last = Some(resized);
        });
    });
}

const fn col(id: u8, title: &'static str, chars: u8, priority: u8) -> Col {
    Col {
        id,
        title,
        chars,
        align: Align::Max,
        priority,
    }
}

const LOW: Col = col(10, "LOW", 8, 0);
const TOP: Col = col(11, "TOP", 8, 0);
const AMT: Col = col(12, "AMT", 6, 1);

/// The app's column sets: as first shown, reordered, and with `TOP` gone.
static FIRST: [Col; 3] = [LOW, TOP, AMT];
static REORDERED: [Col; 3] = [AMT, LOW, TOP];
static WITHOUT_TOP: [Col; 2] = [LOW, AMT];
static SETS: [&[Col]; 3] = [&FIRST, &REORDERED, &WITHOUT_TOP];
const HIDDEN: u8 = u8::MAX;

#[derive(Clone, Copy, PartialEq)]
struct Screen {
    shelf: StateId<Shelf>,
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let set = *ui.read(&ui.state(self.shelf).set);
        let Some(&cols) = SETS.get(usize::from(set)) else {
            return;
        };
        let pin = *ui.read(&ui.state(self.shelf).pin);
        ui.add(
            Table::new(cols, self.source, shelf_cell, shelf_ink)
                .styles(self.figures, self.text)
                .pinned(pin)
                .resizable(true)
                .on_sort(Action::new(self.shelf, (), on_sort))
                .on_resize(Action::new(self.shelf, (), on_resize)),
        );
    }
}

type Sort = Action<Shelf, (), SortSpec>;
type Rsz = Action<Shelf, (), Resized>;
type Head = TableHeadBody<Shelf, Sort, Rsz>;
type Whole = TableBody<Shelf, Product, (), (), (), Sort, (), Rsz>;
type Slots = SlotRowBody<Shelf, Product>;

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shelf>,
    now: Instant,
    /// Kept: a queue allocates its room when made.
    pending: Pending,
}

impl Win {
    /// The first column set over 40 rows in a 16-slot pool, `width` points
    /// wide.
    fn new(width: u32) -> Self {
        Self::mount(width, |_, _| {})
    }

    /// [`Self::new`], with `before` written to the state before the table
    /// first mounts.
    fn mount(width: u32, before: impl FnOnce(&mut Shelf, &mut Marks)) -> Self {
        let fonts = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build();
        let base = TextStyle::default().font_size(12.0).line_height(1.25);
        let mut declared = DeclaredStyles::new();
        let figures = declared.declare(&base.numeric().single_line());
        let text = declared.declare(&base.single_line());
        let config = Config {
            nodes: 256,
            rows: 128,
            text: Some(TextConfig::new(Arc::new(fonts), declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(width, 300, 1.0);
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
                        })
                    })
                    .collect(),
                set: cx.local(0),
                sorts: cx.local(0),
                resized: cx.local(Fired::default()),
                pin: cx.local(0),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..40).map(Slot::row));
                before(s, marks);
            });
            (themes, st)
        };
        let source = Source::keyed(Shelf::table(st), shelf_row);
        let phases = unrooted.root(themes.root(Screen {
            shelf: st,
            source,
            figures,
            text,
        }));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            now: Instant::now(),
            pending: Pending::new(),
        };
        win.frame();
        kui_table::ab::wait_for_numeric(&mut win.phases, figures);
        win.frame();
        win
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    fn update<T>(&mut self, write: impl FnOnce(&mut Shelf, &mut Marks) -> T) -> T {
        let mut out = None;
        self.phases.lease().update(self.st, |s, marks| {
            out = Some(write(s, marks));
        });
        out.expect("shelf")
    }

    /// Show the column set `set` (`HIDDEN`: no table), then a frame.
    fn show(&mut self, set: u8) {
        self.update(|s, marks| s.set.set(marks, set));
        self.frame();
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

    fn head(&self) -> NodeId {
        self.find_all::<Head>()[0]
    }

    /// The box of the column at `place`, as the head last laid it out.
    fn col_box(&self, place: u8) -> [f32; 2] {
        self.phases
            .body::<Head>(self.head())
            .and_then(|b| b.col_box(place))
            .expect("the column is shown")
    }

    /// The width the head last laid the column at `place` out at.
    fn laid(&self, place: u8) -> f32 {
        let [x0, x1] = self.col_box(place);
        x1 - x0
    }

    /// A pinned table's heads: the one that lays out the first column,
    /// and the scrolled one (none while the table is whole).
    fn heads(&self) -> (NodeId, Option<NodeId>) {
        let found = self.find_all::<Head>();
        let pinned = found
            .iter()
            .copied()
            .find(|&n| {
                self.phases
                    .body::<Head>(n)
                    .is_some_and(|b| b.col_box(0).is_some())
            })
            .expect("a head with the first column");
        (pinned, found.into_iter().find(|&n| n != pinned))
    }

    /// The width `head` last laid the column at `place` out at.
    fn laid_by(&self, head: NodeId, place: u8) -> f32 {
        let [x0, x1] = self
            .phases
            .body::<Head>(head)
            .and_then(|b| b.col_box(place))
            .expect("the head lays the column out");
        x1 - x0
    }

    /// Whether the last Build split the pinned table into panes.
    fn is_split(&self) -> bool {
        let table = self.find_all::<Whole>()[0];
        self.phases
            .body::<Whole>(table)
            .expect("the table")
            .is_split()
    }

    /// Whether every slot lays the column at `place` where the head does.
    fn rows_follow(&self, place: u8) -> bool {
        let head = self.col_box(place);
        let slots = self.find_all::<Slots>();
        !slots.is_empty()
            && slots.into_iter().all(|slot| {
                self.phases
                    .body::<Slots>(slot)
                    .and_then(|b| b.col_box(place))
                    .is_some_and(|b| (b[0] - head[0]).abs() < 1e-3 && (b[1] - head[1]).abs() < 1e-3)
            })
    }

    /// The columns the table shows, a bit a place.
    fn shown(&self) -> u32 {
        let table = self.find_all::<Whole>()[0];
        self.phases
            .body::<Whole>(table)
            .expect("the table")
            .active_cols_mask()
    }

    fn width(&mut self, id: u8) -> Option<u16> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("shelf")
            .table
            .column_width(&lease, id)
    }

    fn widths(&mut self) -> Vec<(u8, u16)> {
        let lease = self.phases.lease();
        lease
            .state(self.st)
            .expect("shelf")
            .table
            .column_widths(&lease)
            .collect()
    }

    fn fired(&mut self) -> Fired {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("shelf").resized.get(&lease)
    }

    fn sorts(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("shelf").sorts.get(&lease)
    }

    fn send(&mut self, input: Input) {
        self.pending.push(input);
        self.phases.dispatch(&mut self.pending, self.now);
    }

    fn stamp(&mut self) -> Stamp {
        self.now += Duration::from_millis(16);
        Stamp::at(self.now)
    }

    fn move_to(&mut self, x: f32) {
        let stamp = self.stamp();
        let at = Point::new(x, 0.5 * ROW_H);
        self.send(Input::Move { at, stamp });
    }

    fn down(&mut self, x: f32) {
        let stamp = self.stamp();
        self.send(Input::Down {
            button: Button::Primary,
            at: Point::new(x, 0.5 * ROW_H),
            modifiers: Modifiers::NONE,
            stamp,
        });
    }

    fn up(&mut self, x: f32) {
        let stamp = self.stamp();
        self.send(Input::Up {
            button: Button::Primary,
            at: Point::new(x, 0.5 * ROW_H),
            modifiers: Modifiers::NONE,
            stamp,
        });
    }

    /// A press on the head at `x`, then moves by each of `dxs` with a
    /// frame after each, left down.
    fn press_and_move(&mut self, x: f32, dxs: &[f32]) {
        self.move_to(x);
        self.down(x);
        for &dx in dxs {
            self.move_to(x + dx);
            self.frame();
        }
    }

    /// A drag of the right edge of the column at `place` by `dx`, then a
    /// frame.
    fn drag_edge(&mut self, place: u8, dx: f32) {
        let x = self.col_box(place)[1];
        self.press_and_move(x, &[dx]);
        self.up(x + dx);
        self.frame();
    }
}

/// A width set by a drag belongs to the column's id: when the app reorders
/// its columns, the head and every row lay that column out at it in its
/// new place, in the frame the columns change, and the column now where it
/// was keeps its own.
///
/// Breaks if a Measure reads the widths by place.
#[test]
fn a_width_follows_its_column_across_a_reorder() {
    let mut w = Win::new(600);
    let own = [w.laid(0), w.laid(1), w.laid(2)];
    w.drag_edge(1, 30.0);
    let wide = own[1].ceil() + 30.0;
    assert_eq!(w.width(11), Some(wide as u16), "control: the drag wrote it");
    assert!((w.laid(1) - wide).abs() < 1e-3, "control: {}", w.laid(1));
    // TOP goes from place 1 to place 2; LOW, now at place 1, keeps its own.
    w.show(1);
    assert!(
        (w.laid(2) - wide).abs() < 1e-3,
        "TOP at place 2: {}",
        w.laid(2)
    );
    assert!(
        (w.laid(1) - own[0]).abs() < 1e-3,
        "LOW at place 1: {}",
        w.laid(1)
    );
    assert!(
        (w.laid(0) - own[2]).abs() < 1e-3,
        "AMT at place 0: {}",
        w.laid(0)
    );
    assert!(
        w.rows_follow(1) && w.rows_follow(2),
        "the rows lay them out as the head"
    );
    assert_eq!(w.widths(), [(11, wide as u16)]);
}

/// A column that leaves keeps its width while the state lives: the
/// columns left lay out at their own, and the column shows at its width
/// again when it comes back.
///
/// Breaks if a column change forgets the widths of the ids it no longer
/// shows.
#[test]
fn a_column_that_leaves_and_comes_back_keeps_its_width() {
    let mut w = Win::new(600);
    let own = [w.laid(0), w.laid(1), w.laid(2)];
    w.drag_edge(1, 24.0);
    let wide = w.width(11).expect("control: the drag wrote it");
    w.show(2);
    assert_eq!(w.width(11), Some(wide), "kept while TOP is away");
    assert!((w.laid(0) - own[0]).abs() < 1e-3, "LOW: {}", w.laid(0));
    assert!((w.laid(1) - own[2]).abs() < 1e-3, "AMT: {}", w.laid(1));
    w.show(0);
    assert!(
        (w.laid(1) - f32::from(wide)).abs() < 1e-3,
        "TOP back: {}",
        w.laid(1)
    );
    assert!(w.rows_follow(1));
}

/// The priority tiers count each column at its id's width after a
/// reorder: with LOW wide, the reordered table drops AMT (the lower tier),
/// as LOW's width, not AMT's own, pushes the row past the table.
///
/// Breaks if the tiers read the widths by place.
#[test]
fn the_tiers_count_a_width_by_its_column() {
    let mut w = Win::new(300);
    assert_eq!(w.shown(), 0b111, "control: all three fit");
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 10, Some(200))));
    w.show(1);
    assert_eq!(w.shown(), 0b110, "AMT, at place 0, drops");
    assert!(
        (w.laid(1) - 200.0).abs() < 1e-3,
        "LOW at place 1: {}",
        w.laid(1)
    );
}

/// The bulk setter replaces every width: the ids it names have them, every
/// other id takes its own again, and an equal set marks nothing. The pairs
/// read back by id, those of ids not shown too, and a write of `Some(0)`
/// is one of `None`.
///
/// Breaks if the bulk setter merges into the widths it finds.
#[test]
fn a_bulk_set_replaces_every_width() {
    let mut w = Win::new(600);
    let own = [w.laid(0), w.laid(1), w.laid(2)];
    w.update(|s, marks| {
        assert!(s.table.set_column_width(marks, 11, Some(70)));
        assert!(s.table.set_column_width(marks, 40, Some(55)));
        assert!(!s.table.set_column_width(marks, 40, Some(55)), "equal");
    });
    w.frame();
    let saved = w.widths();
    assert_eq!(
        saved,
        [(11, 70), (40, 55)],
        "ascending, the id not shown too"
    );
    assert!(w.update(|s, marks| s.table.set_column_widths(marks, [(10, 90), (12, 0)])));
    w.frame();
    assert_eq!(w.widths(), [(10, 90)], "TOP and 40 take their own again");
    assert_eq!(w.width(11), None);
    assert!((w.laid(0) - 90.0).abs() < 1e-3, "LOW: {}", w.laid(0));
    assert!((w.laid(1) - own[1]).abs() < 1e-3, "TOP: {}", w.laid(1));
    assert!((w.laid(2) - own[2]).abs() < 1e-3, "AMT: {}", w.laid(2));
    // The settings given back: as saved, in one write.
    assert!(w.update(|s, marks| s.table.set_column_widths(marks, saved.iter().copied())));
    w.frame();
    assert_eq!(w.widths(), saved);
    assert!((w.laid(1) - 70.0).abs() < 1e-3, "TOP: {}", w.laid(1));
    let before = w.phases.visits();
    assert!(!w.update(|s, marks| s.table.set_column_widths(marks, saved.iter().copied())));
    w.frame();
    let v = w.phases.visits().since(before);
    assert_eq!(
        (v.lane(MEASURE), v.lane(PAINT)),
        (0, 0),
        "an equal set marks nothing"
    );
    w.update(|s, marks| {
        assert!(s.table.set_column_width(marks, 11, Some(0)));
        assert!(
            !s.table.set_column_width(marks, 11, None),
            "Some(0) is None"
        );
    });
    assert_eq!(w.width(11), None);
    assert_eq!(w.fired().count, 0, "the app's writes fire nothing");
}

/// A drag fires `on_resize` once, at its up, with its column's id and the
/// width it has then: a move, and the frame after it, fire nothing.
///
/// Breaks if a move fires it, or it fires the width the drag began with.
#[test]
fn on_resize_fires_once_at_the_up_with_the_final_width() {
    let mut w = Win::new(600);
    let [x0, x1] = w.col_box(0);
    w.press_and_move(x1, &[5.0, 12.0, 20.0]);
    assert!(w.width(10).is_some(), "control: the moves wrote it");
    assert_eq!(w.fired().count, 0, "a move fires nothing");
    w.up(x1 + 20.0);
    w.frame();
    let width = Some((x1 - x0).ceil() as u16 + 20);
    assert_eq!(w.width(10), width);
    assert_eq!(
        w.fired(),
        Fired {
            count: 1,
            last: Some(Resized { col: 10, width })
        }
    );
    w.frame();
    assert_eq!(w.fired().count, 1, "once");
}

/// A drag the system takes back puts the width back and fires nothing.
///
/// Breaks if a cancel fires `on_resize`.
#[test]
fn a_cancel_fires_nothing() {
    let mut w = Win::new(600);
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[20.0]);
    assert!(w.width(10).is_some(), "control: the drag wrote it");
    let stamp = w.stamp();
    w.send(Input::Cancel { stamp });
    w.frame();
    assert_eq!(w.width(10), None, "put back");
    assert_eq!(w.fired().count, 0);
}

/// Only a change fires: a click on a title (it sorts), a press on an edge
/// that moves nothing, and a drag back to where it began fire nothing; a
/// drag that changes the width does.
///
/// Breaks if the up fires whether or not the width changed, or a title's
/// up fires it.
#[test]
fn a_title_click_an_edge_press_and_a_drag_back_fire_nothing() {
    let mut w = Win::new(600);
    let [x0, x1] = w.col_box(1);
    let mid = 0.5 * (x0 + x1);
    w.move_to(mid);
    w.down(mid);
    w.up(mid);
    w.frame();
    assert_eq!(w.sorts(), 1, "control: the click sorted");
    assert_eq!(w.fired().count, 0, "a title click");
    w.press_and_move(x1, &[]);
    w.up(x1);
    w.frame();
    assert_eq!(w.fired().count, 0, "a press on an edge");
    w.press_and_move(x1, &[10.0, 0.0]);
    w.up(x1);
    w.frame();
    assert_eq!(w.width(11), None, "back where it began");
    assert_eq!(w.fired().count, 0, "a drag back");
    w.drag_edge(1, 10.0);
    assert_eq!(w.fired().count, 1, "control: a change fires");
    assert_eq!(w.sorts(), 1, "a drag sorts nothing");
}

/// Widths set while no table is mounted over the state apply when one
/// mounts: before its first mount, and while it is hidden.
///
/// Breaks if a mount clears the widths.
#[test]
fn widths_set_while_unmounted_apply_on_mount() {
    let mut w = Win::mount(600, |s, marks| {
        s.table.set_column_width(marks, 12, Some(60));
    });
    assert!(
        (w.laid(2) - 60.0).abs() < 1e-3,
        "AMT on the first mount: {}",
        w.laid(2)
    );
    w.show(HIDDEN);
    assert!(w.find_all::<Head>().is_empty(), "control: no table");
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 11, Some(66))));
    w.show(0);
    assert!(
        (w.laid(1) - 66.0).abs() < 1e-3,
        "TOP on a remount: {}",
        w.laid(1)
    );
    assert!((w.laid(2) - 60.0).abs() < 1e-3, "AMT kept: {}", w.laid(2));
}

/// A drag holds its column by id: when the app reorders the columns
/// during it, the moves after go on writing that column's width (the
/// column now where it was keeps its own), and the up fires for it.
///
/// Breaks if the drag finds its column by place at each move.
#[test]
fn a_drag_keeps_its_column_when_the_columns_change_midway() {
    let mut w = Win::new(600);
    let [x0, x1] = w.col_box(1);
    let start = (x1 - x0).ceil() as u16;
    w.press_and_move(x1, &[10.0]);
    assert_eq!(w.width(11), Some(start + 10), "control: the drag wrote TOP");
    w.show(1);
    w.move_to(x1 + 20.0);
    w.frame();
    assert_eq!(w.width(11), Some(start + 20), "TOP, now at place 2");
    assert_eq!(w.width(10), None, "LOW, now at place 1, keeps its own");
    assert!(
        (w.laid(2) - f32::from(start + 20)).abs() < 1e-3,
        "{}",
        w.laid(2)
    );
    w.up(x1 + 20.0);
    w.frame();
    assert_eq!(
        w.fired(),
        Fired {
            count: 1,
            last: Some(Resized {
                col: 11,
                width: Some(start + 20)
            })
        }
    );
}

/// A write the app makes while the button is down on an edge is the
/// app's, not the drag's: with no move after it, or after a drag back to
/// where it began, the up fires nothing, and the column keeps the app's
/// width.
///
/// Breaks if the up reports the width the column has rather than one the
/// drag wrote.
#[test]
fn an_app_write_during_a_press_fires_nothing() {
    let mut w = Win::new(600);
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[]);
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 10, Some(90))));
    w.frame();
    w.up(x);
    w.frame();
    assert_eq!(w.width(10), Some(90), "control: the app's write");
    assert_eq!(w.fired().count, 0, "a press with no move");
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[10.0, 0.0]);
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 10, Some(120))));
    w.frame();
    w.up(x);
    w.frame();
    assert_eq!(w.width(10), Some(120), "control: the app's write");
    assert_eq!(w.fired().count, 0, "a drag back");
}

/// A drag whose column the app takes out of the table goes on: the moves
/// after write that column's width (kept while it is away), the column
/// now at its place keeps its own, and the up fires for it.
///
/// Breaks if a drag stops when its column leaves.
#[test]
fn a_drag_whose_column_leaves_goes_on() {
    let mut w = Win::new(600);
    let [x0, x1] = w.col_box(1);
    let start = (x1 - x0).ceil() as u16;
    let amt = w.laid(2);
    w.press_and_move(x1, &[10.0]);
    assert_eq!(w.width(11), Some(start + 10), "control: the drag wrote TOP");
    w.show(2);
    assert_eq!(w.shown(), 0b11, "control: TOP left");
    w.move_to(x1 + 20.0);
    w.frame();
    assert_eq!(w.width(11), Some(start + 20), "TOP, away, follows the move");
    assert_eq!(w.width(12), None);
    assert!(
        (w.laid(1) - amt).abs() < 1e-3,
        "AMT at its own: {}",
        w.laid(1)
    );
    w.up(x1 + 20.0);
    w.frame();
    assert_eq!(
        w.fired(),
        Fired {
            count: 1,
            last: Some(Resized {
                col: 11,
                width: Some(start + 20)
            })
        }
    );
    w.show(0);
    assert!(
        (w.laid(1) - f32::from(start + 20)).abs() < 1e-3,
        "TOP back at the drag's width: {}",
        w.laid(1)
    );
}

/// A drag the system takes back after the app reordered the columns puts
/// the width back on the drag's column, by id: the column now at the
/// drag's place keeps its own width, and nothing fires.
///
/// Breaks if a cancel puts the width back on the column at the drag's
/// place.
#[test]
fn a_cancel_after_a_reorder_puts_the_width_back_by_id() {
    let mut w = Win::mount(600, |s, marks| {
        s.table.set_column_width(marks, 10, Some(90));
    });
    let x = w.col_box(1)[1];
    w.press_and_move(x, &[10.0]);
    assert!(w.width(11).is_some(), "control: the drag wrote TOP");
    w.show(1);
    let stamp = w.stamp();
    w.send(Input::Cancel { stamp });
    w.frame();
    assert_eq!(w.width(11), None, "TOP back at its own");
    assert_eq!(
        w.width(10),
        Some(90),
        "LOW, now at place 1, keeps its width"
    );
    assert_eq!(w.fired().count, 0);
}

/// A drag the system takes back puts the width back only while the drag's
/// own write stands. A write the app makes while the button is down, on
/// a press that never moved or after the drag's last move, is the app's:
/// the cancel keeps it, and fires nothing.
///
/// Breaks if a cancel puts the width back whatever the drag wrote.
#[test]
fn a_cancel_keeps_an_app_write_made_during_the_press() {
    let mut w = Win::new(600);
    let cancel = |w: &mut Win| {
        let stamp = w.stamp();
        w.send(Input::Cancel { stamp });
        w.frame();
    };
    // A press on the edge with no move, the app's write, the cancel.
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[]);
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 10, Some(90))));
    w.frame();
    cancel(&mut w);
    assert_eq!(w.width(10), Some(90), "no move: the app's width stays");
    // A move, then the app's write, the cancel.
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[20.0]);
    assert_eq!(w.width(10), Some(110), "control: the drag wrote it");
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 10, Some(70))));
    w.frame();
    cancel(&mut w);
    assert_eq!(w.width(10), Some(70), "after a move: the app's width stays");
    // Control: with the drag's own write in force, the cancel puts back
    // the width the drag began from.
    let x = w.col_box(0)[1];
    w.press_and_move(x, &[15.0]);
    assert_eq!(w.width(10), Some(85), "control: the drag wrote it");
    cancel(&mut w);
    assert_eq!(w.width(10), Some(70), "control: put back");
    assert_eq!(w.fired().count, 0, "a cancel fires nothing");
}

/// A pinned table splits and places its panes by the widths' ids too: a
/// column widened at the end of the row splits the table, and once the
/// app moves it first, the pinned pane lays it out at that width and the
/// sideways port starts past it, while the column pinned before goes back
/// to its own width in the port.
///
/// Breaks if a pinned table's fit reads the widths by place.
#[test]
fn a_pinned_table_reads_its_widths_by_id() {
    let mut w = Win::mount(300, |s, marks| {
        s.pin.set(marks, 1);
    });
    assert!(!w.is_split(), "control: the columns fit");
    let low = w.laid(0);
    assert!(w.update(|s, marks| s.table.set_column_width(marks, 12, Some(200))));
    w.frame();
    assert!(w.is_split(), "AMT, widened at place 2, splits the table");
    let (pinned, _) = w.heads();
    assert!(
        (w.laid_by(pinned, 0) - low).abs() < 1e-3,
        "LOW pinned at its own"
    );
    w.show(1);
    assert!(w.is_split(), "AMT, now pinned, keeps it split");
    let (pinned, port) = w.heads();
    let port = port.expect("the scrolled head");
    let amt = w.laid_by(pinned, 0);
    assert!((amt - 200.0).abs() < 1e-3, "AMT pinned at its width: {amt}");
    let port_x = w.phases.abs_rect(port).expect("the scrolled head")[0];
    assert!(
        (port_x - 200.0).abs() < 1e-3,
        "the port starts past AMT: {port_x}"
    );
    assert!(
        (w.laid_by(port, 1) - low).abs() < 1e-3,
        "LOW at its own in the port"
    );
}

/// Once warm, a resize drag allocates nothing: its press, moves, frames,
/// and the up that fires `on_resize`.
///
/// Breaks if the drag or its word at the up allocates.
#[test]
fn a_drag_and_its_on_resize_allocate_nothing_once_warm() {
    let mut w = Win::new(600);
    let x = w.col_box(0)[1];
    // Out by 12 points and back: each drag changes the width, so each up
    // fires.
    let drags = |w: &mut Win| {
        for (from, dx) in [(x, 12.0), (x + 12.0, -12.0)] {
            w.press_and_move(from, &[dx * 0.25, dx * 0.5, dx]);
            w.up(from + dx);
            w.frame();
        }
    };
    drags(&mut w);
    drags(&mut w);
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let fired = w.fired().count;
    let start = Snapshot::now();
    drags(&mut w);
    let counted = Snapshot::now().since(start).region(0);
    assert_eq!(w.fired().count, fired + 2, "control: each up fired");
    assert_eq!(
        counted.allocs, 0,
        "a drag allocates nothing: {} bytes",
        counted.alloc_bytes
    );
}

/// Two columns that share an id would share one width and one
/// `on_resize` word, so `Table::new` stops in every build: a release build
/// too, not only one with `debug_assertions`.
///
/// Breaks if a build takes columns that share an id.
#[test]
#[should_panic(expected = "share an id")]
fn columns_that_share_an_id_stop_every_build() {
    static SHARED: [Col; 2] = [LOW, col(10, "TWIN", 8, 0)];
    let w = Win::new(600);
    let source = Source::keyed(Shelf::table(w.st), shelf_row);
    let _ = black_box(Table::new(
        black_box(&SHARED),
        source,
        shelf_cell,
        shelf_ink,
    ));
}
