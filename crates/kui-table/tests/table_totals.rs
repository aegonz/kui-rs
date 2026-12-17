//! The totals row pinned under a table's rows (design 1.5 §3.7.5): a fed
//! table's sums follow its worker's publications (design 1.5 §9 test 27),
//! an app-ordered table writes its own, and a change of a sum repaints the
//! totals row alone, allocating nothing once warm. A table without
//! `.totals()` mounts no totals node and reads as it did.

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use kui_core::cells::{Capacity, Local, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::{Inbox, Never};
use kui_core::layout::Align;
use kui_core::node::NodeId;
use kui_core::numeric::Num;
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig,
    Untracked, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_data::SortSpec;
use kui_data::ab::{AMOUNT, BLANK, Below, Columns, GROUP, Row, VALUE};
use kui_data::testing::{Control, Pump, Turn};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec};
use kui_table::{
    Cell, Col, FedParts, FedSource, Level, MAX_TOTALS, PubMsg, RowInk, RowKey, Slot, SlotRowBody,
    Source, Table, TableHeadBody, TableState, Tone, Totals, TotalsBody,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_widgets::{Component, Look, Token, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const ROW_H: f32 = 20.0;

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

/// Wait for the figures' numeric table: counted, not timed, so a stopped
/// run still lands it (60 s of waits).
fn wait_for_numeric(phases: &mut Phases, figures: StyleId) {
    let mut waits = 0_u32;
    loop {
        let engine = phases.text_mut().expect("text engine");
        engine.drain_numeric();
        if engine.numeric(figures).is_some() {
            return;
        }
        waits += 1;
        assert!(waits < 60_000, "the numeric table did not land");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The text styles: figures and words, 12 points.
fn styles() -> (DeclaredStyles, StyleId, StyleId) {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line());
    (declared, figures, text)
}

/// Every node under the root, depth first, in child order.
fn all_nodes(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut found = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        found.push(node);
        if let Some(children) = nodes.children(node) {
            let kids: Vec<_> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    all_nodes(phases)
        .into_iter()
        .filter(|&node| phases.body::<B>(node).is_some())
        .collect()
}

fn segment_glyphs(delta: &FrameDelta, node: NodeId) -> Vec<GlyphRec> {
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
        .filter_map(|run| delta.run_records::<GlyphRec>(run))
        .flatten()
        .copied()
        .collect()
}

/// Whether the frame that wrote `delta` painted `node` (its segment was
/// written).
fn painted_in(delta: &FrameDelta, node: NodeId) -> bool {
    delta
        .segments()
        .iter()
        .any(|w| w.id.index() == node.index())
}

/// Whether two column boxes agree, to a thousandth of a point.
fn close(a: Option<[f32; 2]>, b: Option<[f32; 2]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3),
        _ => false,
    }
}

/// Build, Measure, Place and Paint visits.
fn lanes(v: kui_core::visits::Visits) -> (u64, u64, u64, u64) {
    (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT))
}

/// The two sums the tests' totals rows show: an amount in hundredths and a
/// count.
const fn sums(amount: i128, count: i128) -> [i128; MAX_TOTALS] {
    let mut out = [0; MAX_TOTALS];
    out[0] = amount;
    out[1] = count;
    out
}

// ---------------------------------------------------------------------
// An app-ordered table.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    id: i64,
    units: i64,
    count: i64,
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
    }
}

#[inline(never)]
fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    &state.rows[(key as usize).min(state.rows.len() - 1)]
}

fn shelf_cell(row: &Product, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::int(row.id), Tone::Plain),
        1 => Cell::Num(Num::wide(i128::from(row.units), 2).grouped(), Tone::Plain),
        _ => Cell::Num(Num::int(row.count), Tone::Plain),
    }
}

fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, _row: &Product) -> RowInk {
    RowInk::default()
}

