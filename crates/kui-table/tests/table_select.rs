//! A multi-select table (design 1.5 §3.7.4): a click selects its row
//! alone, a Command-click adds or drops one, a Shift-click (or Shift and
//! an arrow) selects the rows from the anchor, and Command-A (or the Edit
//! menu's Select All) every row shown, allocating nothing; the writers fire
//! nothing, and a change of the set repaints the rows' fills, never a slot.
//! A single-select table is unchanged. A fed table drops a released key
//! from its set, and keeps the cursor's row in a cell of its own
//! (`Source::cursor_row`), copied once a change and never at rest.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::{Capacity, Local, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::{Inbox, Never};
use kui_core::input::{
    Button, Command, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text, WheelPhase,
};
use kui_core::layout::Align;
use kui_core::numeric::Num;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, Marks, PAINT, PLACE, Phases, Rd, StateId,
    TextConfig, Untracked, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_data::ab::{BLANK, Below, Columns, Row, VALUE};
use kui_data::testing::{Control, Pump, Turn};
use kui_data::{PubMsg, SortSpec};
use kui_records::{DeltaCapacity, FrameDelta, QuadRec};
use kui_table::ab::wait_for_numeric;
use kui_table::{
    By, Cell, Col, FedParts, FedSource, Level, Nav, NavKeys, NavOutcome, Picked, RowHit, RowInk,
    RowKey, RowsBody, Selected, Selection, SelectionBody, Slot, Source, Table, TableState, Tone,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_widgets::{Component, Look, Token, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const ROW_H: f32 = 20.0;
/// Where the rows start: under a head one row tall.
const TOP: f32 = 20.0;

/// The platform's command key, as the table reads it.
const COMMAND: Modifiers = if cfg!(target_os = "macos") {
    Modifiers::SUPER
} else {
    Modifiers::CONTROL
};
const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;

/// Plex Sans with the rubber theme's icon sets, the fonts the theme's icons
/// draw from.
fn rubber_fonts() -> Arc<FontLibrary> {
    Arc::new(
        FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build(),
    )
}

/// The text styles: figures and words, 12 points.
fn styles() -> (DeclaredStyles, StyleId, StyleId) {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line());
    (declared, figures, text)
}

/// A primary click at `at` with `modifiers` held, the pointer then away:
/// the handlers only.
fn click_at(phases: &mut Phases, now: Instant, at: Point, modifiers: Modifiers) {
    let stamp = Stamp::at(now);
    let mut pending = Pending::new();
    pending.push(Input::Move { at, stamp });
    pending.push(Input::Down {
        button: Button::Primary,
        at,
        modifiers,
        stamp,
    });
    pending.push(Input::Up {
        button: Button::Primary,
        at,
        modifiers,
        stamp,
    });
    phases.dispatch(&mut pending, now);
    pending.push(Input::Move {
        at: Point::new(-10.0, -10.0),
        stamp,
    });
    phases.dispatch(&mut pending, now);
}

/// A press and release of `key` with `modifiers` held on the focused
/// table: the handlers only.
fn press_at(phases: &mut Phases, now: Instant, key: Key, modifiers: Modifiers) {
    let stamp = Stamp::at(now);
    let mut pending = Pending::new();
    for pressed in [true, false] {
        pending.push(Input::Key {
            key,
            code: None,
            pressed,
            repeat: false,
            modifiers,
            text: Text::EMPTY,
            command: None,
            stamp,
        });
    }
    phases.dispatch(&mut pending, now);
}

/// The middle of the row at position `p`.
fn row_at(p: u32) -> Point {
    Point::new(100.0, TOP + (p as f32 + 0.5) * ROW_H)
}

// ---------------------------------------------------------------------
// An app-ordered table.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        picks: Local<Vec<Picked>>,
        selects: Local<Vec<Selected>>,
        hits: Local<Vec<RowHit>>,
    }
}

fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    &state.rows[(key as usize).min(state.rows.len() - 1)]
}

fn shelf_cell(row: &Product, _col: u8) -> Cell {
    Cell::Num(Num::int(row.low), Tone::Plain)
}

fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, _row: &Product) -> RowInk {
    RowInk::default()
}

fn on_pick(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), picked: Picked) {
    cx.update(st, |s, marks| s.picks.edit(marks, |v| v.push(picked)));
}

fn on_select(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), selected: Selected) {
    cx.update(st, |s, marks| s.selects.edit(marks, |v| v.push(selected)));
}

fn on_hit(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), hit: RowHit) {
    cx.update(st, |s, marks| s.hits.edit(marks, |v| v.push(hit)));
}

static COLS: [Col; 1] = [Col {
    id: 0,
    title: "LOW",
    chars: 8,
    align: Align::Max,
    priority: 0,
}];

#[derive(Clone, Copy, PartialEq)]
struct Screen {
    shelf: StateId<Shelf>,
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            Table::new(&COLS, self.source, shelf_cell, shelf_ink)
                .styles(self.figures, self.text)
                .keys(
                    NavKeys::ARROWS
                        .union(NavKeys::HOME_END)
                        .union(NavKeys::SIDE),
                )
                .enter(true)
                .on_pick(Action::new(self.shelf, (), on_pick))
                .on_activate(Action::new(self.shelf, (), on_hit))
                .on_select(Action::new(self.shelf, (), on_select)),
        );
    }
}

type Act<T> = Action<Shelf, (), T>;
/// The rows' body of the table here.
type Rows = RowsBody<Shelf, Product, Act<Picked>, Act<RowHit>, (), Act<Selected>>;

/// 40 rows, keys 0 to 39 in their order, in a 16-slot pool, 14 in view.
const ROWS: u32 = 40;

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shelf>,
    look: Look,
    now: Instant,
}

