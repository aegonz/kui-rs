//! A fed table (design 1.5 §3.6): rows in a row table, ordered by a data
//! worker whose loop body the tests turn by hand, shown through one cell a
//! pool slot. Design 1.5 §9 tests 18-20, 23, 24 and 32; a reveal follows
//! its key into a publication applied for the same frame; a re-keyed slot
//! never shows its old key's row; and the table calls only `assign` and
//! `key` on the row table's slots.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui_core::cells::{Capacity, Local, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::{Inbox, Never};
use kui_core::input::{
    Button, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text, WheelPhase,
};
use kui_core::layout::Align;
use kui_core::numeric::Num;
use kui_core::phase::{
    Action, ActionCx, Config, Marks, PAINT, Phases, Rd, StateId, TextConfig, Untracked, lane,
};
use kui_data::ab::{BLANK, Below, Columns, Row, VALUE};
use kui_data::testing::{Control, Pump, Turn};
use kui_data::{PubMsg, SortSpec};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_table::{
    Cell, Col, FedParts, FedSource, Level, Nav, NavKeys, RowInk, RowKey, Source, Table, TableState,
    Tone,
};
use kui_text::{DeclaredStyles, StyleId, TextStyle};
use kui_widgets::{Component, Ui};

kui_core::state! {
    struct Shelf {
        table: TableState,
        cells: Box<[Local<Row>]>,
        rows: Untracked<RowSlots<Row>>,
    }
}

/// What a slot shows while it waits for its key's row.
const WAITING: Row = Row {
    value: BLANK,
    amount: 0,
    group: 0,
    name: [0; 16],
};

static FED: FedSource<Shelf, Row> = FedSource::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
);

fn drained(s: &mut Shelf, marks: &mut Marks, slot: u32, row: &Row) {
    FED.drained(s, marks, slot, row);
}

fn applied(s: &mut Shelf, marks: &mut Marks, msg: &mut PubMsg) {
    FED.apply(s, marks, msg);
}

fn row_cell(row: &Row, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::int(row.value), Tone::Plain),
        _ => Cell::Num(Num::int(row.amount), Tone::Muted),
    }
}