/// The amount in hundredths, grouped, and the count; the first column
/// shows the label.
fn shelf_totals(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    match col {
        1 => Cell::Num(Num::wide(sums[0], 2).grouped(), Tone::Plain),
        2 => Cell::Num(Num::wide(sums[1], 0), Tone::Plain),
        _ => Cell::Empty,
    }
}

/// The columns each call of [`recording_totals`] was given, a bit a column.
static ASKED: AtomicU32 = AtomicU32::new(0);

/// [`shelf_totals`], recording the columns it is called for.
fn recording_totals(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    ASKED.fetch_or(1 << col, Ordering::Relaxed);
    shelf_totals(sums, col)
}

const TOTALS: Totals = Totals::new("Total", shelf_totals);

static COLS: [Col; 3] = [
    Col {
        id: 0,
        title: "ITEM",
        chars: 6,
        align: Align::Min,
        priority: 0,
    },
    Col {
        id: 1,
        title: "AMOUNT",
        chars: 14,
        align: Align::Max,
        priority: 0,
    },
    // Four characters: a count of five digits draws the overflow mark.
    Col {
        id: 2,
        title: "COUNT",
        chars: 4,
        align: Align::Max,
        priority: 0,
    },
];

#[derive(PartialEq)]
struct Screen {
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    totals: Option<Totals>,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = Table::new(&COLS, self.source, shelf_cell, shelf_ink)
            .styles(self.figures, self.text)
            .resizable(true);
        if let Some(totals) = self.totals {
            ui.add(table.totals(totals));
        } else {
            ui.add(table);
        }
    }
}

/// 40 rows in a 16-slot pool.
const ROWS: u32 = 40;

type Totaled = TotalsBody<Shelf>;

struct Win {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Shelf>,
    look: Look,
}

impl Win {
    /// A table of [`ROWS`] rows, with `totals` or none.
    fn mount(totals: Option<Totals>) -> Self {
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
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 16, ROW_H),
                rows: (0..ROWS)
                    .map(|i| {
                        cx.local(Product {
                            id: i64::from(i),
                            units: i64::from(i) * 125,
                            count: 1,
                        })
                    })
                    .collect(),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..ROWS).map(Slot::row));
            });
            (themes, st)
        };
        let look = themes.look();
        let phases = unrooted.root(themes.root(Screen {
            source: Source::keyed(Shelf::table(st), shelf_row),
            figures,
            text,
            totals,
        }));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            st,
            look,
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

    /// Every record on glass, from a full replay.
    fn replay(&mut self) {
        self.delta.reset();
        self.phases.replay(&mut self.delta);
    }

    fn update<T>(&mut self, write: impl FnOnce(&mut Shelf, &mut Marks) -> T) -> T {
        let mut out = None;
        self.phases.lease().update(self.st, |s, marks| {
            out = Some(write(s, marks));
        });
        out.expect("shelf")
    }

    fn set_totals(&mut self, totals: [i128; MAX_TOTALS]) -> bool {
        self.update(|s, marks| s.table.set_totals(marks, totals))
    }

    fn totals(&mut self) -> [i128; MAX_TOTALS] {
        let lease = self.phases.lease();
        lease.state(self.st).expect("shelf").table.totals(&lease)
    }

    fn totals_node(&self) -> NodeId {
        let found = nodes_of::<Totaled>(&self.phases);
        assert_eq!(found.len(), 1, "one totals row");
        found[0]
    }

    /// The sums the totals row's last Paint drew.
    fn painted(&self) -> [i128; MAX_TOTALS] {
        self.phases
            .body::<Totaled>(self.totals_node())
            .expect("the totals row")
            .painted()
    }

    /// The box of the column at `place`: the totals row's, the head's and
    /// the first slot's, as each last laid it out.
    fn boxes(&self, place: u8) -> [Option<[f32; 2]>; 3] {
        let head = nodes_of::<TableHeadBody<Shelf>>(&self.phases)[0];
        let slot = nodes_of::<SlotRowBody<Shelf, Product>>(&self.phases)[0];
        [
            self.phases
                .body::<Totaled>(self.totals_node())
                .and_then(|b| b.col_box(place)),
            self.phases
                .body::<TableHeadBody<Shelf>>(head)
                .and_then(|b| b.col_box(place)),
            self.phases
                .body::<SlotRowBody<Shelf, Product>>(slot)
                .and_then(|b| b.col_box(place)),
        ]
    }

    /// The totals row's glyphs drawn in `token`'s ink, from a full replay.
    fn totals_glyphs(&mut self, token: Token) -> Vec<GlyphRec> {
        self.replay();
        let paint = self.look.paint(token).word();
        segment_glyphs(&self.delta, self.totals_node())
            .into_iter()
            .filter(|g| g.color() == paint)
            .collect()
    }
}