impl Win {
    /// A multi-select table over keys below `bound`, or a single-select
    /// one for `None`.
    fn mount(bound: Option<u32>) -> Self {
        let (declared, figures, text) = styles();
        let config = Config {
            nodes: 256,
            rows: 128,
            text: Some(TextConfig::new(rubber_fonts(), declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 300, 1.0);
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| {
                let table = TableState::new(cx, 16, ROW_H);
                Shelf {
                    table: match bound {
                        Some(keys) => table.multi_select(cx, keys),
                        None => table,
                    },
                    rows: (0..ROWS)
                        .map(|i| cx.local(Product { low: i64::from(i) }))
                        .collect(),
                    // Room for every action a test fires: the counted
                    // gestures' actions push without growing them.
                    picks: cx.local(Vec::with_capacity(64)),
                    selects: cx.local(Vec::with_capacity(64)),
                    hits: cx.local(Vec::with_capacity(64)),
                }
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..ROWS).map(Slot::row));
            });
            (themes, st)
        };
        let look = themes.look();
        let phases = unrooted.root(themes.root(Screen {
            shelf: st,
            source: Source::keyed(Shelf::table(st), shelf_row),
            figures,
            text,
        }));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            look,
            now: Instant::now(),
        };
        win.frame();
        wait_for_numeric(&mut win.phases, figures);
        win.frame();
        win
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    /// A click on the row at position `p`, then a frame. Clicks are a
    /// second apart: none is a double click.
    fn click(&mut self, p: u32, modifiers: Modifiers) {
        self.now += Duration::from_secs(1);
        click_at(&mut self.phases, self.now, row_at(p), modifiers);
        self.frame();
    }

    /// A press of `key`, then a frame.
    fn press(&mut self, key: Key, modifiers: Modifiers) {
        self.press_only(key, modifiers);
        self.frame();
    }

    /// A press of `key`: the handlers only.
    fn press_only(&mut self, key: Key, modifiers: Modifiers) {
        self.now += Duration::from_millis(16);
        press_at(&mut self.phases, self.now, key, modifiers);
    }

    fn with<T>(&mut self, read: impl FnOnce(&kui_core::phase::Lease<'_>, &Shelf) -> T) -> T {
        let lease = self.phases.lease();
        let s = lease.state(self.st).expect("shelf");
        read(&lease, s)
    }

    fn update<T>(&mut self, write: impl FnOnce(&mut TableState, &mut Marks) -> T) -> T {
        let mut out = None;
        self.phases.lease().update(self.st, |s, marks| {
            out = Some(write(&mut s.table, marks));
        });
        out.expect("shelf")
    }

    /// The selected keys, in the rows' order.
    fn selected(&mut self) -> Vec<RowKey> {
        self.with(|lease, s| s.table.selected(lease).collect())
    }

    fn cursor(&mut self) -> Option<RowKey> {
        self.with(|lease, s| s.table.cursor(lease).key)
    }

    /// What `on_select` was handed so far.
    fn selects(&mut self) -> Vec<Selected> {
        self.with(|lease, s| s.selects.get(lease).clone())
    }

    /// The keys `on_activate` was handed so far.
    fn hits(&mut self) -> Vec<RowKey> {
        self.with(|lease, s| s.hits.get(lease).iter().map(|hit| hit.key).collect())
    }

    /// The flat fill Rows painted under each position in view, top first,
    /// from a full replay.
    fn fills(&mut self) -> Vec<kui_records::Paint> {
        self.delta.reset();
        self.phases.replay(&mut self.delta);
        let rows = nodes_of::<Rows>(&self.phases)[0];
        let mut quads = segment_quads(&self.delta, rows);
        quads.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
        quads
            .iter()
            .map(|q| q.fill_paint().expect("a flat fill"))
            .collect()
    }

    /// Whether the selection node drew the cursor's row, from a full
    /// replay.
    fn cursor_drawn(&mut self) -> bool {
        self.delta.reset();
        self.phases.replay(&mut self.delta);
        let node = nodes_of::<SelectionBody<Shelf>>(&self.phases)[0];
        !segment_quads(&self.delta, node).is_empty()
    }
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<kui_core::node::NodeId> {
    let nodes = phases.nodes();
    let mut found = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            found.push(node);
        }
        if let Some(children) = nodes.children(node) {
            let kids: Vec<_> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

fn segment_quads(delta: &FrameDelta, node: kui_core::node::NodeId) -> Vec<QuadRec> {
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

/// A click selects its row alone, fires `on_select` once, by the pointer,
/// and makes it the cursor; a click on the row selected alone changes
/// nothing and fires nothing.
#[test]
fn a_click_selects_its_row_alone() {
    let mut win = Win::mount(Some(ROWS));
    assert_eq!(
        win.with(|lease, s| s.table.selection(lease)),
        Selection::Multi
    );
    win.click(3, NONE);
    assert_eq!(win.selected(), [3]);
    assert_eq!(win.cursor(), Some(3));
    let fired = win.selects();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].by, By::Pointer);
    assert_eq!(fired[0].cursor.key, Some(3));
    win.click(5, NONE);
    assert_eq!(win.selected(), [5]);
    win.click(5, NONE);
    assert_eq!(win.selects().len(), 2, "the same row again fires nothing");
}

/// A Command-click adds its row, or drops it when it was selected; the
/// cursor moves to it either way, and the cursor's row shows selected only
/// while it is in the set.
#[test]
fn command_click_adds_and_drops_a_row() {
    let mut win = Win::mount(Some(ROWS));
    win.click(2, NONE);
    assert!(win.cursor_drawn(), "control: the cursor's row shows");
    win.click(5, COMMAND);
    assert_eq!(win.selected(), [2, 5]);
    assert_eq!(win.cursor(), Some(5));
    win.click(2, COMMAND);
    assert_eq!(win.selected(), [5]);
    assert_eq!(win.cursor(), Some(2));
    assert!(!win.with(|lease, s| s.table.is_selected(lease, 2)));
    assert!(
        !win.cursor_drawn(),
        "the cursor's row, dropped from the set, does not show selected"
    );
    assert_eq!(win.selects().len(), 3);
}

/// A Shift-click selects the rows from the anchor to its row (the anchor
/// stays); Shift and Command add them to the set. The anchor is the row a
/// plain or a Command click made last.
#[test]
fn shift_click_selects_the_rows_from_the_anchor() {
    let mut win = Win::mount(Some(ROWS));
    win.click(2, NONE);
    win.click(6, SHIFT);
    assert_eq!(win.selected(), [2, 3, 4, 5, 6]);
    win.click(4, SHIFT);
    assert_eq!(win.selected(), [2, 3, 4], "the anchor stays");
    win.click(10, COMMAND);
    assert_eq!(win.selected(), [2, 3, 4, 10]);
    win.click(12, SHIFT | COMMAND);
    assert_eq!(win.selected(), [2, 3, 4, 10, 11, 12]);
    win.click(8, SHIFT);
    assert_eq!(win.selected(), [8, 9, 10], "upward from the anchor");
    assert_eq!(win.cursor(), Some(8));
}

/// Shift and an arrow (or Home and End) select the rows from the anchor to
/// the cursor; an arrow alone selects the cursor's row alone. Each change
/// fires `on_select` by the key.
#[test]
fn shift_and_an_arrow_select_from_the_anchor() {
    let mut win = Win::mount(Some(ROWS));
    // The click focuses the table.
    win.click(3, NONE);
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.selected(), [3, 4, 5]);
    assert_eq!(win.cursor(), Some(5));
    for _ in 0..3 {
        win.press(Key::Named(NamedKey::ArrowUp), SHIFT);
    }
    assert_eq!(win.selected(), [2, 3]);
    assert_eq!(win.cursor(), Some(2));
    let fired = win.selects();
    assert_eq!(fired.len(), 6);
    assert!(fired[1..].iter().all(|s| s.by == By::Key));
    assert_eq!(fired[5].cursor.key, Some(2));
    win.press(Key::Named(NamedKey::End), SHIFT);
    assert_eq!(win.selected(), (3..ROWS).collect::<Vec<_>>());
    win.press(Key::Named(NamedKey::ArrowUp), NONE);
    assert_eq!(win.selected(), [38], "an arrow alone selects one row");
}

/// The plain-click fallback: once the anchor left the order, a Shift-click
/// (or Shift and an arrow) selects its row alone, as a click does, and
/// makes it the anchor.
#[test]
fn a_shift_click_after_the_anchor_left_the_order_is_a_click() {
    let mut win = Win::mount(Some(ROWS));
    win.click(4, NONE);
    // Key 4 leaves the order: keys 5 on move up a row.
    win.update(|table, marks| {
        table.set_rows(marks, (0..ROWS).filter(|&k| k != 4).map(Slot::row));
    });
    win.frame();
    // Control: with the anchor in the order, a Shift-click is a range.
    let mut control = Win::mount(Some(ROWS));
    control.click(4, NONE);
    control.click(7, SHIFT);
    assert_eq!(control.selected(), [4, 5, 6, 7]);
    // Position 7 shows key 8 now.
    win.click(7, SHIFT);
    assert_eq!(win.selected(), [8]);
    win.click(9, SHIFT);
    assert_eq!(win.selected(), [8, 9, 10], "key 8 is the anchor");
    // Shift and an arrow fall back the same way.
    win.update(|table, marks| {
        table.set_rows(
            marks,
            (0..ROWS).filter(|&k| k != 4 && k != 8).map(Slot::row),
        );
    });
    win.frame();
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.cursor(), Some(11));
    assert_eq!(win.selected(), [11]);
}

