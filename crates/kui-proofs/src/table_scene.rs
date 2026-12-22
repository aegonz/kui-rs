//! A table's totals row and pinned first column, in a window of their own:
//! the `table_gallery` binary's scene, which its tests open headless (no
//! window).
//!
//! 20,000 seeded parcels in 10 columns, ordered, filtered and summed by a
//! data worker on its own thread ([`Worker`]). The window is narrower than
//! the columns, so the parcel number stays where it is while the other
//! columns scroll sideways under it (a sideways wheel), and the totals row
//! under the rows sums the weight and the volume of the parcels the depot
//! filter keeps: the keys above the table pick the filter. Widened until
//! the columns fit, the table is whole again.

use std::sync::Arc;

use kui_app::WindowOptions;
use kui_core::cells::{Capacity, Local, RowSlots, RowTable};
use kui_core::inbox::{Inbox, Never};
use kui_core::layout::{Align, EdgeInsets, Size};
use kui_core::numeric::Num;
use kui_core::phase::{Action, ActionCx, Config, Lease, Marks, Rd, StateId, Untracked, lane};
use kui_data::{MAX_TOTALS, PubMsg, RowSpec, Worker};
use kui_table::{
    Cell, Col, FedParts, FedSource, Level, NavKeys, RowInk, Table, TableState, Tone, Totals,
};
use kui_text::{FontLibrary, StyleId, TextStyle};
use kui_theme_rubber::THEME;
use kui_widgets::{Button, Component, Label, Lay, Root, Token, Ui};

/// The table's figures: 12 pt, tabular, one line.
pub const FIGURES: StyleId = StyleId::at(0);
/// Its titles and the keys' labels: 12 pt, one line.
pub const TEXT: StyleId = StyleId::at(1);

/// The parcels the scene holds.
pub const PARCELS: u32 = 20_000;
/// The depots they come from.
pub const DEPOTS: u8 = 8;
/// The slots the table shows its rows in.
const POOL: u16 = 40;
/// A row's height in points.
const ROW_H: f32 = 20.0;
/// The window's size: narrower than the table's columns.
pub const SIZE: Size = Size::new(520.0, 520.0);
/// The window's title.
pub const TITLE: &str = "kui: table gallery";

/// A parcel: its number, its depot, its weight in grams and its sides in
/// millimetres (length, width, height).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parcel {
    pub number: u32,
    pub depot: u8,
    pub grams: i64,
    pub sides: [i64; 3],
}

impl Parcel {
    /// Parcel `i` of the seeded set.
    #[must_use]
    pub fn seeded(i: u32) -> Self {
        let mut x = u64::from(i).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66;
        let mut draw = |below: u64| {
            x ^= x >> 33;
            x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
            x ^= x >> 29;
            x % below
        };
        let mut figure = |base: i64, below: u64| base + i64::try_from(draw(below)).unwrap_or(0);
        let depot = u8::try_from(figure(0, u64::from(DEPOTS))).unwrap_or(0);
        Self {
            number: 100_000 + i,
            depot,
            grams: figure(50, 30_000),
            sides: [figure(100, 900), figure(50, 600), figure(20, 400)],
        }
    }

    /// Its volume in cubic centimetres.
    #[must_use]
    pub const fn volume(&self) -> i64 {
        self.sides[0] * self.sides[1] * self.sides[2] / 1_000
    }
}

/// What a slot shows while it waits for its parcel.
const WAITING: Parcel = Parcel {
    number: 0,
    depot: 0,
    grams: 0,
    sides: [0; 3],
};

/// The worker's spec: sorts by any column, keeps the parcels of the depots
/// below a bound, and sums the weight and the volume.
#[derive(Clone, Copy, Debug, Default)]
pub struct Parcels;

/// Keep the parcels of the depots below this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Below(pub u8);

impl RowSpec for Parcels {
    type Row = Parcel;
    type Proj = Parcel;
    type Query = Below;