/// `Num`'s size did not move `Cell`'s or `Slot`'s (a slot cell per pool
/// slot, a row per position of an app-ordered table).
///
/// Breaks if `Num` grows or takes an `i128` field (alignment 16).
#[test]
fn cell_and_slot_sizes_unchanged() {
    assert_eq!((size_of::<Num>(), align_of::<Num>()), (64, 8));
    assert_eq!((size_of::<Cell>(), align_of::<Cell>()), (72, 8));
    assert_eq!((size_of::<Slot>(), align_of::<Slot>()), (80, 8));
}

/// A change of a sum repaints the totals row alone: one Paint, no Build,
/// Measure or Place, and the row draws the new sums.
///
/// Breaks if another node reads the totals, or the totals row reads them
/// in Measure, or reads something the write also marks.
#[test]
fn a_totals_change_repaints_the_totals_row_alone() {
    let mut win = Win::mount(Some(TOTALS));
    assert_eq!(win.painted(), [0; MAX_TOTALS], "mounted with no sums");
    for (amount, count) in [(123_456, 7), (-5, 0), (i128::from(i64::MAX) * 3, 9_999)] {
        let before = win.phases.visits();
        assert!(win.set_totals(sums(amount, count)));
        win.frame();
        let v = win.phases.visits().since(before);
        assert_eq!(lanes(v), (0, 0, 0, 1), "the totals row repaints alone");
        assert!(painted_in(&win.delta, win.totals_node()), "it is that one");
        assert_eq!(win.painted(), sums(amount, count));
    }
}

/// Writing the sums the table holds marks nothing: no visit at all, and
/// the writer says so. A fed table's publication with the same sums (a
/// re-sort) leaves the totals row unpainted.
///
/// Breaks if the writer or apply step 4 marks the cell without a change.
#[test]
fn the_same_totals_mark_nothing() {
    let mut win = Win::mount(Some(TOTALS));
    assert!(win.set_totals(sums(500, 2)), "control: a change");
    win.frame();
    let before = win.phases.visits();
    assert!(!win.set_totals(sums(500, 2)), "the same sums: no change");
    win.frame();
    let v = win.phases.visits().since(before);
    assert_eq!(lanes(v), (0, 0, 0, 0));
    assert_eq!(v.lane(PROPS), 0);

    let mut fed = Fed::new(300);
    let totals = fed.totals_node();
    // A re-sort moves rows, not sums.
    let pushes = fed.pump.pushes();
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.turn();
    fed.frame();
    assert!(fed.pump.pushes() > pushes, "control: a publication");
    assert!(
        !painted_in(&fed.delta, totals),
        "a publication with the same sums leaves the totals row"
    );
    // Control: one that changes a sum paints it.
    let k = fed.keys[3];
    fed.upsert(
        k,
        Row {
            amount: 1_000,
            ..row_of_key(3)
        },
    );
    fed.turn();
    fed.frame();
    assert!(painted_in(&fed.delta, totals), "control: a new sum paints");
    fed.check("a new sum");
}