/// Command-A, or the Edit menu's Select All, selects every row in the
/// order and fires `on_select` by the key; warm, the gesture allocates
/// nothing, and neither does its frame.
#[test]
fn command_a_selects_every_row_and_allocates_nothing() {
    let mut win = Win::mount(Some(ROWS));
    win.click(0, NONE);
    win.press(Key::Character('a'), COMMAND);
    assert_eq!(win.selected(), (0..ROWS).collect::<Vec<_>>());
    let fired = win.selects();
    assert_eq!(fired.len(), 2);
    assert_eq!(fired[1].by, By::Key);
    // The menu's command.
    win.click(1, NONE);
    win.now += Duration::from_millis(16);
    let mut pending = Pending::new();
    pending.push(Input::Command {
        command: Command::SelectAll,
        text: Text::EMPTY,
        seen: 0,
        repeat: false,
        stamp: Stamp::at(win.now),
    });
    win.phases.dispatch(&mut pending, win.now);
    win.frame();
    assert_eq!(win.selected(), (0..ROWS).collect::<Vec<_>>());
    assert_eq!(win.selects().len(), 4);

    // Positive control: the counting allocator observes a planted one.
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    // Warm: the same gesture again, from one row. The input is queued
    // before the count starts.
    win.click(2, NONE);
    win.now += Duration::from_millis(16);
    let stamp = Stamp::at(win.now);
    let mut pending = Pending::new();
    for pressed in [true, false] {
        pending.push(Input::Key {
            key: Key::Character('a'),
            code: None,
            pressed,
            repeat: false,
            modifiers: COMMAND,
            text: Text::EMPTY,
            command: None,
            stamp,
        });
    }
    let start = Snapshot::now();
    win.phases.dispatch(&mut pending, win.now);
    let gesture = Snapshot::now().since(start).region(0);
    win.frame();
    let frame = Snapshot::now().since(start).region(0);
    assert_eq!(win.selected().len(), ROWS as usize, "control: it selected");
    assert_eq!(gesture.allocs, 0, "Command-A allocates nothing");
    assert_eq!(frame.allocs, 0, "nor does its frame");
}

/// The writers (`set_selected`, `select_all`, `clear_selected`) fire
/// nothing; a change of the set repaints Rows' fills and the cursor's
/// selection, and visits no slot.
#[test]
fn writers_fire_nothing_and_a_change_visits_no_slot() {
    let mut win = Win::mount(Some(ROWS));
    win.click(0, NONE);
    let base = win.look.paint(Token::RowBg);
    let alt = win.look.paint(Token::RowAlt);
    let picked = win.look.paint(Token::AccentSoft);
    assert_ne!(picked, base, "control: the selected fill is its own");
    let fills = win.fills();
    assert_eq!(fills[0], picked);
    assert_eq!(&fills[1..3], [alt, base]);

    let before = win.phases.visits();
    assert!(win.update(|table, marks| table.set_selected(marks, [1, 2, 3])));
    win.frame();
    let v = win.phases.visits().since(before);
    assert_eq!(
        (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0, 2),
        "Rows and the selection node repaint, no slot"
    );
    let fills = win.fills();
    assert_eq!(fills[..5], [base, picked, picked, picked, base]);
    assert!(!win.cursor_drawn(), "the cursor's row left the set");

    assert!(!win.update(|table, marks| table.set_selected(marks, [3, 2, 1])));
    assert!(win.update(|table, marks| table.select_all(marks)));
    win.frame();
    assert_eq!(win.selected().len(), ROWS as usize);
    assert!(win.update(|table, marks| table.clear_selected(marks)));
    win.frame();
    assert!(win.selected().is_empty());
    assert_eq!(win.selects().len(), 1, "only the click fired");
}

/// With no anchor, a Shift gesture runs from the cursor's row, which
/// becomes the anchor: after Command-A, after a writer of the set, and
/// with Shift and an arrow. On a fresh table, with no cursor, it is a
/// plain click.
#[test]
fn with_no_anchor_shift_runs_from_the_cursor() {
    // Fresh: no cursor, no anchor.
    let mut win = Win::mount(Some(ROWS));
    assert_eq!(win.cursor(), None, "control: a fresh table has no cursor");
    win.click(5, SHIFT);
    assert_eq!(
        win.selected(),
        [5],
        "a fresh table's Shift-click is a click"
    );
    // Shift and an arrow from no cursor (the table focused by a click,
    // then a writer's `None`) lands on a row alone.
    let mut win = Win::mount(Some(ROWS));
    win.click(3, NONE);
    let _ = win.update(|table, marks| table.select(marks, None, 0));
    win.frame();
    assert_eq!(win.cursor(), None, "control: no cursor");
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.selected(), [win.cursor().expect("a cursor")]);

    // After Command-A: the cursor (row 2) is the anchor.
    let mut win = Win::mount(Some(ROWS));
    win.click(2, NONE);
    win.press(Key::Character('a'), COMMAND);
    assert_eq!(win.selected().len(), ROWS as usize);
    win.click(5, SHIFT);
    assert_eq!(win.selected(), [2, 3, 4, 5]);
    win.click(0, SHIFT);
    assert_eq!(win.selected(), [0, 1, 2], "row 2 stays the anchor");

    // After a writer of the set: the cursor (row 6) is the anchor.
    win.click(6, NONE);
    assert!(win.update(|table, marks| table.set_selected(marks, [1, 9])));
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.selected(), [6, 7], "Shift and an arrow");
    win.update(|table, marks| table.clear_selected(marks));
    win.click(4, COMMAND | SHIFT);
    assert_eq!(win.selected(), [4, 5, 6, 7], "Shift-Command-click adds");
}

/// A writer's cursor move on a multi-select table does what the gesture
/// does with no modifiers: `select(key)` makes the set the key alone, the
/// anchor too, and `nav` the cursor's row alone. Neither fires anything;
/// the cursor's row then draws selected, and Enter activates that row.
#[test]
fn a_writers_cursor_move_selects_the_cursors_row() {
    let mut win = Win::mount(Some(ROWS));
    win.click(1, NONE);
    win.click(3, COMMAND);
    assert_eq!(win.selected(), [1, 3]);
    let _ = win.update(|table, marks| table.select(marks, Some(6), 0));
    win.frame();
    assert_eq!(win.selected(), [6]);
    assert_eq!(win.cursor(), Some(6));
    assert!(win.cursor_drawn(), "the cursor's row draws selected");
    win.press(Key::Named(NamedKey::Enter), NONE);
    assert_eq!(win.hits(), [6], "Enter activates the row drawn");
    // The key is the anchor.
    win.click(8, SHIFT);
    assert_eq!(win.selected(), [6, 7, 8]);
    // `nav`: the cursor's row alone.
    let _ = win.update(|table, marks| table.nav(marks, Nav::Down));
    win.frame();
    assert_eq!(win.selected(), [9]);
    assert!(win.cursor_drawn());
    // `select(None)`: nothing.
    let _ = win.update(|table, marks| table.select(marks, None, 0));
    win.frame();
    assert!(win.selected().is_empty());
    assert_eq!(win.selects().len(), 3, "only the clicks fired");
    // Shift and Enter is not the table's: it activates nothing.
    let _ = win.update(|table, marks| table.select(marks, Some(4), 0));
    win.frame();
    win.press(Key::Named(NamedKey::Enter), SHIFT);
    assert_eq!(win.hits(), [6], "Shift and Enter activates nothing");
    win.press(Key::Named(NamedKey::Enter), NONE);
    assert_eq!(win.hits(), [6, 4], "control: Enter does");
}

/// A plain arrow at the edge keeps the cursor and makes its row the set,
/// as NSTableView's does; Shift and an arrow at the edge keep the range.
#[test]
fn a_plain_arrow_at_the_edge_selects_the_cursors_row_alone() {
    let mut win = Win::mount(Some(ROWS));
    win.click(3, NONE);
    win.click(0, SHIFT);
    assert_eq!(win.selected(), [0, 1, 2, 3]);
    win.press(Key::Named(NamedKey::ArrowUp), SHIFT);
    assert_eq!(win.selected(), [0, 1, 2, 3], "Shift at the edge keeps it");
    win.press(Key::Named(NamedKey::ArrowLeft), NONE);
    assert_eq!(win.selected(), [0, 1, 2, 3], "a side arrow keeps it");
    let _ = win.update(|table, marks| table.nav(marks, Nav::Right));
    win.frame();
    assert_eq!(win.selected(), [0, 1, 2, 3], "a writer's side verb too");
    win.press(Key::Named(NamedKey::ArrowUp), NONE);
    assert_eq!(win.selected(), [0]);
    assert_eq!(win.cursor(), Some(0));
    let fired = win.selects();
    assert_eq!(fired.len(), 3, "the edge's change fires");
    assert_eq!(fired[2].by, By::Key);
    assert_eq!(fired[2].cursor.key, Some(0));
}