fn row_ink(_rd: &Rd<'_, lane::Paint>, _s: &Shelf, row: &Row) -> RowInk {
    RowInk {
        level: if row.value == BLANK {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

static COLS: [Col; 2] = [
    Col {
        id: 0,
        title: "VALUE",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "AMT",
        chars: 5,
        align: Align::Max,
        priority: 1,
    },
];

/// A sortable head's action: the tests drive the worker's order
/// themselves.
fn asked(_cx: &mut ActionCx<'_>, _st: StateId<Shelf>, (): (), _sort: SortSpec) {}

#[derive(PartialEq)]
struct Screen {
    table: kui_core::phase::Lens<Shelf, TableState>,
    figures: StyleId,
    text: StyleId,
    keys: NavKeys,
    sortable: bool,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = Table::fed(&COLS, self.table, &FED, row_cell, row_ink)
            .styles(self.figures, self.text)
            .keys(self.keys);
        if self.sortable {
            ui.add(table.on_sort(Action::new(self.table.state(), (), asked)));
        } else {
            ui.add(table);
        }
    }
}

/// Key `k`'s first row: its value orders the keys as their numbers do.
fn row_of_key(k: u32) -> Row {
    Row {
        value: i64::from(k) * 10,
        amount: 1,
        group: u16::try_from(k % 4).unwrap(),
        name: [0; 16],
    }
}

/// A window over a fed table of `n` rows, a pool of `pool` slots, 20-point
/// rows under a 20-point head in a 400 x 220 viewport (10 rows in view),
/// and the worker's loop body to turn by hand.
struct Fed {
    phases: Phases,
    st: StateId<Shelf>,
    tx: RowTableTx<Row>,
    pump: Pump<Columns>,
    control: Control<Columns>,
    keys: Vec<RowKey>,
    delta: FrameDelta,
    now: Instant,
    /// The window's wakes: a shown row's write sends one.
    wakes: Arc<AtomicUsize>,
}

impl Fed {
    fn new(n: u32, pool: u16) -> Self {
        Self::mount(n, pool, NavKeys::NONE, false)
    }

    /// As [`Self::new`], the table taking `Home` and `End` while focused.
    fn with_keys(n: u32, pool: u16) -> Self {
        Self::mount(n, pool, NavKeys::HOME_END, false)
    }

    fn mount(n: u32, pool: u16, keys: NavKeys, sortable: bool) -> Self {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let base = TextStyle::default().font_size(12.0).line_height(1.25);
        let mut declared = DeclaredStyles::new();
        let figures = declared.declare(&base.numeric().single_line());
        let text = declared.declare(&base.single_line());
        let config = Config {
            nodes: 2_500,
            rows: 64,
            text: Some(TextConfig::new(Arc::clone(&fonts), declared)),
            ..Config::default()
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let mut unrooted = Phases::unrooted(
            config,
            move || {
                counter.fetch_add(1, Ordering::Relaxed);
            },
            |_| {},
        );
        unrooted.set_viewport(400, 220, 1.0);
        let (themes, st, tx, pump, control) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let table = RowTable::new(
                lease.changes(),
                Capacity::new(1_000_000, 1_024),
                u32::from(pool),
            );
            let (inbox, out) = Inbox::new(lease.changes(), 3, Never);
            let slots = table.slots;
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::fed(cx, pool, 20.0),
                cells: (0..pool).map(|_| cx.local(WAITING)).collect(),
                rows: Untracked::new(slots),
            });
            lease.own_row_table(table.feed, st, drained);
            lease.own_inbox(inbox, st, applied);
            let (pump, control) = Pump::new(table.worker, table.tx.clone(), Columns, out);
            (themes, st, table.tx, pump, control)
        };
        let phases = unrooted.root(themes.root(Screen {
            table: Shelf::table(st),
            figures,
            text,
            keys,
            sortable,
        }));
        let mut fed = Self {
            phases,
            st,
            tx,
            pump,
            control,
            keys: Vec::new(),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            now: Instant::now(),
            wakes,
        };
        let rows: Vec<Row> = (0..n).map(row_of_key).collect();
        fed.tx
            .extend(&rows, &mut fed.keys)
            .expect("room for the rows");
        fed.phases.frame(true, &mut fed.delta);
        fed.wait_for_numeric(figures);
        fed.publish();
        fed
    }

    fn wait_for_numeric(&mut self, figures: StyleId) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let engine = self.phases.text_mut().expect("text engine");
            engine.drain_numeric();
            if engine.numeric(figures).is_some() {
                return;
            }
            assert!(Instant::now() < deadline, "NumericFace table did not land");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Turn the worker until it would wait: at most one publication waits
    /// in the inbox, unapplied.
    fn turn(&mut self) {
        loop {
            match self.pump.turn(&mut |_| {}) {
                Turn::Again => {}
                Turn::Wait => return,
                Turn::Exit => panic!("the pump ended"),
            }
        }
    }

    /// The window's wakes so far.
    fn wakes(&self) -> usize {
        self.wakes.load(Ordering::Relaxed)
    }

    /// Run a frame.
    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    /// The worker's turn, then a frame (which applies what it pushed), until
    /// the worker has nothing more to publish.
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

    /// Wheel by `dy` over the rows, then a frame.
    fn wheel(&mut self, dy: f32) {
        self.wheel_only(dy);
        self.frame();
    }

    /// Wheel by `dy` over the rows, the pointer then away: the handlers
    /// only, no frame.
    fn wheel_only(&mut self, dy: f32) {
        self.now += Duration::from_millis(16);
        let mut pending = Pending::new();
        let at = Point::new(100.0, 100.0);
        pending.push(Input::Move {
            at,
            stamp: Stamp::at(self.now),
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Stamp::at(self.now),
        });
        self.phases.dispatch(&mut pending, self.now);
        // The pointer leaves the rows: a view at the top is not anchored.
        pending.push(Input::Move {
            at: Point::new(-10.0, -10.0),
            stamp: Stamp::at(self.now),
        });
        self.phases.dispatch(&mut pending, self.now);
    }

    /// The pointer moved to `at` and left there: the handlers only.
    fn point_at(&mut self, at: Point) {
        self.now += Duration::from_millis(16);
        let mut pending = Pending::new();
        pending.push(Input::Move {
            at,
            stamp: Stamp::at(self.now),
        });
        self.phases.dispatch(&mut pending, self.now);
    }

    /// A primary click at `at`, the pointer then away: the handlers only,
    /// no frame.
    fn click_only(&mut self, at: Point) {
        self.now += Duration::from_millis(16);
        let stamp = Stamp::at(self.now);
        let mut pending = Pending::new();
        pending.push(Input::Move { at, stamp });
        pending.push(Input::Down {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        });
        pending.push(Input::Up {
            button: Button::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp,
        });
        self.phases.dispatch(&mut pending, self.now);
        pending.push(Input::Move {
            at: Point::new(-10.0, -10.0),
            stamp,
        });
        self.phases.dispatch(&mut pending, self.now);
    }

    /// A press of `key` on the focused table: the handlers only, no frame.
    fn key_only(&mut self, key: NamedKey) {
        self.now += Duration::from_millis(16);
        let stamp = Stamp::at(self.now);
        let mut pending = Pending::new();
        for pressed in [true, false] {
            pending.push(Input::Key {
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
        self.phases.dispatch(&mut pending, self.now);
    }

    /// Assert every placed slot shows its key's first row, and that the
    /// `rows` in view are placed.
    fn assert_rows_shown(&mut self, rows: usize) {
        let mut placed = 0;
        for i in 0..self.keys.len() {
            let key = self.keys[i];
            if self.placed(key).is_some() {
                placed += 1;
                let first = row_of_key(u32::try_from(i).unwrap());
                assert_eq!(self.shown_row(key), Some(first), "row {i}");
            }
        }
        assert!(placed >= rows, "{placed} rows placed");
    }

    fn with<T>(&mut self, read: impl FnOnce(&kui_core::phase::Lease<'_>, &Shelf) -> T) -> T {
        let lease = self.phases.lease();
        let s = lease.state(self.st).expect("shelf");
        read(&lease, s)
    }

    fn top_row(&mut self) -> u32 {
        self.with(|lease, s| s.table.pos(lease).row)
    }

    fn cursor(&mut self) -> Option<RowKey> {
        self.with(|lease, s| s.table.cursor(lease).key)
    }

    /// The position each shown key's slot is placed at, by key.
    fn placed(&mut self, key: RowKey) -> Option<u32> {
        self.with(|lease, s| {
            let slot = s.table.slot_of(lease, key)?;
            s.table.slot_pos(lease, slot)
        })
    }

    /// The row the cell of the slot that shows `key` holds.
    fn shown_row(&mut self, key: RowKey) -> Option<Row> {
        let source = Source::fed(Shelf::table(self.st), &FED);
        self.with(|lease, s| source.row_of(lease, s, key).map(|c| *c.get(lease)))
    }

    /// Select `key` through the table's sugar (which settles), as a
    /// handler would between frames.
    fn select(&mut self, key: RowKey) {
        let source = Source::fed(Shelf::table(self.st), &FED);
        let _ = source.select(&mut self.phases.lease(), Some(key), 0);
    }
}

/// §9 test 18: a full re-sort while scrolled keeps the scroll position and
/// the cursor's key.
#[test]
fn resort_keeps_window() {
    let mut fed = Fed::new(1_000, 24);
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    fed.wheel(-4_000.0);
    let top = fed.top_row();
    assert!(top >= 190, "scrolled down: top row {top}");
    let key = fed.keys[usize::try_from(top + 3).unwrap()];
    fed.select(key);
    fed.frame();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.publish();
    assert_eq!(fed.top_row(), top, "a re-sort keeps the window");
    assert_eq!(fed.cursor(), Some(key), "the cursor keeps its key");
    // The rows in view are the re-sorted order's at the same positions.
    let first = fed.keys[999 - usize::try_from(top).unwrap()];
    assert_eq!(fed.placed(first), Some(top));
}

/// §9 test 19 (single selection): the cursor follows its key through a
/// re-sort and through a filter that drops the key and brings it back; a
/// removed key's cursor is lost, so a reused key is never selected.
#[test]
fn selection_by_identity() {
    let mut fed = Fed::new(200, 24);
    let key = fed.keys[5]; // group 1
    fed.select(key);
    fed.frame();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.publish();
    assert_eq!(fed.cursor(), Some(key));
    fed.control.set_query(Some(Below(1))); // group 0 only
    fed.publish();
    assert_eq!(fed.cursor(), Some(key), "filtered out, still the cursor");
    assert_eq!(fed.placed(key), None, "and not shown");
    fed.control.set_query(None);
    fed.publish();
    assert_eq!(fed.cursor(), Some(key), "back, still the cursor");
    assert_eq!(
        fed.shown_row(key),
        Some(row_of_key(5)),
        "out of view, its row is watched again"
    );
    fed.tx.remove(key).unwrap();
    fed.publish();
    assert_eq!(fed.cursor(), None, "a removed key's cursor is lost");
}

/// §9 test 20: inserts above an anchored view keep
/// its rows on screen; at the top with the pointer elsewhere new rows
/// show; when the top key goes, the next row below keeps its screen row.
#[test]
fn anchor_by_top_key() {
    let mut fed = Fed::new(1_000, 24);
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    fed.wheel(-2_000.0);
    let top = fed.top_row();
    assert!(top > 0);
    let top_key = fed.keys[usize::try_from(top).unwrap()];
    // Three rows that sort first.
    let mut new = Vec::new();
    let above: Vec<Row> = (1..=3)
        .map(|i| Row {
            value: -10 * i,
            ..row_of_key(0)
        })
        .collect();
    fed.tx.extend(&above, &mut new).unwrap();
    fed.publish();
    assert_eq!(
        fed.top_row(),
        top + 3,
        "the inserted rows push the view down"
    );
    assert_eq!(
        fed.placed(top_key),
        Some(top + 3),
        "the top key stays on top"
    );

    // The top key goes: the next row below keeps its screen row.
    let next_key = fed.keys[usize::try_from(top + 1).unwrap()];
    let before = fed.placed(next_key).unwrap() - fed.top_row();
    fed.tx.remove(top_key).unwrap();
    fed.publish();
    assert_eq!(fed.placed(next_key).unwrap() - fed.top_row(), before);

    // At the top, with the pointer away, new rows show.
    fed.wheel(100_000.0);
    assert_eq!(fed.top_row(), 0);
    let first = vec![Row {
        value: -1_000,
        ..row_of_key(0)
    }];
    let mut more = Vec::new();
    fed.tx.extend(&first, &mut more).unwrap();
    fed.publish();
    assert_eq!(fed.top_row(), 0);
    assert_eq!(fed.placed(more[0]), Some(0), "the new row shows at the top");
}

/// §9 test 23: a write to a key no slot shows wakes nothing; a scroll to it
/// shows its newest row.
#[test]
fn out_of_view_tick_wakes_nothing() {
    let mut fed = Fed::new(1_000, 24);
    fed.frame();
    assert!(!fed.phases.wants_frame());
    let wakes = fed.wakes();
    let far = fed.keys[700];
    let newest = Row {
        amount: 77,
        ..row_of_key(700)
    };
    fed.tx.upsert(far, newest).unwrap();
    assert_eq!(fed.wakes(), wakes, "an unshown key's write wakes nothing");
    assert!(!fed.phases.wants_frame(), "and owes no frame");
    // A shown key's does.
    fed.tx
        .upsert(
            fed.keys[2],
            Row {
                amount: 5,
                ..row_of_key(2)
            },
        )
        .unwrap();
    assert!(fed.wakes() > wakes, "a shown key's write wakes the window");
    fed.frame();
    assert_eq!(fed.shown_row(fed.keys[2]).map(|r| r.amount), Some(5));
    fed.wheel(-14_000.0);
    assert!(fed.placed(far).is_some(), "scrolled to the key");
    assert_eq!(fed.shown_row(far), Some(newest), "its newest row shows");
}

/// §9 test 24: the cursor's row stays current while it is out of view.
#[test]
fn watched_row_stays_current() {
    let mut fed = Fed::new(1_000, 24);
    let key = fed.keys[4];
    fed.select(key);
    fed.frame();
    fed.wheel(-8_000.0);
    assert_eq!(
        fed.placed(key),
        None,
        "the cursor's row is out of the window"
    );
    let newest = Row {
        amount: 42,
        ..row_of_key(4)
    };
    let wakes = fed.wakes();
    fed.tx.upsert(key, newest).unwrap();
    assert!(
        fed.wakes() > wakes,
        "a watched row's write wakes the window"
    );
    fed.frame();
    assert_eq!(fed.shown_row(key), Some(newest));
    // Back in view, it shows the same.
    fed.wheel(100_000.0);
    assert!(fed.placed(key).is_some());
    assert_eq!(fed.shown_row(key), Some(newest));
}

/// A slot re-keyed away and back between two settles keeps its row: two
/// bare writers in one batch move the window to the end and back, and Rows'
/// Build settles once.
#[test]
fn a_slot_rekeyed_away_and_back_keeps_its_row() {
    let mut fed = Fed::new(1_000, 24);
    // A cursor first: with none, a nav selects the first row in view.
    fed.select(fed.keys[0]);
    fed.frame();
    let st = fed.st;
    fed.phases.lease().update(st, |s, marks| {
        let _ = s.table.nav(marks, Nav::End);
        let _ = s.table.nav(marks, Nav::Home);
    });
    fed.frame();
    assert_eq!(fed.top_row(), 0);
    fed.assert_rows_shown(10);
}

/// A click that moves the cursor off a watched row lets it go at once: the
/// row table stops showing it, so its writes wake nothing; back in view it
/// shows its newest row.
#[test]
fn a_click_lets_the_watched_row_go() {
    let mut fed = Fed::new(1_000, 24);
    let key = fed.keys[4];
    fed.select(key);
    fed.frame();
    fed.wheel(-8_000.0);
    assert_eq!(fed.placed(key), None, "out of the window, watched");
    // A row in view: the 5th under the head.
    fed.click_only(Point::new(100.0, 20.0 + 4.5 * 20.0));
    assert_ne!(fed.cursor(), Some(key), "the click moved the cursor");
    let wakes = fed.wakes();
    let newest = Row {
        amount: 42,
        ..row_of_key(4)
    };
    fed.tx.upsert(key, newest).unwrap();
    assert_eq!(fed.wakes(), wakes, "a row nothing shows wakes nothing");
    fed.frame();
    fed.wheel(100_000.0);
    assert!(fed.placed(key).is_some());
    assert_eq!(fed.shown_row(key), Some(newest));
}

/// A click that moves the cursor from one watched row to another, both
/// out of the window, hands the watch over at once: the row it leaves
/// shows nowhere, so its writes wake nothing, and the row it takes shows,
/// so its writes wake the window; each then shows its newest row.
#[test]
fn a_click_hands_the_watch_from_one_row_to_another() {
    let mut fed = Fed::new(1_000, 24);
    let left = fed.keys[4];
    fed.select(left);
    fed.frame();
    fed.wheel(-8_000.0);
    assert_eq!(fed.placed(left), None, "out of the window, watched");
    let glass = fed.top_row();
    // The wheel realizes its window in the handler: the rows on glass are
    // out of it, and the click hits the 5th of them.
    fed.wheel_only(-2_000.0);
    let top = fed.top_row();
    assert!(
        top >= glass + 10,
        "the wheel scrolled past the rows on glass: {glass} -> {top}"
    );
    fed.click_only(Point::new(100.0, 20.0 + 4.5 * 20.0));
    let taken = fed.keys[(glass + 4) as usize];
    assert_eq!(fed.cursor(), Some(taken), "the row on glass");
    assert_eq!(fed.placed(taken), None, "out of the window");
    let wakes = fed.wakes();
    let newest_left = Row {
        amount: 42,
        ..row_of_key(4)
    };
    fed.tx.upsert(left, newest_left).unwrap();
    assert_eq!(fed.wakes(), wakes, "the row the watch left wakes nothing");
    let newest_taken = Row {
        amount: 42,
        ..row_of_key(glass + 4)
    };
    fed.tx.upsert(taken, newest_taken).unwrap();
    assert!(
        fed.wakes() > wakes,
        "the row the watch took wakes the window"
    );
    fed.frame();
    assert_eq!(fed.shown_row(taken), Some(newest_taken), "the watched row");
    fed.wheel(100_000.0);
    assert!(fed.placed(left).is_some());
    assert_eq!(fed.shown_row(left), Some(newest_left));
}

/// A settle the row table refused leaves its slots showing none, blank,
/// and the book stale. A click before the next frame (it reveals nothing,
/// so it realizes nothing) follows every slot again, as the realize's walk
/// does, and its settle shows each row in view before the frame: the
/// watch-only follow is for a book that is not stale.
#[test]
fn a_click_after_a_refused_settle_names_every_row_again() {
    let mut fed = Fed::new(1_000, 24);
    fed.frame();
    kui_table::testing::refuse_assign(true);
    fed.wheel_only(-2_000.0);
    kui_table::testing::refuse_assign(false);
    let top = fed.top_row();
    assert!(
        top >= 50,
        "the wheel scrolled past the rows on glass: {top}"
    );
    // The control: the refused settle left the rows in view blank.
    let blank = (top..top + 10)
        .filter(|&p| {
            let key = fed.keys[p as usize];
            fed.shown_row(key).is_none_or(|row| row == WAITING)
        })
        .count();
    assert_eq!(blank, 10, "the refused settle showed none");
    // The 5th row under the head, on glass before the wheel.
    fed.click_only(Point::new(100.0, 20.0 + 4.5 * 20.0));
    assert_eq!(fed.cursor(), Some(fed.keys[4]), "the row on glass");
    for p in top..top + 10 {
        let key = fed.keys[p as usize];
        assert_eq!(
            fed.shown_row(key),
            Some(row_of_key(p)),
            "row {p} shows before the frame"
        );
    }
    fed.frame();
    fed.assert_rows_shown(10);
    // The cursor's row, out of the window, is watched.
    let newest = Row {
        amount: 42,
        ..row_of_key(4)
    };
    let wakes = fed.wakes();
    fed.tx.upsert(fed.keys[4], newest).unwrap();
    assert!(
        fed.wakes() > wakes,
        "the watched row's write wakes the window"
    );
}

/// A navigation key on the focused table settles in its handler: the row
/// it moved the cursor to shows before the frame.
#[test]
fn a_nav_key_settles_in_its_handler() {
    let mut fed = Fed::with_keys(1_000, 24);
    // A press on the first row selects it and focuses the table.
    fed.click_only(Point::new(100.0, 20.0 + 0.5 * 20.0));
    fed.frame();
    assert_eq!(fed.cursor(), Some(fed.keys[0]));
    fed.key_only(NamedKey::End);
    let last = fed.keys[999];
    assert_eq!(fed.cursor(), Some(last), "End moved the cursor");
    assert_eq!(
        fed.shown_row(last),
        Some(row_of_key(999)),
        "the handler settled: its row shows before the frame"
    );
    fed.frame();
    assert_eq!(fed.shown_row(last), Some(row_of_key(999)));
}

/// A fed table whose viewport grows past the rows it realized realizes and
/// settles the new rows at Rows' Build: each shows its key's row in the
/// first frame. A pool of 24 realizes 24 rows first, which 16 shown rows
/// fit; with a pool of 64, a viewport of 32 rows needs rows past those it
/// realized at mount.
#[test]
fn a_grown_viewport_shows_its_new_rows_in_one_frame() {
    let mut fed = Fed::new(1_000, 24);
    fed.assert_rows_shown(10);
    // 16 rows under the head.
    fed.phases.set_viewport(400, 340, 1.0);
    fed.frame();
    fed.assert_rows_shown(16);
    for i in 0..16 {
        assert!(fed.placed(fed.keys[i]).is_some(), "row {i} placed");
    }
    let mut fed = Fed::new(1_000, 64);
    let realized = (0..64).take_while(|&i| fed.placed(fed.keys[i]).is_some());
    let realized = realized.count();
    assert!(realized < 32, "control: {realized} rows realized at mount");
    // 31 rows under the head, and a part of the 32nd.
    fed.phases.set_viewport(400, 640, 1.0);
    fed.frame();
    fed.assert_rows_shown(32);
    for i in 0..32 {
        assert!(fed.placed(fed.keys[i]).is_some(), "row {i} placed");
    }
}

/// The worker frees the keys a publication released once the window took
/// it: the settles after (a scroll, a selection, a scroll back) name none
/// of them, and every placed slot shows its key's row.
#[test]
fn settles_after_the_worker_frees_name_no_released_key() {
    let mut fed = Fed::new(1_000, 24);
    for p in [2, 3, 30, 31] {
        fed.tx.remove(fed.keys[p]).unwrap();
    }
    fed.publish();
    // Frees the released keys: the window took their publication.
    fed.turn();
    fed.frame();
    fed.wheel(-2_000.0);
    fed.select(fed.keys[60]);
    fed.frame();
    fed.wheel(100_000.0);
    assert_eq!(fed.top_row(), 0);
    for p in [2, 3, 30, 31] {
        assert_eq!(
            fed.placed(fed.keys[p]),
            None,
            "a released key shows nowhere"
        );
    }
    fed.assert_rows_shown(10);
}

/// A bare writer (one that holds the table only) leaves its slots to Rows'
/// Build, which settles them before any slot paints; until then the table
/// serves no cell for a slot that waits.
#[test]
fn a_bare_writer_settles_at_rows_build() {
    let mut fed = Fed::new(1_000, 24);
    // A cursor first: with none, a nav selects the first row in view.
    fed.select(fed.keys[0]);
    fed.frame();
    let st = fed.st;
    fed.phases.lease().update(st, |s, marks| {
        let _ = s.table.nav(marks, Nav::End);
    });
    // Until the settle, the last row's slot holds another key's row: no
    // cell is served for it.
    assert_eq!(fed.shown_row(fed.keys[999]), None);
    fed.frame();
    assert!(fed.top_row() > 900, "at the end");
    fed.assert_rows_shown(10);
}

/// §9 test 20's last clause: a scroll between the worker's work and the
/// apply does not jump. The apply anchors on the key on top when it applies,
/// after the scroll.
#[test]
fn a_scroll_before_the_apply_does_not_jump() {
    let mut fed = Fed::new(1_000, 24);
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    fed.wheel(-2_000.0);
    let above: Vec<Row> = (1..=3)
        .map(|i| Row {
            value: -10 * i,
            ..row_of_key(0)
        })
        .collect();
    let mut new = Vec::new();
    fed.tx.extend(&above, &mut new).unwrap();
    // The worker's work: its publication waits in the inbox, unapplied.
    fed.turn();
    fed.wheel_only(-200.0);
    let top = fed.top_row();
    let top_key = fed.keys[usize::try_from(top).unwrap()];
    fed.frame();
    assert_eq!(fed.top_row(), top + 3, "the view moves with its rows");
    assert_eq!(
        fed.placed(top_key),
        Some(top + 3),
        "the key on top stays on top"
    );
}

/// At the top with the pointer over the rows the view is anchored: rows
/// inserted above do not push the rows under the pointer.
#[test]
fn at_the_top_the_pointer_over_the_rows_anchors() {
    let mut fed = Fed::new(1_000, 24);
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    fed.point_at(Point::new(100.0, 100.0));
    let first = vec![Row {
        value: -1_000,
        ..row_of_key(0)
    }];
    let mut more = Vec::new();
    fed.tx.extend(&first, &mut more).unwrap();
    fed.publish();
    assert_eq!(fed.top_row(), 1, "the rows under the pointer stay");
    assert_eq!(fed.placed(fed.keys[0]), Some(1));
}

/// §9 test 10 on a fed table: a wheel and a down in one dispatch select the
/// row on glass, which the wheel moved out of the window: its row is
/// watched.
#[test]
fn a_click_after_a_wheel_in_one_batch_watches_the_row_on_glass() {
    let mut fed = Fed::new(1_000, 24);
    // The 5th row under the head, on glass before the wheel.
    let at = Point::new(100.0, 20.0 + 4.5 * 20.0);
    let key = fed.keys[4];
    fed.now += Duration::from_millis(16);
    let stamp = Stamp::at(fed.now);
    let mut pending = Pending::new();
    pending.push(Input::Move { at, stamp });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, -8_000.0),
        phase: WheelPhase::None,
        stamp,
    });
    pending.push(Input::Down {
        button: Button::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp,
    });
    pending.push(Input::Up {
        button: Button::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp,
    });
    fed.phases.dispatch(&mut pending, fed.now);
    fed.frame();
    assert_eq!(fed.cursor(), Some(key), "the row on glass");
    assert_eq!(fed.placed(key), None, "out of the window");
    let newest = Row {
        amount: 42,
        ..row_of_key(4)
    };
    let wakes = fed.wakes();
    fed.tx.upsert(key, newest).unwrap();
    assert!(
        fed.wakes() > wakes,
        "its write wakes the window: it is watched"
    );
    fed.frame();
    assert_eq!(fed.shown_row(key), Some(newest));
}

/// A reveal from an earlier frame is not replayed by a later apply: its
/// mark was cleared with its frame.
#[test]
fn a_reveal_from_an_earlier_frame_is_not_replayed() {
    let mut fed = Fed::new(1_000, 24);
    let source = Source::fed(Shelf::table(fed.st), &FED);
    // Key 5 is in view: the reveal scrolls nothing.
    let _ = source.reveal(&mut fed.phases.lease(), fed.keys[5]);
    fed.frame();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    fed.frame();
    fed.publish();
    assert_eq!(fed.top_row(), 0, "no reveal of key 5");
}

/// A reveal cleared in its own frame is not replayed by that frame's apply.
#[test]
fn a_reveal_cleared_in_its_frame_is_not_replayed() {
    let mut fed = Fed::new(1_000, 24);
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    let source = Source::fed(Shelf::table(fed.st), &FED);
    // Key 5 is in view: the reveal scrolls nothing, then the cursor is
    // cleared, both before the re-sort applies.
    let _ = source.reveal(&mut fed.phases.lease(), fed.keys[5]);
    let _ = source.select(&mut fed.phases.lease(), None, 0);
    fed.frame();
    fed.publish();
    assert_eq!(fed.top_row(), 0, "no reveal of key 5");
}

/// §9 test 32: a removed row keeps its value until the publication that
/// drops it.
#[test]
fn removed_row_no_flash() {
    let mut fed = Fed::new(100, 24);
    let key = fed.keys[3];
    let row = fed.shown_row(key).expect("shown");
    fed.tx.remove(key).unwrap();
    fed.frame();
    assert_eq!(
        fed.shown_row(key),
        Some(row),
        "kept until the worker drops it"
    );
    fed.publish();
    assert_eq!(fed.placed(key), None, "gone with the publication");
    assert_eq!(fed.placed(fed.keys[4]), Some(3));
}

/// A reveal made for a frame follows its key into a
/// publication that frame applies; one from an earlier frame does not.
#[test]
fn an_arrow_then_an_apply_in_one_frame_reveals_the_cursor_row() {
    for same_frame in [true, false] {
        let mut fed = Fed::new(1_000, 24);
        let key = fed.keys[10];
        fed.select(key);
        fed.frame();
        // The arrow moves the cursor to key 11, which the worker's re-sort
        // puts at position 988.
        let source = Source::fed(Shelf::table(fed.st), &FED);
        if same_frame {
            // The re-sort waits in the inbox, unapplied, when the arrow comes.
            fed.control.sort_by(SortSpec::desc(VALUE));
            fed.turn();
            let _ = source.nav(&mut fed.phases.lease(), Nav::Down);
        } else {
            // A frame between the arrow and the apply.
            let _ = source.nav(&mut fed.phases.lease(), Nav::Down);
            fed.frame();
            fed.control.sort_by(SortSpec::desc(VALUE));
            fed.turn();
        }
        fed.frame();
        fed.publish();
        let moved = fed.keys[11];
        assert_eq!(fed.cursor(), Some(moved));
        let shown = fed.placed(moved).is_some_and(|p| {
            let top = fed.top_row();
            p >= top && p < top + 10
        });
        assert_eq!(
            shown, same_frame,
            "same frame {same_frame}: the cursor row in view {shown}"
        );
    }
}

/// A reveal that scrolls nothing (its row is in view) still joins a
/// publication applied for its frame.
#[test]
fn a_reveal_in_view_then_an_apply_in_one_frame_follows_the_key() {
    let mut fed = Fed::new(1_000, 24);
    let key = fed.keys[3];
    fed.select(key);
    fed.frame();
    // The re-sort puts key 3 at position 996.
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    let source = Source::fed(Shelf::table(fed.st), &FED);
    let _ = source.reveal(&mut fed.phases.lease(), key);
    fed.frame();
    fed.publish();
    let top = fed.top_row();
    assert!(
        fed.placed(key).is_some_and(|p| p >= top && p < top + 10),
        "the revealed row followed into view (top {top})"
    );
}

/// An old reveal does not come back with a later cursor write: a cursor
/// cleared in the frame a publication applies leaves the view where it is.
#[test]
fn an_old_reveal_is_not_replayed_by_a_later_cursor_write() {
    let mut fed = Fed::new(1_000, 24);
    // Key 5 is in view: the reveal scrolls nothing.
    fed.select(fed.keys[5]);
    fed.frame();
    fed.frame();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    let source = Source::fed(Shelf::table(fed.st), &FED);
    let _ = source.select(&mut fed.phases.lease(), None, 0);
    fed.frame();
    fed.publish();
    assert_eq!(fed.top_row(), 0, "no reveal of the old cursor key");
}

/// A slot re-keyed shows no row of its old key, even while its new key's row
/// has not come.
#[test]
fn a_rekeyed_slot_shows_none_of_its_old_keys_row() {
    let mut fed = Fed::new(1_000, 24);
    let slot0_key = fed.keys[0];
    let slot = fed
        .with(|lease, s| s.table.slot_of(lease, slot0_key))
        .unwrap();
    // The settle keeps the new key's row from that slot, as an assign that
    // gives up its read does.
    kui_table::testing::hold_row(Some(u32::from(slot)));
    fed.wheel_only(-2_000.0);
    kui_table::testing::hold_row(None);
    let cell = |fed: &mut Fed| fed.with(|lease, s| *s.cells[usize::from(slot)].get(lease));
    let shows = cell(&mut fed);
    assert_ne!(shows, row_of_key(0), "never the old key's row");
    assert_eq!(shows, WAITING, "blank until its key's row comes");
    // The key's next write brings its row (the order is the keys').
    fed.frame();
    let at = fed
        .with(|lease, s| s.table.slot_pos(lease, slot))
        .expect("placed");
    let key = fed.keys[usize::try_from(at).unwrap()];
    assert_eq!(cell(&mut fed), WAITING, "still blank after the frame");
    let newest = Row {
        amount: 9,
        ..row_of_key(key)
    };
    fed.tx.upsert(key, newest).unwrap();
    fed.frame();
    assert_eq!(cell(&mut fed), newest, "the row of the key it shows");
}

/// The table reads no row through the row table's slots (`RowSlots::get`,
/// which a row table without the lock drops): it shows keys in slots
/// (`assign`) and reads which key a slot shows (`key`). One product file
/// names the row table's slots; a call broken over lines, a path call and,
/// in that file, any `get` with an argument fail the scan.
#[test]
fn the_table_calls_only_assign_and_key_on_the_row_tables_slots() {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    /// `text` with the white space around `.`, `:` and before `(` taken
    /// out, so a call rustfmt broke over lines reads as one.
    fn joined(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_whitespace() {
                let mut j = i;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let next = chars.get(j).copied();
                let prev = out.chars().last();
                if !(matches!(next, Some('.' | '(' | ':')) || matches!(prev, Some('.' | ':'))) {
                    out.push(' ');
                }
                i = j;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        out
    }
    /// The identifiers that follow each `pat` in `text`, with what follows
    /// them.
    fn after<'t>(text: &'t str, pat: &str) -> Vec<(&'t str, &'t str)> {
        text.match_indices(pat)
            .map(|(i, _)| {
                let rest = &text[i + pat.len()..];
                let n = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                (&rest[..n], &rest[n..])
            })
            .collect()
    }
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &src, &mut files);
    // The files that can reach the row table's slots: by their type, or
    // through the parts a fed source hands out.
    let mut naming: Vec<&str> = files
        .iter()
        .filter(|(_, text)| text.contains("RowSlots") || text.contains("FedParts"))
        .map(|(name, _)| name.as_str())
        .collect();
    naming.sort_unstable();
    // The table's wrapper, its re-export, and the timing frames' state
    // (testing only).
    assert!(
        naming.contains(&"fed.rs")
            && naming
                .iter()
                .all(|n| *n == "fed.rs" || *n == "lib.rs" || n.starts_with("ab/")),
        "only fed.rs, lib.rs and the timing frames name RowSlots or FedParts: {naming:?}"
    );
    for (name, text) in files.iter().filter(|(n, _)| naming.contains(&n.as_str())) {
        let text = joined(text);
        let calls: Vec<&str> = after(&text, "slots.")
            .into_iter()
            .filter(|(id, rest)| {
                !id.is_empty() && (rest.starts_with('(') || rest.starts_with("::"))
            })
            .map(|(id, _)| id)
            .collect();
        assert!(
            calls.iter().all(|&m| m == "assign" || m == "key"),
            "{name} calls only RowSlots::assign and key: {calls:?}"
        );
        // The scan sees the wrapper's own calls (a renamed binding would
        // hide them from it).
        if name == "fed.rs" {
            assert!(calls.contains(&"assign"), "the scan sees fed.rs's assign");
        }
        let paths: Vec<&str> = after(&text, "RowSlots::")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(paths.is_empty(), "{name} names RowSlots::{paths:?}");
        if name == "fed.rs" {
            let gets = after(&text, ".get(")
                .into_iter()
                .filter(|(id, rest)| !(id.is_empty() && rest.starts_with(')')))
                .count();
            assert_eq!(
                gets, 0,
                "fed.rs reads nothing through a get with an argument"
            );
        }
    }
}

/// Step 8 (design 1.5 §3.6.3): the order a fed table's head marks is the
/// one on glass. A sort the worker has published and the window has not
/// applied is not marked yet; the frame that applies it marks it.
#[test]
fn a_fed_tables_sort_is_its_applied_publications() {
    let mut fed = Fed::new(200, 24);
    let sort = |fed: &mut Fed| {
        let lease = fed.phases.lease();
        lease.state(fed.st).expect("shelf").table.sort(&lease)
    };
    assert_eq!(sort(&mut fed), SortSpec::KEYS, "control: by key");
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    assert_eq!(sort(&mut fed), SortSpec::KEYS, "published, not applied");
    fed.frame();
    assert_eq!(sort(&mut fed), SortSpec::desc(VALUE));
    fed.control.sort_by(SortSpec::asc(VALUE));
    fed.publish();
    assert_eq!(sort(&mut fed), SortSpec::asc(VALUE));
}

/// Step 8 marks only on a change: the frame that applies a publication in
/// a new order paints one node more than the same table with a head that
/// reads no order (no `on_sort`): the head. A publication in the same order
/// paints what that table paints. Counted against it, not read off the
/// delta: a head painted the same writes no segment.
#[test]
fn the_head_paints_the_order_in_the_frame_that_applies_it() {
    let paints = |sortable: bool| {
        let mut fed = Fed::mount(200, 24, NavKeys::NONE, sortable);
        fed.frame();
        fed.control.sort_by(SortSpec::desc(VALUE));
        fed.turn();
        let before = fed.phases.visits();
        fed.frame();
        let order = fed.phases.visits().since(before).lane(PAINT);
        // The top row's new amount: the worker publishes again, in the
        // same order.
        let pushes = fed.pump.pushes();
        fed.tx
            .upsert(
                fed.keys[199],
                Row {
                    amount: 5,
                    ..row_of_key(199)
                },
            )
            .unwrap();
        let before = fed.phases.visits();
        fed.publish();
        let same = fed.phases.visits().since(before).lane(PAINT);
        assert!(
            fed.pump.pushes() > pushes,
            "control: the worker published again"
        );
        (order, same)
    };
    let (plain_order, plain_same) = paints(false);
    let (order, same) = paints(true);
    assert!(plain_same > 0, "control: the new amount paints its row");
    assert_eq!(
        order,
        plain_order + 1,
        "the frame that applies the order paints the head"
    );
    assert_eq!(
        same, plain_same,
        "a publication in the same order paints no head"
    );
}