/// An app-ordered table writes its own sums, in the update that writes its
/// rows; the table reads them back and the totals row draws them.
///
/// Breaks if `set_totals` drops its sums or `totals` reads another cell.
#[test]
fn an_app_ordered_table_sets_its_totals() {
    let mut win = Win::mount(Some(TOTALS));
    assert_eq!(win.totals(), [0; MAX_TOTALS]);
    let changed = win.update(|s, marks| {
        s.table.set_rows(marks, (0..ROWS / 2).map(Slot::row));
        s.table.set_totals(marks, sums(250_000, 20))
    });
    assert!(changed);
    win.frame();
    assert_eq!(win.totals(), sums(250_000, 20));
    assert_eq!(win.painted(), sums(250_000, 20));
    // Every one of the eight sums is kept.
    let all: [i128; MAX_TOTALS] = std::array::from_fn(|i| i128::try_from(i).unwrap() - 4);
    assert!(win.set_totals(all));
    win.frame();
    assert_eq!(win.totals(), all);
    assert_eq!(win.painted(), all);
}

/// The label draws in the first column shown, in the label's ink, inside
/// its box; the cell fn is called for every other column and never for
/// the first. The totals row lays its columns out where the head and the
/// rows do.
///
/// Breaks if the label moves to another column, the cell fn is called for
/// the first, or the totals row lays its columns out apart from the rows.
#[test]
fn the_label_draws_in_the_first_column() {
    ASKED.store(0, Ordering::Relaxed);
    let mut win = Win::mount(Some(Totals::new("Total", recording_totals)));
    assert!(win.set_totals(sums(1_234_567, 42)));
    win.frame();
    let asked = ASKED.load(Ordering::Relaxed);
    assert_eq!(asked & 1, 0, "never for the first column");
    assert_eq!(asked & 0b110, 0b110, "for each other column");
    for place in 0..3 {
        let [totals, head, slot] = win.boxes(place);
        assert!(totals.is_some(), "column {place} is shown");
        assert!(
            close(totals, head),
            "column {place}: {totals:?}, head {head:?}"
        );
        assert!(
            close(totals, slot),
            "column {place}: {totals:?}, rows {slot:?}"
        );
    }
    let [Some([x0, x1]), _, _] = win.boxes(0) else {
        panic!("the first column is shown");
    };
    assert_ne!(
        win.look.paint(Token::Muted).word(),
        win.look.paint(Token::Text).word(),
        "control: the label's ink and the figures' differ"
    );
    let label = win.totals_glyphs(Token::Muted);
    assert_eq!(label.len(), "Total".len(), "the label's glyphs");
    for g in &label {
        assert!(
            g.origin[0] >= x0 && g.origin[0] < x1,
            "a label glyph at {} is outside [{x0}, {x1})",
            g.origin[0]
        );
    }
    // The figures draw in the plain ink, right of the label's column.
    let figures = win.totals_glyphs(Token::Text);
    assert_eq!(figures.len(), "12,345.67".len() + "42".len());
    assert!(figures.iter().all(|g| g.origin[0] >= x1));
}

/// A total wider than its column draws the overflow mark (`####`, in the
/// overflow ink), as a slot's figure does; one that fits draws none.
///
/// Breaks if the totals row draws its cells other than as a slot does.
#[test]
fn an_overflowing_total_draws_the_mark() {
    let mut win = Win::mount(Some(TOTALS));
    assert!(win.set_totals(sums(100, 42)));
    win.frame();
    assert!(
        win.totals_glyphs(Token::Warning).is_empty(),
        "control: a count that fits draws no mark"
    );
    assert!(win.set_totals(sums(100, 12_345)));
    win.frame();
    assert_eq!(
        win.totals_glyphs(Token::Warning).len(),
        4,
        "a five-figure count in four characters draws ####"
    );
}