/// A writer's move by rows (`Nav::By`) at the edge does what an up or
/// down verb does there: the set becomes the cursor's row alone.
///
/// Breaks if a move by rows is not taken for a move up or down.
#[test]
fn a_writers_move_by_rows_at_the_edge_selects_the_cursors_row_alone() {
    // An up verb first: the control.
    for verb in [Nav::Up, Nav::By(-2)] {
        let mut win = Win::mount(Some(ROWS));
        win.click(3, NONE);
        win.click(0, SHIFT);
        assert_eq!(win.selected(), [0, 1, 2, 3]);
        let at = win.update(|table, marks| table.nav(marks, verb));
        win.frame();
        assert!(
            matches!(at, NavOutcome::Edge),
            "control: {verb:?} at the edge"
        );
        assert_eq!(win.cursor(), Some(0));
        assert_eq!(win.selected(), [0], "{verb:?} at the edge");
        assert_eq!(win.selects().len(), 2, "a writer fires nothing");
    }
}

/// A writer's move by no rows (`Nav::By(0)`, a computed delta) leaves the
/// set as it is, at the edge or not: it is no move up or down.
///
/// Breaks if a move by no rows is taken for a move at the edge.
#[test]
fn a_writers_move_by_no_rows_keeps_the_set() {
    for (from, to) in [(3, 0), (2, 5)] {
        let mut win = Win::mount(Some(ROWS));
        win.click(from, NONE);
        win.click(to, SHIFT);
        let set = win.selected();
        assert_eq!(set.len(), 4, "control: a range");
        let at = win.update(|table, marks| table.nav(marks, Nav::By(0)));
        win.frame();
        assert!(matches!(at, NavOutcome::Edge), "it moves nothing");
        assert_eq!(win.cursor(), Some(to));
        assert_eq!(win.selected(), set, "from row {to}");
    }
}

/// `set_selected` takes a key given twice once: over a set with another
/// key it drops that one and reports the change, and over that key alone
/// it reports none.
///
/// Breaks if a key given twice is counted twice.
#[test]
fn a_key_given_twice_is_selected_once() {
    let mut win = Win::mount(Some(ROWS));
    assert!(win.update(|table, marks| table.set_selected(marks, [1, 2])));
    assert!(
        win.update(|table, marks| table.set_selected(marks, [1, 1])),
        "{{1, 2}} to {{1}} changes the set"
    );
    win.frame();
    assert_eq!(win.selected(), [1]);
    assert_eq!(win.with(|lease, s| s.table.selected_count(lease)), 1);
    assert!(
        !win.update(|table, marks| table.set_selected(marks, [1, 1])),
        "{{1}} to {{1}} changes nothing"
    );
    assert!(
        !win.update(|table, marks| table.set_selected(marks, [1])),
        "control: nor does the key once"
    );
    assert!(
        win.update(|table, marks| table.set_selected(marks, [2, 2, 1])),
        "control: {{1}} to {{1, 2}}"
    );
    assert_eq!(win.with(|lease, s| s.table.selected_count(lease)), 2);
}

/// The app drops the keys it took out of an app-ordered table's rows with
/// `deselect`: the others stay selected, the count drops, a row that
/// reuses a dropped key shows unselected, and the call allocates nothing.
///
/// Breaks if a removed key stays selected, or dropping it allocates.
#[test]
fn deselect_drops_the_keys_the_app_removed_and_allocates_nothing() {
    let mut win = Win::mount(Some(ROWS));
    win.click(1, NONE);
    win.click(3, COMMAND);
    win.click(5, COMMAND);
    assert_eq!(win.selected(), [1, 3, 5]);
    // The app takes the rows of keys 3 and 5 out.
    let kept: Vec<Slot> = (0..ROWS)
        .filter(|&k| k != 3 && k != 5)
        .map(Slot::row)
        .collect();
    win.update(|table, marks| table.set_rows(marks, kept.iter().copied()));
    win.frame();
    assert_eq!(
        win.with(|lease, s| s.table.selected_count(lease)),
        3,
        "control: the set keeps them until the app drops them"
    );

    // Positive control: the counting allocator observes a planted one.
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let gone: [RowKey; 2] = [3, 5];
    let start = Snapshot::now();
    let dropped = win.update(|table, marks| table.deselect(marks, &gone));
    let cost = Snapshot::now().since(start).region(0);
    assert!(dropped, "the set changed");
    assert_eq!(cost.allocs, 0, "deselect allocates nothing");
    assert!(
        !win.update(|table, marks| table.deselect(marks, &gone)),
        "again: nothing to drop"
    );
    win.frame();
    assert_eq!(win.with(|lease, s| s.table.selected_count(lease)), 1);
    assert_eq!(win.selected(), [1]);
    // A new row takes key 3.
    win.update(|table, marks| {
        table.set_rows(marks, (0..ROWS).filter(|&k| k != 5).map(Slot::row));
    });
    win.frame();
    assert!(
        !win.with(|lease, s| s.table.is_selected(lease, 3)),
        "the row that reuses a dropped key is not selected"
    );
    assert_eq!(win.selected(), [1]);
    assert_eq!(win.selects().len(), 3, "deselect fires nothing");
}

/// `deselect` drops the range's anchor too when it is one of the keys: a
/// Shift-click then runs from the cursor's row, not from a new row that
/// took the anchor's key.
///
/// Breaks if a dropped key stays the anchor.
#[test]
fn deselect_drops_an_anchor_among_its_keys() {
    let mut win = Win::mount(Some(ROWS));
    win.click(5, NONE);
    win.click(2, SHIFT);
    assert_eq!(win.selected(), [2, 3, 4, 5]);
    assert_eq!(win.cursor(), Some(2), "control: the anchor is row 5");
    assert!(win.update(|table, marks| {
        table.set_rows(marks, (0..ROWS).filter(|&k| k != 5).map(Slot::row));
        table.deselect(marks, &[5])
    }));
    win.frame();
    // A new row takes key 5, in the old one's place.
    win.update(|table, marks| table.set_rows(marks, (0..ROWS).map(Slot::row)));
    win.frame();
    assert_eq!(win.selected(), [2, 3, 4]);
    win.click(7, SHIFT);
    assert_eq!(
        win.selected(),
        [2, 3, 4, 5, 6, 7],
        "the range runs from the cursor's row"
    );
}

/// A single-select table's `selected` is the cursor's row while the table
/// shows it, in either band of a ladder, as `selected_all` and
/// `selected_count` have it.
///
/// Breaks if `selected` reads band 0's keys alone.
#[test]
fn a_single_select_tables_selected_is_the_cursors_row() {
    let mut win = Win::mount(None);
    assert!(win.selected().is_empty(), "no cursor, nothing");
    win.click(3, NONE);
    assert_eq!(win.selected(), [3]);
    win.update(|table, marks| {
        table.set_rows(
            marks,
            (0..ROWS / 2).map(|k| Slot::rung(k, k + ROWS / 2, Cell::Empty)),
        );
    });
    win.frame();
    let _ = win.update(|table, marks| table.select(marks, Some(25), 1));
    win.frame();
    assert_eq!(
        win.with(|lease, s| s.table.selected_all(lease).collect::<Vec<_>>()),
        [25],
        "control: selected_all has it"
    );
    assert_eq!(win.with(|lease, s| s.table.selected_count(lease)), 1);
    assert_eq!(win.selected(), [25], "band 1's cursor");
    let _ = win.update(|table, marks| table.select(marks, Some(7), 0));
    win.frame();
    assert_eq!(win.selected(), [7], "control: band 0's");
}