    fn project(&self, row: &Parcel) -> Parcel {
        *row
    }

    fn sort_key(&self, p: &Parcel, col: u8) -> Option<u64> {
        // The sign bit flipped: the keys order as the figures do.
        Some(figure(p, col).cast_unsigned() ^ (1 << 63))
    }

    fn matches(&self, p: &Parcel, q: &Below) -> bool {
        p.depot < q.0
    }

    fn totals_len(&self) -> u8 {
        2
    }

    fn totals(&self, p: &Parcel, out: &mut [i64; MAX_TOTALS]) {
        out[0] = p.grams;
        out[1] = p.volume();
    }
}

const fn col(id: u8, title: &'static str, chars: u8) -> Col {
    Col {
        id,
        title,
        chars,
        align: if id == 0 { Align::Min } else { Align::Max },
        priority: 0,
    }
}

/// The parcel number, then nine figures: wider than the window, so the
/// table splits. The weight and the volume hold their sums.
static COLS: [Col; 10] = [
    col(0, "PARCEL", 7),
    col(1, "DEPOT", 5),
    col(2, "GRAMS", 11),
    col(3, "LENGTH", 6),
    col(4, "WIDTH", 6),
    col(5, "HEIGHT", 6),
    col(6, "CM3", 13),
    col(7, "GIRTH", 6),
    col(8, "SIDES", 6),
    col(9, "G/L", 6),
];

/// Parcel `p`'s figure in column `col`: the girth is the length and twice
/// the width and height, the sides' sum the three, and the last column
/// the grams a litre.
fn figure(p: &Parcel, col: u8) -> i64 {
    let [length, width, height] = p.sides;
    match col {
        0 => i64::from(p.number),
        1 => i64::from(p.depot),
        2 => p.grams,
        3 => length,
        4 => width,
        5 => height,
        6 => p.volume(),
        7 => length + 2 * (width + height),
        8 => length + width + height,
        _ => p.grams * 1_000 / p.volume().max(1),
    }
}

#[inline(never)]
fn cell(p: &Parcel, col: u8) -> Cell {
    if p.number == WAITING.number {
        return Cell::Empty;
    }
    let num = Num::int(figure(p, col));
    // The weight and the volume, which the totals row sums, in groups.
    let num = if matches!(col, 2 | 6) {
        num.grouped()
    } else {
        num
    };
    Cell::Num(num, Tone::Plain)
}