/// A table without `.totals()` mounts no totals node: the same nodes, in
/// the same order, reading the same cells, as one with it less its totals
/// row; a tick costs the same in both, and a write of the sums reaches no
/// node of the table without it.
///
/// Breaks if a table without totals mounts or reads anything for them.
#[test]
fn a_table_without_totals_mounts_no_node() {
    let mut plain = Win::mount(None);
    let mut totaled = Win::mount(Some(TOTALS));
    assert!(nodes_of::<Totaled>(&plain.phases).is_empty());
    let a = all_nodes(&plain.phases);
    let mut b = all_nodes(&totaled.phases);
    let at = b
        .iter()
        .position(|&n| n == totaled.totals_node())
        .expect("the totals row");
    b.remove(at);
    assert_eq!(a.len(), b.len(), "one node more with totals");
    for (&x, &y) in a.iter().zip(&b) {
        for lane in [BUILD, MEASURE, PLACE, PAINT, PROPS] {
            let rx: Vec<u32> = plain.phases.reads(x, lane).collect();
            let ry: Vec<u32> = totaled.phases.reads(y, lane).collect();
            assert_eq!(rx, ry, "a node's reads in lane {lane}");
        }
    }
    // A tick of a row in view.
    for win in [&mut plain, &mut totaled] {
        let before = win.phases.visits();
        win.update(|s, marks| {
            s.rows[2].edit(marks, |p| p.units += 1);
        });
        win.frame();
        assert_eq!(lanes(win.phases.visits().since(before)), (0, 0, 0, 1));
    }
    // The sums reach no node of the table without a totals row.
    let before = plain.phases.visits();
    assert!(plain.set_totals(sums(9, 9)));
    plain.frame();
    assert_eq!(lanes(plain.phases.visits().since(before)), (0, 0, 0, 0));
}

/// A resize of a column lays the totals row out with the head and the
/// rows, and repaints it with the same sums.
///
/// Breaks if the totals row reads no widths, or reads them in Measure only.
#[test]
fn a_column_resize_repaints_the_totals() {
    let mut win = Win::mount(Some(TOTALS));
    assert!(win.set_totals(sums(4_200, 3)));
    win.frame();
    let [Some(before), ..] = win.boxes(1) else {
        panic!("column 1 is shown");
    };
    let mut widths = [0_u16; kui_table::MAX_COLS];
    widths[0] = 120;
    assert!(win.update(|s, marks| s.table.set_column_widths(marks, widths)));
    win.frame();
    assert!(
        painted_in(&win.delta, win.totals_node()),
        "the totals row repaints"
    );
    let [totals, head, slot] = win.boxes(1);
    let [x0, x1] = totals.expect("column 1 is shown");
    assert!(
        x0 > before[0],
        "column 1 moved right: {x0} from {}",
        before[0]
    );
    assert!(((x1 - x0) - (before[1] - before[0])).abs() < 1e-3);
    assert!(close(totals, head), "{totals:?}, head {head:?}");
    assert!(close(totals, slot), "{totals:?}, rows {slot:?}");
    assert_eq!(win.painted(), sums(4_200, 3));
}

/// `set_totals` on a fed table panics, as `set_rows` does: its sums are
/// the worker's.
#[test]
#[should_panic(expected = "set_totals on a fed table")]
fn set_totals_on_a_fed_table_panics() {
    let mut fed = Fed::new(10);
    fed.phases.lease().update(fed.st, |s, marks| {
        s.table.set_totals(marks, sums(1, 1));
    });
}