/// `cursor_row` on an app-ordered table's source panics: its rows have a
/// cell a key.
#[test]
#[should_panic(expected = "on an app-ordered table")]
fn cursor_row_on_an_app_ordered_source_panics() {
    let win = Win::mount(Some(ROWS));
    let _ = Source::keyed(Shelf::table(win.st), shelf_row).cursor_row();
}

/// A single-select table is unchanged: its selection is the cursor, a
/// modified click moves the cursor as a click does, Shift and an arrow and
/// Command-A are not its, and `on_select` never fires.
#[test]
fn a_single_select_table_is_unchanged() {
    let mut win = Win::mount(None);
    assert_eq!(
        win.with(|lease, s| s.table.selection(lease)),
        Selection::Single
    );
    win.click(2, NONE);
    win.click(5, COMMAND);
    assert_eq!(win.cursor(), Some(5));
    assert_eq!(win.selected(), [5]);
    win.click(7, SHIFT);
    assert_eq!(win.selected(), [7]);
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.cursor(), Some(7), "Shift and an arrow are not its");
    win.press(Key::Character('a'), COMMAND);
    assert_eq!(win.selected(), [7]);
    win.press(Key::Named(NamedKey::ArrowDown), NONE);
    assert_eq!(win.cursor(), Some(8));
    assert!(win.selects().is_empty());
    assert_eq!(win.with(|lease, s| s.picks.get(lease).len()), 4);
    // The writers change nothing on it.
    assert!(!win.update(|table, marks| table.set_selected(marks, [1])));
    assert!(!win.update(|table, marks| table.select_all(marks)));
}

/// A single-select table's Paint reads no set: neither Rows' nor the
/// selection node's last Paint lists a read of it, after a click and after
/// an arrow. A multi-select table's both do, so the check sees a read when
/// there is one.
#[test]
fn a_single_select_tables_paint_reads_no_set() {
    fn paint_reads_set(win: &mut Win) -> [bool; 2] {
        let set = win.with(|_, s| s.table.picks_src());
        let rows = nodes_of::<Rows>(&win.phases)[0];
        let selection = nodes_of::<SelectionBody<Shelf>>(&win.phases)[0];
        [rows, selection].map(|node| win.phases.reads(node, PAINT).any(|src| src == set))
    }
    for (bound, reads) in [(None, false), (Some(ROWS), true)] {
        let mut win = Win::mount(bound);
        win.click(2, NONE);
        assert!(win.cursor_drawn(), "the selection node paints its row");
        assert_eq!(
            paint_reads_set(&mut win),
            [reads; 2],
            "after a click ({bound:?})"
        );
        win.press(Key::Named(NamedKey::ArrowDown), NONE);
        assert_eq!(win.cursor(), Some(3));
        assert_eq!(
            paint_reads_set(&mut win),
            [reads; 2],
            "after an arrow ({bound:?})"
        );
    }
}

/// On a two-band table the set holds band 0's keys: a move into the other
/// band, or in it, leaves the set as it is, and the cursor there shows as
/// on a single-select table.
#[test]
fn a_ladders_other_band_leaves_the_set() {
    let mut win = Win::mount(Some(ROWS));
    win.update(|table, marks| {
        table.set_rows(
            marks,
            (0..ROWS / 2).map(|k| Slot::rung(k, k + ROWS / 2, Cell::Empty)),
        );
    });
    win.frame();
    win.click(2, NONE);
    assert_eq!(win.selected(), [2]);
    win.press(Key::Named(NamedKey::ArrowRight), NONE);
    assert_eq!(
        win.with(|lease, s| s.table.cursor(lease)).band,
        1,
        "control: the cursor is in band 1"
    );
    win.press(Key::Named(NamedKey::ArrowDown), NONE);
    win.press(Key::Named(NamedKey::ArrowDown), SHIFT);
    assert_eq!(win.with(|lease, s| s.table.cursor(lease).key), Some(24));
    assert_eq!(win.selected(), [2], "band 1's moves leave the set");
    let _ = win.update(|table, marks| table.select(marks, Some(30), 1));
    win.frame();
    assert_eq!(win.selected(), [2], "and a writer's in band 1");
    assert_eq!(win.with(|lease, s| s.table.selected_count(lease)), 1);
    assert!(win.cursor_drawn(), "the band 1 cursor shows");
    assert_eq!(win.selects().len(), 1);
    // Shift and a side arrow is not the table's.
    win.press(Key::Named(NamedKey::ArrowLeft), SHIFT);
    assert_eq!(
        win.with(|lease, s| s.table.cursor(lease)).band,
        1,
        "Shift and Left moves nothing"
    );
    // A writer's key is the anchor, also once the cursor went to band 1:
    // a Shift-click runs from it.
    let _ = win.update(|table, marks| table.select(marks, Some(5), 0));
    win.frame();
    win.press(Key::Named(NamedKey::ArrowRight), NONE);
    assert_eq!(win.with(|lease, s| s.table.cursor(lease).key), Some(25));
    assert_eq!(win.selected(), [5]);
    win.click(8, SHIFT);
    assert_eq!(win.selected(), [5, 6, 7, 8], "from the writer's anchor");
    // A side arrow at the edge leaves the set.
    win.press(Key::Named(NamedKey::ArrowLeft), NONE);
    assert_eq!(win.with(|lease, s| s.table.cursor(lease).band), 0);
    assert_eq!(win.selected(), [5, 6, 7, 8], "a side arrow at the edge");
    // A writer's `None` in band 1 empties the set.
    let _ = win.update(|table, marks| table.select(marks, None, 1));
    win.frame();
    assert!(win.selected().is_empty(), "no cursor, no set");
    assert_eq!(win.selects().len(), 2, "only the clicks fired");
}

/// A key at or past the bound `multi_select` named is never selected: a
/// debug build stops where a gesture would take it.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "past its bound")]
fn a_key_past_the_bound_stops_a_debug_build() {
    let mut win = Win::mount(Some(8));
    win.click(2, NONE);
    win.click(9, NONE);
}

// ---------------------------------------------------------------------
// A fed table.

kui_core::state! {
    struct Feed {
        table: TableState,
        cells: Box<[Local<Row>]>,
        rows: Untracked<RowSlots<Row>>,
        /// The table shows [`FED_PLAIN`], which keeps no cursor cell,
        /// in place of [`FED`].
        plain: Local<bool>,
    }
}

/// The pool, and the cursor's cell past it.
const POOL: u16 = 24;
/// The keys the row table hands out, and the set's bound.
const KEYS: u32 = 4_096;

/// What a slot shows while it waits for its key's row.
const WAITING: Row = Row {
    value: BLANK,
    amount: 0,
    group: 0,
    name: [0; 16],
};

static FED: FedSource<Feed, Row> = FedSource::<Feed, Row>::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
)
.with_cursor_cell(feed_cell, POOL as u32);

/// [`FED`] with no cursor cell.
static FED_PLAIN: FedSource<Feed, Row> = FedSource::<Feed, Row>::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
);

/// [`FED`] with its cursor cell in the pool, a slot's.
static FED_IN_POOL: FedSource<Feed, Row> = FedSource::<Feed, Row>::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
)
.with_cursor_cell(feed_cell, 3);

#[inline(never)]
fn feed_cell(s: &Feed, at: u32) -> &Local<Row> {
    &s.cells[at as usize]
}

fn drained(s: &mut Feed, marks: &mut Marks, slot: u32, row: &Row) {
    FED.drained(s, marks, slot, row);
}

fn applied(s: &mut Feed, marks: &mut Marks, msg: &mut PubMsg) {
    FED.apply(s, marks, msg);
}