#[inline(never)]
fn ink(_rd: &Rd<'_, lane::Paint>, _s: &Shelf, p: &Parcel) -> RowInk {
    RowInk {
        level: if p.number == WAITING.number {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

/// The totals row: the weight's sum under the weight, the volume's under
/// the volume.
fn sums(sums: &[i128; MAX_TOTALS], col: u8) -> Cell {
    match col {
        2 => Cell::Num(Num::wide(sums[0], 0).grouped(), Tone::Plain),
        6 => Cell::Num(Num::wide(sums[1], 0).grouped(), Tone::Plain),
        _ => Cell::Empty,
    }
}

kui_core::state! {
    /// The scene's table, its slots' cells and its worker.
    pub struct Shelf {
        /// The table's state: its rows, sums and sideways offset.
        pub table: TableState,
        cells: Box<[Local<Parcel>]>,
        rows: Untracked<RowSlots<Parcel>>,
        worker: Untracked<Worker<Parcels>>,
        /// The depots the filter keeps: all of them at [`DEPOTS`].
        kept: Local<u8>,
    }
}

static FED: FedSource<Shelf, Parcel> = FedSource::new(
    |s| &s.cells[..],
    |s| FedParts {
        table: &mut s.table,
        cells: &mut s.cells,
        slots: s.rows.get_mut(),
    },
    || WAITING,
);

fn drained(s: &mut Shelf, marks: &mut Marks, slot: u32, row: &Parcel) {
    FED.drained(s, marks, slot, row);
}

fn applied(s: &mut Shelf, marks: &mut Marks, msg: &mut PubMsg) {
    FED.apply(s, marks, msg);
}

/// Keep the parcels of the first `depots` depots (all at [`DEPOTS`]).
pub fn keep(cx: &mut ActionCx<'_>, st: StateId<Shelf>, depots: u8, (): ()) {
    cx.update(st, |s, marks| {
        if s.kept.set(marks, depots) {
            let query = (depots < DEPOTS).then_some(Below(depots));
            s.worker.get_mut().set_query(query);
        }
    });
}

/// The filter keys: how many depots each keeps, and its label.
const FILTERS: [(u8, &str); 3] = [(DEPOTS, "All depots"), (4, "First four"), (1, "First")];

/// The window's view: the filter keys over the table.
#[derive(PartialEq)]
pub struct TableGallery {
    pub st: StateId<Shelf>,
}

impl Component for TableGallery {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(10.0).stretch().show(|ui| {
                ui.row().gap(6.0).show(|ui| {
                    ui.add(Label::text("Depots", TEXT).ink(Token::Muted));
                    for (key, (depots, label)) in (0_u64..).zip(FILTERS) {
                        let on = Action::new(st, depots, keep);
                        ui.add(Button::labeled(label, TEXT, on).key(key));
                    }
                });
                // The rest of the window's height.
                ui.add(
                    Table::fed(&COLS, Shelf::table(st), &FED, cell, ink)
                        .styles(FIGURES, TEXT)
                        // To try a filter with a row selected.
                        .keys(NavKeys::ARROWS | NavKeys::PAGE | NavKeys::HOME_END)
                        .totals(Totals::new("All", sums))
                        .pinned(1)
                        .flex(1),
                );
            });
        });
    }
}

/// The window's text styles, in the order of [`FIGURES`] and [`TEXT`].
fn styles() -> [TextStyle; 2] {
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    [base.numeric().single_line(), base.single_line()]
}

/// The phases' settings, room for the view, with `fonts`.
pub fn config(fonts: Arc<FontLibrary>) -> Config {
    Config {
        nodes: 1_024,
        rows: 256,
        ..Config::default()
    }
    .with_text(THEME.text_config(fonts, &styles()))
}

/// The window: [`SIZE`], resizable, on Soft Rubber.
pub fn options(fonts: Arc<FontLibrary>) -> WindowOptions {
    WindowOptions {
        title: TITLE.to_owned(),
        size: SIZE,
        resizable: true,
        config: config(fonts),
        background: THEME.layer_background(),
        ..WindowOptions::default()
    }
}

/// The window's root: Soft Rubber installed, the parcels in a row table,
/// its worker started and the table mounted over it. Returns the root and
/// the table's state.
///
/// # Panics
///
/// If the row table has no room for the parcels.
pub fn opened(lease: &mut Lease<'_>) -> (Root<TableGallery>, StateId<Shelf>) {
    let themes = THEME.install(lease);
    let room = PARCELS + 1_024;
    let table = RowTable::new(lease.changes(), Capacity::new(room, room), u32::from(POOL));
    let (inbox, out) = Inbox::new(lease.changes(), 3, Never);
    let worker = Worker::spawn(table.worker, table.tx.clone(), Parcels, out);
    let slots = table.slots;
    let st = lease.insert_state(|cx| Shelf {
        table: TableState::fed(cx, POOL, ROW_H),
        cells: (0..POOL).map(|_| cx.local(WAITING)).collect(),
        rows: Untracked::new(slots),
        worker: Untracked::new(worker),
        kept: cx.local(DEPOTS),
    });
    lease.own_row_table(table.feed, st, drained);
    lease.own_inbox(inbox, st, applied);
    let parcels: Vec<Parcel> = (0..PARCELS).map(Parcel::seeded).collect();
    let mut keys = Vec::with_capacity(parcels.len());
    table
        .tx
        .extend(&parcels, &mut keys)
        .expect("room for the parcels");
    (themes.root(TableGallery { st }), st)
}