/// Once warm, a change of the sums allocates nothing: the writer, its
/// frame, and a fed table's totals-only publication applied in a frame.
///
/// Breaks if the totals row's Paint or the apply's step 4 allocates.
#[test]
fn a_totals_change_allocates_nothing_once_warm() {
    let mut win = Win::mount(Some(TOTALS));
    for (amount, count) in [(1, 1), (-99_999, 12_345), (7, 7)] {
        win.set_totals(sums(amount, count));
        win.frame();
    }
    // Positive control: the counting allocator observes a planted one.
    let start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let control = Snapshot::now().since(start).region(0);
    drop(planted);
    assert_eq!(control.allocs, 1, "the control counts its allocation");

    let start = Snapshot::now();
    assert!(win.set_totals(sums(-123_456_789, 12)));
    win.frame();
    let counted = Snapshot::now().since(start).region(0);
    assert_eq!(win.painted(), sums(-123_456_789, 12), "control: it drew");
    assert_eq!(counted.allocs, 0, "a totals change allocates nothing");

    // A fed table: the worker's turn outside the count, its frame inside.
    let mut fed = Fed::new(300);
    let k = fed.keys[299];
    for amount in [5, 6, 7, 8] {
        fed.upsert(
            k,
            Row {
                amount,
                ..row_of_key(299)
            },
        );
        fed.turn();
        fed.frame();
    }
    fed.upsert(
        k,
        Row {
            amount: 9,
            ..row_of_key(299)
        },
    );
    fed.turn();
    let start = Snapshot::now();
    fed.frame();
    let counted = Snapshot::now().since(start).region(0);
    assert_eq!(fed.painted(), fed.expected(), "control: it applied");
    assert_eq!(
        counted.allocs, 0,
        "a totals-only publication allocates nothing"
    );
}

// ---------------------------------------------------------------------
// A fed table.

kui_core::state! {
    struct Feed {
        table: TableState,
        cells: Box<[Local<Row>]>,
        rows: Untracked<RowSlots<Row>>,
    }
}

const POOL: u16 = 24;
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
);

fn drained(s: &mut Feed, marks: &mut Marks, slot: u32, row: &Row) {
    FED.drained(s, marks, slot, row);
}

fn applied(s: &mut Feed, marks: &mut Marks, msg: &mut PubMsg) {
    FED.apply(s, marks, msg);
}

fn feed_cell(row: &Row, col: u8) -> Cell {
    match col {
        VALUE => Cell::Num(Num::int(row.value), Tone::Plain),
        AMOUNT => Cell::Num(Num::int(row.amount), Tone::Plain),
        _ => Cell::Num(Num::uint(u64::from(row.group)), Tone::Plain),
    }
}

fn feed_ink(_rd: &Rd<'_, lane::Paint>, _s: &Feed, row: &Row) -> RowInk {
    RowInk {
        level: if row.value == BLANK {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

/// The spec's sums: the amount (its first) and the value (its second), in
/// their own columns; the group's column shows the label.
fn feed_totals(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    match col {
        AMOUNT => Cell::Num(Num::wide(sums[0], 0).grouped(), Tone::Plain),
        VALUE => Cell::Num(Num::wide(sums[1], 0), Tone::Plain),
        _ => Cell::Empty,
    }
}

static FED_COLS: [Col; 3] = [
    Col {
        id: GROUP,
        title: "GROUP",
        chars: 6,
        align: Align::Min,
        priority: 0,
    },
    Col {
        id: VALUE,
        title: "VALUE",
        chars: 10,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: AMOUNT,
        title: "AMOUNT",
        chars: 28,
        align: Align::Max,
        priority: 0,
    },
];

#[derive(PartialEq)]
struct FedScreen {
    table: kui_core::phase::Lens<Feed, TableState>,
    figures: StyleId,
    text: StyleId,
}

impl Component for FedScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            Table::fed(&FED_COLS, self.table, &FED, feed_cell, feed_ink)
                .styles(self.figures, self.text)
                .totals(Totals::new("Sum", feed_totals)),
        );
    }
}

/// Key `k`'s first row: its value orders the keys as their numbers do,
/// its group is `k % 4`, its amount a spread of signs.
fn row_of_key(k: u32) -> Row {
    Row {
        value: i64::from(k) * 10,
        amount: i64::from(k % 97) * 13 - 400,
        group: u16::try_from(k % 4).unwrap(),
        name: [0; 16],
    }
}