fn row_cell(row: &Row, _col: u8) -> Cell {
    Cell::Num(Num::int(row.value), Tone::Plain)
}

fn row_ink(_rd: &Rd<'_, lane::Paint>, _s: &Feed, row: &Row) -> RowInk {
    RowInk {
        level: if row.value == BLANK {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

static FED_COLS: [Col; 1] = [Col {
    id: 0,
    title: "VALUE",
    chars: 8,
    align: Align::Max,
    priority: 0,
}];

#[derive(PartialEq)]
struct FedScreen {
    st: StateId<Feed>,
    figures: StyleId,
    text: StyleId,
}

impl Component for FedScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let source = if *ui.read(&ui.state(self.st).plain) {
            &FED_PLAIN
        } else {
            &FED
        };
        ui.add(
            Table::fed(&FED_COLS, Feed::table(self.st), source, row_cell, row_ink)
                .styles(self.figures, self.text)
                .keys(NavKeys::ARROWS),
        );
    }
}

/// Key `k`'s first row: its value orders the keys as their numbers do,
/// its group is `k % 4`.
fn row_of_key(k: u32) -> Row {
    Row {
        value: i64::from(k) * 10,
        amount: 1,
        group: u16::try_from(k % 4).unwrap(),
        name: [0; 16],
    }
}

/// A fed multi-select table of `n` rows, 10 in view, and the worker's
/// loop body to turn by hand.
struct Fed {
    phases: Phases,
    st: StateId<Feed>,
    tx: RowTableTx<Row>,
    pump: Pump<Columns>,
    control: Control<Columns>,
    keys: Vec<RowKey>,
    delta: FrameDelta,
    now: Instant,
}

impl Fed {
    fn new(n: u32) -> Self {
        let (declared, figures, text) = styles();
        let config = Config {
            nodes: 2_500,
            rows: 64,
            text: Some(TextConfig::new(rubber_fonts(), declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(400, 220, 1.0);
        let (themes, st, tx, pump, control) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let table = RowTable::new(lease.changes(), Capacity::new(KEYS, 1_024), u32::from(POOL));
            let (inbox, out) = Inbox::new(lease.changes(), 3, Never);
            let slots = table.slots;
            let st = lease.insert_state(|cx| Feed {
                table: TableState::fed(cx, POOL, ROW_H).multi_select(cx, KEYS),
                cells: (0..=POOL).map(|_| cx.local(WAITING)).collect(),
                rows: Untracked::new(slots),
                plain: cx.local(false),
            });
            lease.own_row_table(table.feed, st, drained);
            lease.own_inbox(inbox, st, applied);
            let (pump, control) = Pump::new(table.worker, table.tx.clone(), Columns, out);
            (themes, st, table.tx, pump, control)
        };
        let phases = unrooted.root(themes.root(FedScreen { st, figures, text }));
        let mut fed = Self {
            phases,
            st,
            tx,
            pump,
            control,
            keys: Vec::new(),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            now: Instant::now(),
        };
        let rows: Vec<Row> = (0..n).map(row_of_key).collect();
        fed.tx
            .extend(&rows, &mut fed.keys)
            .expect("room for the rows");
        fed.frame();
        wait_for_numeric(&mut fed.phases, figures);
        fed.publish();
        fed
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    /// Turn the worker until it would wait.
    fn turn(&mut self) {
        loop {
            match self.pump.turn(&mut |_| {}) {
                Turn::Again => {}
                Turn::Wait => return,
                Turn::Exit => panic!("the pump ended"),
            }
        }
    }

    /// The worker's turn, then a frame, until it has nothing more to
    /// publish.
    fn publish(&mut self) {
        for _ in 0..8 {
            let before = self.pump.pushes();
            self.turn();
            self.frame();
            if self.pump.pushes() == before {
                return;
            }
        }
        panic!("the worker kept publishing");
    }

    /// Wheel by `dy` over the rows, the pointer then away, then a frame.
    fn wheel(&mut self, dy: f32) {
        self.now += Duration::from_millis(16);
        let stamp = Stamp::at(self.now);
        let mut pending = Pending::new();
        pending.push(Input::Move {
            at: Point::new(100.0, 100.0),
            stamp,
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp,
        });
        self.phases.dispatch(&mut pending, self.now);
        pending.push(Input::Move {
            at: Point::new(-10.0, -10.0),
            stamp,
        });
        self.phases.dispatch(&mut pending, self.now);
        self.frame();
    }

    fn with<T>(&mut self, read: impl FnOnce(&kui_core::phase::Lease<'_>, &Feed) -> T) -> T {
        let lease = self.phases.lease();
        let s = lease.state(self.st).expect("feed");
        read(&lease, s)
    }

    /// Select `key` through the source's writer (which settles).
    fn select(&mut self, key: Option<RowKey>) {
        let source = Source::fed(Feed::table(self.st), &FED);
        let _ = source.select(&mut self.phases.lease(), key, 0);
    }

    /// The row in the cursor's cell, read as a pane would.
    fn cursor_row(&mut self) -> Row {
        let lens = Source::fed(Feed::table(self.st), &FED).cursor_row();
        self.with(|lease, s| *lens.get(s).get(lease))
    }

    fn selected_all(&mut self) -> Vec<RowKey> {
        self.with(|lease, s| s.table.selected_all(lease).collect())
    }

    /// The selected keys that pass the filter, in the rows' order.
    fn selected(&mut self) -> Vec<RowKey> {
        self.with(|lease, s| s.table.selected(lease).collect())
    }

    fn set_selected(&mut self, keys: &[RowKey]) {
        let keys = keys.to_vec();
        self.phases.lease().update(self.st, |s, marks| {
            s.table.set_selected(marks, keys.iter().copied());
        });
    }

    fn top_row(&mut self) -> u32 {
        self.with(|lease, s| s.table.pos(lease).row)
    }

    /// A click on the row drawn at view position `v` (0 the top row in
    /// view), then a frame.
    fn click(&mut self, v: u32, modifiers: Modifiers) {
        self.now += Duration::from_secs(1);
        click_at(&mut self.phases, self.now, row_at(v), modifiers);
        self.frame();
    }

    /// A press of `key`, then a frame.
    fn press(&mut self, key: Key, modifiers: Modifiers) {
        self.now += Duration::from_millis(16);
        press_at(&mut self.phases, self.now, key, modifiers);
        self.frame();
    }
}

/// §9 test 19 (multi): a multi-select table's set follows its keys through
/// a re-sort and a filter that hides some and brings them back; a removed
/// key leaves the set, so the key reused for a new row is not selected.
#[test]
fn multi_selection_by_identity() {
    let mut fed = Fed::new(200);
    // Groups 1, 0 and 1.
    let (a, b, c) = (fed.keys[5], fed.keys[8], fed.keys[13]);
    fed.set_selected(&[a, b, c]);
    fed.frame();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.publish();
    assert_eq!(fed.selected(), [c, b, a], "the re-sorted order");
    fed.control.set_query(Some(Below(1))); // group 0 only
    fed.publish();
    assert_eq!(fed.selected(), [b]);
    assert_eq!(fed.selected_all(), [a, b, c], "hidden, still selected");
    fed.control.set_query(None);
    fed.publish();
    assert_eq!(fed.selected(), [c, b, a], "back");
    fed.tx.remove(a).unwrap();
    fed.publish();
    assert_eq!(fed.selected_all(), [b, c]);
    // The worker frees the key once the window took its publication; a
    // new row takes it.
    fed.turn();
    fed.frame();
    let reused = fed.tx.insert(row_of_key(5)).unwrap();
    assert_eq!(reused, a, "control: the key is reused");
    fed.publish();
    assert!(
        !fed.with(|lease, s| s.table.is_selected(lease, reused)),
        "the reused key's row is not selected"
    );
    assert_eq!(fed.selected_all(), [b, c]);
}

/// §9 test 30: a Shift-click after a scroll selects exactly the order's
/// positions from the anchor to its row, as keys, rows the slots never
/// showed among them, in a re-sorted order.
#[test]
fn range_select_is_order_positions() {
    let n = 1_000_u32;
    let mut fed = Fed::new(n);
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.publish();
    // Position p shows key n - 1 - p.
    let key_at = |fed: &Fed, p: u32| fed.keys[(n - 1 - p) as usize];
    fed.click(2, NONE);
    assert_eq!(fed.selected(), [key_at(&fed, 2)]);
    // Sixty rows down: far past the 24 slots.
    fed.wheel(-1_200.0);
    let top = fed.top_row();
    assert!(top >= 50, "scrolled: top row {top}");
    fed.click(3, SHIFT);
    let want: Vec<RowKey> = (2..=top + 3).map(|p| key_at(&fed, p)).collect();
    assert_eq!(fed.selected(), want);
    assert_eq!(fed.selected_all().len(), want.len());
}

/// §9 test 31: after Command-A and a filter, `selected()` gives only the
/// rows that pass the filter, `selected_all()` every selected one.
#[test]
fn hidden_selected_rows() {
    let n = 200_u32;
    let mut fed = Fed::new(n);
    fed.click(0, NONE);
    fed.press(Key::Character('a'), COMMAND);
    assert_eq!(fed.selected().len(), n as usize);
    fed.control.set_query(Some(Below(1))); // group 0 only
    fed.publish();
    let group_0: Vec<RowKey> = (0..n).step_by(4).map(|k| fed.keys[k as usize]).collect();
    assert_eq!(fed.selected(), group_0);
    assert_eq!(fed.selected_all().len(), n as usize);
}

/// A row added, selected and removed before the data worker's next pass
/// leaves nothing selected, so a Delete after another row took its key
/// removes nothing.
///
/// Breaks if the key is given out again with no word to the window.
#[test]
fn a_row_gone_before_the_worker_saw_it_leaves_nothing_selected() {
    let mut fed = Fed::new(100);
    let brief = fed.tx.insert(row_of_key(200)).unwrap();
    fed.select(Some(brief));
    fed.frame();
    assert_eq!(fed.selected_all(), [brief], "control: selected");
    fed.tx.remove(brief).unwrap();
    fed.publish();
    fed.turn();
    let other = fed.tx.insert(row_of_key(201)).unwrap();
    assert_eq!(other, brief, "control: another row takes the key");
    fed.publish();
    assert!(fed.selected_all().is_empty(), "nothing is selected");
    let cursor = fed.with(|lease, s| s.table.cursor(lease).key);
    assert_eq!(cursor, None, "nor is it the cursor's row");
    // What the app's Delete does.
    let doomed = fed.selected_all();
    let _ = fed.tx.remove_all(&doomed);
    assert_eq!(fed.tx.get(other), Some(row_of_key(201)), "still there");
}

/// An arrow with the cursor's row out of the query makes the set the row
/// it moves to, as any plain arrow does.
///
/// Breaks if the move leaves the set on the hidden row.
#[test]
fn an_arrow_from_a_hidden_row_selects_the_row_beside_it() {
    let mut fed = Fed::new(200);
    fed.click(5, NONE); // group 1
    fed.control.set_query(Some(Below(1))); // group 0 only: rows 0, 4, 8, ..
    fed.publish();
    assert_eq!(fed.selected_all(), [fed.keys[5]], "control: hidden");
    fed.press(Key::Named(NamedKey::ArrowDown), NONE);
    assert_eq!(fed.selected_all(), [fed.keys[8]]);
}

/// A fed table drops a key the worker released from its set, the anchor
/// too; the other keys stay selected.
#[test]
fn a_released_key_leaves_the_set() {
    let mut fed = Fed::new(100);
    let picked = [fed.keys[2], fed.keys[3], fed.keys[5]];
    fed.phases.lease().update(fed.st, |s, marks| {
        assert!(s.table.set_selected(marks, picked));
    });
    fed.frame();
    assert_eq!(fed.selected_all(), picked);
    fed.tx.remove(fed.keys[3]).unwrap();
    fed.frame();
    assert_eq!(fed.selected_all(), picked, "kept until the publication");
    fed.publish();
    assert_eq!(fed.selected_all(), [fed.keys[2], fed.keys[5]]);
}

/// The cursor's cell holds the cursor's row wherever its slot is: the row
/// a selection moves it to, the row's newest write, in view or watched
/// out of it, and the blank row with no cursor or once its key is gone.
#[test]
fn the_cursor_row_follows_the_cursor() {
    let mut fed = Fed::new(1_000);
    assert_eq!(fed.cursor_row(), WAITING, "no cursor: the blank row");
    fed.select(Some(fed.keys[4]));
    assert_eq!(fed.cursor_row(), row_of_key(4), "the writer settled");
    let newest = Row {
        amount: 42,
        ..row_of_key(4)
    };
    fed.tx.upsert(fed.keys[4], newest).unwrap();
    fed.frame();
    assert_eq!(fed.cursor_row(), newest);
    fed.select(Some(fed.keys[6]));
    assert_eq!(fed.cursor_row(), row_of_key(6));
    // Out of the window: the watched slot keeps it current.
    fed.wheel(-8_000.0);
    assert_eq!(fed.cursor_row(), row_of_key(6));
    let later = Row {
        amount: 7,
        ..row_of_key(6)
    };
    fed.tx.upsert(fed.keys[6], later).unwrap();
    fed.frame();
    assert_eq!(fed.cursor_row(), later);
    fed.wheel(100_000.0);
    assert_eq!(fed.cursor_row(), later, "back in view");
    let again = Row {
        amount: 8,
        ..row_of_key(6)
    };
    fed.tx.upsert(fed.keys[6], again).unwrap();
    fed.frame();
    assert_eq!(fed.cursor_row(), again, "in view, its slot's writes");
    // Gone with its publication.
    fed.tx.remove(fed.keys[6]).unwrap();
    fed.publish();
    assert_eq!(fed.cursor_row(), WAITING);
    fed.select(Some(fed.keys[1]));
    assert_eq!(fed.cursor_row(), row_of_key(1));
    fed.select(None);
    assert_eq!(fed.cursor_row(), WAITING);
}

/// The cursor's row is copied once a change (a cursor move, a write of
/// its row) and never at rest: frames, another row's writes and a scroll
/// that keeps its slot copy nothing.
#[test]
fn the_cursor_row_is_copied_once_a_change_never_at_rest() {
    let mut fed = Fed::new(1_000);
    let copies = kui_table::testing::cursor_copies;
    let start = copies();
    fed.select(Some(fed.keys[4]));
    assert_eq!(copies() - start, 1, "a move copies once");
    for _ in 0..10 {
        fed.frame();
    }
    assert_eq!(copies() - start, 1, "frames at rest copy nothing");
    fed.tx.upsert(fed.keys[5], row_of_key(500)).unwrap();
    fed.frame();
    assert_eq!(copies() - start, 1, "another row's write copies nothing");
    // A write that keeps the key's place in the order.
    let newest = Row {
        amount: 9,
        ..row_of_key(4)
    };
    fed.tx.upsert(fed.keys[4], newest).unwrap();
    fed.frame();
    assert_eq!(copies() - start, 2, "its row's write copies once");
    assert_eq!(fed.cursor_row(), newest);
    // A publication in the same order (by value, as the keys are): its
    // apply settles, and the cursor's row keeps its slot.
    let key = fed.keys[4];
    let slot = fed.with(|lease, s| s.table.slot_of(lease, key));
    let pushes = fed.pump.pushes();
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    assert!(fed.pump.pushes() > pushes, "control: the worker published");
    assert_eq!(fed.with(|lease, s| s.table.slot_of(lease, key)), slot);
    assert_eq!(
        copies() - start,
        2,
        "an apply that keeps its slot copies nothing"
    );
    // A scroll that moves the window and keeps the row in view.
    let first = fed.keys[0];
    fed.wheel(-80.0);
    assert_eq!(fed.top_row(), 4, "control: the rows moved");
    assert_eq!(
        fed.with(|lease, s| s.table.slot_of(lease, first)),
        None,
        "control: the window moved"
    );
    assert_eq!(fed.with(|lease, s| s.table.slot_of(lease, key)), slot);
    assert_eq!(
        copies() - start,
        2,
        "a scroll that keeps its slot copies nothing"
    );
    assert_eq!(fed.cursor_row(), newest);
}

/// A writer that holds the table only (`TableState::select`) moves the
/// cursor's cell at Rows' Build, as it does the slots, also when no slot
/// is re-keyed (the cursor's new row is in view).
#[test]
fn the_cursor_row_follows_a_bare_writer_at_rows_build() {
    let mut fed = Fed::new(1_000);
    fed.select(Some(fed.keys[4]));
    assert_eq!(fed.cursor_row(), row_of_key(4));
    let (st, key) = (fed.st, fed.keys[6]);
    fed.phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(key), 0);
    });
    fed.frame();
    assert_eq!(fed.cursor_row(), row_of_key(6), "in view: no slot re-keyed");
    let key = fed.keys[600];
    fed.phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(key), 0);
    });
    fed.frame();
    assert_eq!(fed.cursor_row(), row_of_key(600), "out of view: watched");
}

