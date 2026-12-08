//! Exact allocation proofs for `kui-table` MT-12 (MT-D3 §6 tests 1, 9, 9b):
//!
//! 1. `tick_256x50_allocates_zero_with_positive_control`: 100 live ticks of
//!    256 dirty keys (50 visible slots) allocate `0` bytes; positive control
//!    counts a planted allocation.
//! 2. `warm_reorder_allocates_zero_with_positive_control`: reordering 48
//!    already-shown keys via `set_rows` after one warm-up allocates `0`;
//!    positive control counts a planted allocation.
//! 3. `first_time_48_key_recentre_records_edge_arena_growth_and_reuses_capacity`:
//!    re-centring 48 slots onto 48 keys that never had a reader records its
//!    amortised edge-arena allocations, and subsequent switches between both
//!    key sets allocate `0`.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::layout::Align;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_table::{Cell, Col, Level, RowInk, RowKey, Slot, Source, Table, TableState, Tone};
use kui_text::{DeclaredStyles, StyleId, TextStyle};
use kui_widgets::{Component, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProductRow {
    low: i64,
    high: i64,
    mid: i64,
    change: i64,
    units: u64,
    on_hand: u64,
    iv: i64,
    delta: i64,
    word: u8,
    _pad: [u8; 63],
}

const _: () = assert!(size_of::<ProductRow>() == 128);

impl ProductRow {
    const fn new(seed: i64) -> Self {
        Self {
            low: 10_000 + seed * 5,
            high: 10_010 + seed * 5,
            mid: 10_005 + seed * 5,
            change: seed % 50,
            units: 500 + seed.unsigned_abs() * 3,
            on_hand: 2_000 + seed.unsigned_abs() * 7,
            iv: 2_200 + seed,
            delta: 4_500 - seed * 10,
            word: (seed.unsigned_abs() % 3) as u8,
            _pad: [0; 63],
        }
    }
}

kui_core::state! {
    struct ShelfState {
        table: TableState,
        rows: Box<[Local<ProductRow>]>,
    }
}

static WORDS: [&str; 3] = ["LIVE", "WAIT", "DONE"];

static COLS: [Col; 8] = [
    Col {
        id: 0,
        title: "LOW",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "TOP",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 2,
        title: "MEAN",
        chars: 8,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 3,
        title: "CHG",
        chars: 7,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 4,
        title: "NUM",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 5,
        title: "OH",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 6,
        title: "RT",
        chars: 7,
        align: Align::Max,
        priority: 3,
    },
    Col {
        id: 7,
        title: "STAT",
        chars: 6,
        align: Align::Min,
        priority: 3,
    },
];

#[inline(never)]
fn row_at(state: &ShelfState, key: RowKey) -> &Local<ProductRow> {
    let idx = (key as usize).min(state.rows.len() - 1);
    &state.rows[idx]
}

#[inline(never)]
fn cell_fn(row: &ProductRow, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Plain),
        2 => Cell::Num(Num::scaled(Fixed::new(row.mid, 2)), Tone::Muted),
        3 => Cell::Num(
            Num::scaled(Fixed::new(row.change, 2)).with_sign(),
            Tone::Positive,
        ),
        4 => Cell::Num(Num::uint(row.units), Tone::Plain),
        5 => Cell::Num(Num::uint(row.on_hand), Tone::Plain),
        6 => Cell::Num(
            Num::scaled(Fixed::new(row.iv, 2)).with_percent(),
            Tone::Plain,
        ),
        7 => Cell::Word(row.word, Tone::Warning),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn ink_fn(_rd: &Rd<'_, lane::Paint>, _state: &ShelfState, _row: &ProductRow) -> RowInk {
    RowInk {
        level: Level::Live,
        alert_until: None,
    }
}

#[derive(PartialEq)]
struct Screen {
    source: Source<ShelfState, ProductRow>,
    figures: StyleId,
    text: StyleId,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            Table::new(&COLS, self.source, cell_fn, ink_fn)
                .words(&WORDS)
                .styles(self.figures, self.text),
        );
    }
}

fn setup(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
) -> (Phases, StateId<ShelfState>, FrameDelta) {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line());

    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(fonts, declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(960, 1_100, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ShelfState {
            table: TableState::new(cx, slots, 20.0),
            rows: (0..total_keys as i64)
                .map(|i| cx.local(ProductRow::new(i)))
                .collect(),
        });
        lease.update(st, |s: &mut ShelfState, marks: &mut Marks| {
            s.table.set_rows(marks, initial, total_keys as u32);
        });
        (themes, st)
    };
    let source = Source::new(ShelfState::table(state), row_at);
    let mut phases = unrooted.root(themes.root(Screen {
        source,
        figures,
        text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let landed = {
            let engine = phases.text_mut().expect("text engine");
            engine.drain_numeric();
            engine.numeric(figures).is_some()
        };
        if landed {
            break;
        }
        assert!(Instant::now() < deadline, "NumericFace did not land");
        std::thread::sleep(Duration::from_millis(1));
    }
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, state, delta)
}