/// A fed table of `n` rows, 10 in view, the worker's loop body turned by
/// hand, and a model of its rows to sum afresh.
struct Fed {
    phases: Phases,
    st: StateId<Feed>,
    tx: RowTableTx<Row>,
    pump: Pump<Columns>,
    control: Control<Columns>,
    keys: Vec<RowKey>,
    delta: FrameDelta,
    /// Each key's row while it is in the table.
    model: Vec<Option<Row>>,
    /// The query's bound, as the worker was told it.
    query: Option<Below>,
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
        unrooted.set_viewport(400, 260, 1.0);
        let (themes, st, tx, pump, control) = {
            let mut lease = unrooted.lease();
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let table = RowTable::new(lease.changes(), Capacity::new(KEYS, 1_024), u32::from(POOL));
            let (inbox, out) = Inbox::new(lease.changes(), 3, Never);
            let slots = table.slots;
            let st = lease.insert_state(|cx| Feed {
                table: TableState::fed(cx, POOL, ROW_H),
                cells: (0..POOL).map(|_| cx.local(WAITING)).collect(),
                rows: Untracked::new(slots),
            });
            lease.own_row_table(table.feed, st, drained);
            lease.own_inbox(inbox, st, applied);
            let (pump, control) = Pump::new(table.worker, table.tx.clone(), Columns, out);
            (themes, st, table.tx, pump, control)
        };
        let phases = unrooted.root(themes.root(FedScreen {
            table: Feed::table(st),
            figures,
            text,
        }));
        let mut fed = Self {
            phases,
            st,
            tx,
            pump,
            control,
            keys: Vec::new(),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            model: Vec::new(),
            query: None,
        };
        let rows: Vec<Row> = (0..n).map(row_of_key).collect();
        fed.tx
            .extend(&rows, &mut fed.keys)
            .expect("room for the rows");
        let keys = fed.keys.clone();
        for (&k, &row) in keys.iter().zip(&rows) {
            fed.hold(k, Some(row));
        }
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

    /// The model's row of key `k`.
    fn hold(&mut self, k: RowKey, row: Option<Row>) {
        let at = k as usize;
        if self.model.len() <= at {
            self.model.resize(at + 1, None);
        }
        self.model[at] = row;
    }

    fn insert(&mut self, row: Row) -> RowKey {
        let k = self.tx.insert(row).expect("room");
        self.hold(k, Some(row));
        k
    }

    fn upsert(&mut self, k: RowKey, row: Row) {
        self.tx.upsert(k, row).expect("a live key");
        self.hold(k, Some(row));
    }

    fn remove(&mut self, k: RowKey) {
        self.tx.remove(k).expect("a live key");
        self.hold(k, None);
    }

    fn set_query(&mut self, query: Option<Below>) {
        self.query = query;
        self.control.set_query(query);
    }

    /// The spec's sums, afresh, over the rows the query keeps.
    fn expected(&self) -> [i128; MAX_TOTALS] {
        let mut out = [0_i128; MAX_TOTALS];
        for row in self.model.iter().flatten() {
            if self.query.is_some_and(|q| row.group >= q.0) {
                continue;
            }
            out[0] += i128::from(row.amount);
            out[1] += if row.value == BLANK {
                0
            } else {
                i128::from(row.value)
            };
        }
        out
    }

    fn totals(&mut self) -> [i128; MAX_TOTALS] {
        let lease = self.phases.lease();
        lease.state(self.st).expect("feed").table.totals(&lease)
    }

    fn totals_node(&self) -> NodeId {
        let found = nodes_of::<TotalsBody<Feed>>(&self.phases);
        assert_eq!(found.len(), 1, "one totals row");
        found[0]
    }

    fn painted(&self) -> [i128; MAX_TOTALS] {
        self.phases
            .body::<TotalsBody<Feed>>(self.totals_node())
            .expect("the totals row")
            .painted()
    }