/// A fed source with no cursor cell, swapped in for one with a cell,
/// drops the cell at Rows' Build: a writer that holds the table only then
/// asks Rows for no Build, as on a table that never kept a cell. Swapped
/// back, the cell follows the cursor again.
#[test]
fn a_source_swapped_to_no_cursor_cell_drops_the_cell() {
    fn bare_select(fed: &mut Fed, key: RowKey) -> u64 {
        let st = fed.st;
        let before = fed.phases.visits();
        fed.phases.lease().update(st, |s, marks| {
            let _ = s.table.select(marks, Some(key), 0);
        });
        fed.frame();
        fed.phases.visits().since(before).lane(BUILD)
    }
    fn show_plain(fed: &mut Fed, plain: bool) {
        let st = fed.st;
        fed.phases
            .lease()
            .update(st, |s, marks| s.plain.set(marks, plain));
        fed.frame();
    }
    let mut fed = Fed::new(1_000);
    fed.select(Some(fed.keys[4]));
    let key = fed.keys[5];
    assert_ne!(
        bare_select(&mut fed, key),
        0,
        "control: the cell asks Rows' Build"
    );
    show_plain(&mut fed, true);
    let key = fed.keys[6];
    assert_eq!(bare_select(&mut fed, key), 0, "no cell: no Build");
    show_plain(&mut fed, false);
    assert_eq!(
        fed.cursor_row(),
        row_of_key(6),
        "swapped back, Rows' Build binds the cell and fills it"
    );
    fed.select(Some(fed.keys[7]));
    assert_eq!(fed.cursor_row(), row_of_key(7), "the cell follows again");
}