#[test]
fn tick_256x50_allocates_zero_with_positive_control() {
    let (mut phases, state, mut delta) = setup(256, 50, (0..50_u32).map(|i| Slot::row(i * 5)));

    // Positive control: the counting allocator observes a planted allocation.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(42_u64));
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert_eq!(ctrl.allocs, 1, "positive control must count 1 allocation");

    // Warm up one tick so delta scratch has peak capacity.
    {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            for (k, cell) in s.rows.iter_mut().enumerate() {
                cell.edit_if(marks, |r| {
                    r.low += 1 + (k as i64 & 1);
                    ((), true)
                });
            }
        });
    }
    delta.reset();
    phases.frame(false, &mut delta);

    let start = Snapshot::now();
    for tick in 1..=100_i64 {
        let before = phases.visits();
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                for (k, cell) in s.rows.iter_mut().enumerate() {
                    cell.edit_if(marks, |r| {
                        r.low = 10_000 + (k as i64) * 5 + tick;
                        r.high = r.low + 10;
                        r.mid = r.low + 5;
                        r.change = (tick % 19) - 9;
                        r.units = r.units.wrapping_add(1);
                        r.word = ((tick as usize + k) % WORDS.len()) as u8;
                        ((), true)
                    });
                }
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (
                v.lane(BUILD),
                v.lane(MEASURE),
                v.lane(PLACE),
                v.lane(PROPS),
                v.lane(PAINT)
            ),
            (0, 0, 0, 0, 50)
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "100 live 256x50 ticks must allocate 0: {counts:?}"
    );
}

#[test]
fn warm_reorder_allocates_zero_with_positive_control() {
    let (mut phases, state, mut delta) = setup(96, 48, (0..48_u32).map(Slot::row));

    // Warm up one reorder so edge-arena spans for keys 0..48 are allocated,
    // then return to canonical order (0..48) so every subsequent cyclic shift
    // moves all 48 slots with zero fixed points.
    for order in [
        (0..48_u32).rev().collect::<Vec<_>>(),
        (0..48_u32).collect::<Vec<_>>(),
    ] {
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                s.table
                    .set_rows(marks, order.into_iter().map(Slot::row), 96);
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
    }

    // Positive control.
    let ctrl_start = Snapshot::now();
    let planted = black_box(vec![1_u32, 2, 3, 4]);
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert!(ctrl.allocs >= 1, "positive control must see planted Vec");

    // Repeated reorders among already-shown keys must allocate 0 and run 0 B/M/P.
    let start = Snapshot::now();
    for rot in 1..=20_u32 {
        let before = phases.visits();
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                s.table
                    .set_rows(marks, (0..48_u32).map(|i| Slot::row((i + rot) % 48)), 96);
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (
                v.lane(BUILD),
                v.lane(MEASURE),
                v.lane(PLACE),
                v.lane(PROPS),
                v.lane(PAINT)
            ),
            (0, 0, 0, 0, 48)
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "warm reorders among already-shown keys must allocate 0: {counts:?}"
    );
}

#[test]
fn first_time_48_key_recentre_records_edge_arena_growth_and_reuses_capacity() {
    let (mut phases, state, mut delta) = setup(128, 48, (0..48_u32).map(Slot::row));

    // MT-12 test 9b: first re-centre onto 48 keys (48..96) that never had a
    // reader; record amortised edge-arena growth (accepted per MT-D3 §3.3).
    let cold_start = Snapshot::now();
    {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            s.table.set_rows(marks, (48..96_u32).map(Slot::row), 128);
        });
    }
    delta.reset();
    phases.frame(false, &mut delta);
    let cold = Snapshot::now().since(cold_start).region(0);
    eprintln!(
        "MT-12 test 9b cold 48-key recentre: allocs={}, alloc_bytes={}",
        cold.allocs, cold.alloc_bytes
    );

    // Once both 0..48 and 48..96 have had readers, switching back and forth
    // reuses edge-arena capacity with strictly 0 allocations.
    let warm_start = Snapshot::now();
    for iter in 0..10_u32 {
        let base = if iter % 2 == 0 { 0 } else { 48 };
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                s.table
                    .set_rows(marks, (base..base + 48).map(Slot::row), 128);
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
    }
    let warm = Snapshot::now().since(warm_start).region(0);
    assert_eq!(
        (warm.allocs, warm.alloc_bytes),
        (0, 0),
        "re-centring between warmed key sets must allocate 0: {warm:?}"
    );
}