    /// The table's sums and the totals row's equal a fresh sum.
    fn check(&mut self, after: &str) {
        let want = self.expected();
        assert_eq!(self.totals(), want, "the table's sums after {after}");
        assert_eq!(self.painted(), want, "the row's sums after {after}");
    }

    /// Each slot's position.
    fn layout(&mut self) -> Vec<Option<u32>> {
        let lease = self.phases.lease();
        let table = &lease.state(self.st).expect("feed").table;
        (0..table.slots_len())
            .map(|s| table.slot_pos(&lease, s))
            .collect()
    }
}

/// Design 1.5 §9 test 27: through inserts, upserts, removes, a filter and
/// sorts, with a real worker, the table's sums equal a fresh `i128` sum
/// over the rows the query keeps, and the totals row draws them. Amounts
/// near `i64::MAX` take the sum past the `i64` range.
///
/// Breaks if apply step 4 drops a publication's sums, or the totals row
/// draws other sums than the table holds.
#[test]
fn totals_follow_the_filter() {
    let mut fed = Fed::new(300);
    fed.check("the first publication");
    assert_ne!(fed.expected()[0], 0, "control: the rows sum to something");

    for i in 0..20_u32 {
        fed.insert(row_of_key(1_000 + i));
    }
    for i in 0..30_usize {
        let k = fed.keys[i * 7];
        let amount = if i < 4 {
            i64::MAX - i64::try_from(i).unwrap()
        } else {
            -i64::try_from(i).unwrap() * 1_001
        };
        let row = Row {
            amount,
            ..row_of_key(k)
        };
        fed.upsert(k, row);
    }
    for i in 0..15_usize {
        let k = fed.keys[i * 11 + 1];
        fed.remove(k);
    }
    fed.publish();
    fed.check("inserts, upserts and removes");
    assert!(
        fed.expected()[0] > i128::from(i64::MAX),
        "control: the amounts sum past i64"
    );

    fed.set_query(Some(Below(2)));
    fed.publish();
    fed.check("a filter");
    fed.control.sort_by(SortSpec::desc(VALUE));
    fed.publish();
    fed.check("a sort by value");
    fed.control.sort_by(SortSpec::asc(AMOUNT));
    fed.publish();
    fed.check("a sort by amount");

    // Under the filter: rows that leave it, rows that join it, a removal.
    for i in 0..12_usize {
        let k = fed.keys[i * 13 + 2];
        if fed.model[k as usize].is_none() {
            continue;
        }
        let row = Row {
            group: u16::try_from(i % 4).unwrap(),
            amount: i64::try_from(i).unwrap() * 77,
            ..row_of_key(k)
        };
        fed.upsert(k, row);
    }
    fed.remove(fed.keys[200]);
    fed.publish();
    fed.check("writes under the filter");

    fed.set_query(None);
    fed.publish();
    fed.check("the filter cleared");
}

/// A publication that changes only a sum (a write to a row out of view)
/// paints the totals row alone and moves no slot.
///
/// Breaks if step 4 marks more than its cell, or the apply moves slots
/// when the order stands.
#[test]
fn a_totals_only_publication_moves_no_slot() {
    let mut fed = Fed::new(300);
    let layout = fed.layout();
    let k = fed.keys[299];
    assert!(
        layout.iter().flatten().all(|&p| p < 299),
        "control: the row written is out of view"
    );
    let before = fed.phases.visits();
    fed.upsert(
        k,
        Row {
            amount: 5_000,
            ..row_of_key(299)
        },
    );
    let pushes = fed.pump.pushes();
    fed.turn();
    assert_eq!(fed.pump.pushes(), pushes + 1, "control: one publication");
    fed.frame();
    let v = fed.phases.visits().since(before);
    assert_eq!(lanes(v), (0, 0, 0, 1), "the totals row repaints alone");
    assert!(painted_in(&fed.delta, fed.totals_node()));
    assert_eq!(fed.layout(), layout, "no slot moved");
    fed.check("a write out of view");
}