/// A fed table's writers (`Source::select`, `Source::nav`) make the set
/// the cursor's row alone, as on an app-ordered table.
#[test]
fn a_fed_writers_cursor_move_selects_the_cursors_row() {
    let mut fed = Fed::new(1_000);
    fed.click(1, NONE);
    fed.click(3, COMMAND);
    assert_eq!(fed.selected(), [fed.keys[1], fed.keys[3]]);
    fed.select(Some(fed.keys[6]));
    assert_eq!(fed.selected(), [fed.keys[6]]);
    let source = Source::fed(Feed::table(fed.st), &FED);
    let _ = source.nav(&mut fed.phases.lease(), Nav::Down);
    assert_eq!(fed.selected(), [fed.keys[7]]);
}

/// `cursor_row` on a fed source that keeps no cursor cell panics.
#[test]
#[should_panic(expected = "no cursor cell")]
fn cursor_row_on_a_fed_source_with_no_cell_panics() {
    let fed = Fed::new(100);
    let _ = Source::fed(Feed::table(fed.st), &FED_PLAIN).cursor_row();
}

/// A cursor cell among the pool's (a slot's cell) stops the first settle.
#[test]
#[should_panic(expected = "is not past the pool")]
fn a_cursor_cell_in_the_pool_stops_the_first_settle() {
    let mut fed = Fed::new(100);
    let key = fed.keys[2];
    let source = Source::fed(Feed::table(fed.st), &FED_IN_POOL);
    let _ = source.select(&mut fed.phases.lease(), Some(key), 0);
}

/// A held row (a settle whose read gave up) leaves the cursor's cell
/// blank, never another key's row; the key's next write fills it.
#[test]
fn a_held_row_leaves_the_cursor_row_blank_until_its_write() {
    let mut fed = Fed::new(1_000);
    let far = fed.keys[700];
    fed.select(Some(far));
    assert_eq!(fed.cursor_row(), row_of_key(700));
    let watch = fed
        .with(|lease, s| s.table.slot_of(lease, far))
        .expect("watched");
    fed.select(Some(fed.keys[4]));
    let key = fed.keys[800];
    kui_table::testing::hold_row(Some(u32::from(watch)));
    fed.select(Some(key));
    kui_table::testing::hold_row(None);
    assert_eq!(
        fed.with(|lease, s| s.table.slot_of(lease, key)),
        Some(watch),
        "control: the held slot watches the key"
    );
    assert_eq!(fed.cursor_row(), WAITING, "blank, never another key's row");
    let newest = Row {
        amount: 9,
        ..row_of_key(800)
    };
    fed.tx.upsert(key, newest).unwrap();
    fed.frame();
    assert_eq!(fed.cursor_row(), newest);
}

/// A click and an arrow move the cursor's cell in their handlers.
#[test]
fn the_cursor_row_follows_a_click_and_an_arrow() {
    let mut fed = Fed::new(1_000);
    fed.click(3, NONE);
    assert_eq!(fed.cursor_row(), row_of_key(3));
    fed.press(Key::Named(NamedKey::ArrowDown), NONE);
    assert_eq!(fed.cursor_row(), row_of_key(4));
}

/// A settle the row table refuses leaves the cursor's cell blank, never
/// another key's row; the next settle shows the row.
#[test]
fn a_refused_settle_leaves_the_cursor_row_blank() {
    let mut fed = Fed::new(1_000);
    fed.select(Some(fed.keys[4]));
    assert_eq!(fed.cursor_row(), row_of_key(4));
    kui_table::testing::refuse_assign(true);
    // Out of the window: the watch takes a slot, which the refused
    // settle shows nothing in.
    fed.select(Some(fed.keys[700]));
    kui_table::testing::refuse_assign(false);
    assert_eq!(fed.cursor_row(), WAITING);
    fed.select(Some(fed.keys[700]));
    assert_eq!(fed.cursor_row(), row_of_key(700));
}

/// A released key's anchor goes with it: once a new row takes the key, a
/// Shift-click selects its own row alone, not a range from the new row.
#[test]
fn a_released_anchor_is_not_the_reused_keys() {
    let mut fed = Fed::new(100);
    fed.click(2, NONE);
    fed.click(5, COMMAND);
    fed.click(3, COMMAND);
    let (two, three, five) = (fed.keys[2], fed.keys[3], fed.keys[5]);
    assert_eq!(fed.selected(), [two, three, five], "key 3 is the anchor");
    fed.tx.remove(three).unwrap();
    fed.publish();
    // The worker frees the key; a new row takes it, in its place.
    fed.turn();
    fed.frame();
    let reused = fed.tx.insert(row_of_key(3)).unwrap();
    assert_eq!(reused, three, "control: the key is reused");
    fed.publish();
    assert_eq!(fed.selected(), [two, five]);
    fed.click(7, SHIFT);
    assert_eq!(fed.selected(), [fed.keys[7]], "a plain click");
}
