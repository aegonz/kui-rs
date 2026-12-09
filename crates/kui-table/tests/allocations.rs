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
//! 4. `level_flips_and_a_first_overflow_mark_allocate_zero`: after one warm
//!    tick and the first stale flip (whose new reader edges on the leading
//!    mark's recipe are recorded and bounded), every shown row turning blank
//!    (dashes), live and stale again, and a figure's first overflow mark,
//!    allocate `0`.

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
use kui_records::{DeltaCapacity, FrameDelta, KindId};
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
    rate: i64,
    ratio: i64,
    word: u8,
    /// The row's level for [`ink_fn`]: 0 live, 1 stale, 2 blank.
    level: u8,
    _pad: [u8; 62],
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
            rate: 2_200 + seed,
            ratio: 4_500 - seed * 10,
            word: (seed.unsigned_abs() % 3) as u8,
            level: 0,
            _pad: [0; 62],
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
            Num::scaled(Fixed::new(row.rate, 2)).with_percent(),
            Tone::Plain,
        ),
        7 => Cell::Word(row.word, Tone::Warning),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn ink_fn(_rd: &Rd<'_, lane::Paint>, _state: &ShelfState, row: &ProductRow) -> RowInk {
    let level = match row.level {
        0 => Level::Live,
        1 => Level::Stale,
        _ => Level::Blank,
    };
    RowInk {
        level,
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

/// The glyph and quad records a frame wrote, over every segment.
fn drawn(delta: &FrameDelta) -> (u32, u32) {
    let mut glyphs = 0;
    let mut quads = 0;
    for write in delta.segments() {
        for run in delta.runs_of(write) {
            match run.kind {
                KindId::Glyph => glyphs += run.count,
                KindId::Quad => quads += run.count,
                _ => {}
            }
        }
    }
    (glyphs, quads)
}

#[test]
fn level_flips_and_a_first_overflow_mark_allocate_zero() {
    let (mut phases, state, mut delta) = setup(64, 16, (0..16_u32).map(Slot::row));
    let set_level = |phases: &mut Phases, level: u8| {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            for cell in &mut s.rows {
                cell.edit_if(marks, |r| {
                    let changed = r.level != level;
                    r.level = level;
                    ((), changed)
                });
            }
        });
    };

    // Warm one tick, so a tick's own first-time costs are out of the count:
    // the flips below draw what a tick never does.
    {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            for cell in &mut s.rows {
                cell.edit_if(marks, |r| {
                    r.low += 1;
                    ((), true)
                });
            }
        });
    }
    delta.reset();
    phases.frame(false, &mut delta);
    let live = drawn(&delta);

    // Positive control: the counting allocator observes a planted allocation.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(7_u32));
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert_eq!(ctrl.allocs, 1, "positive control must count 1 allocation");

    let mut seen = [(0_u32, 0_u32); 3];
    let mut flip = |phases: &mut Phases, delta: &mut FrameDelta, level: u8| {
        let before = phases.visits();
        set_level(phases, level);
        delta.reset();
        phases.frame(false, delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
            (0, 0, 0, 16),
            "a level flip repaints the 16 shown slots only"
        );
        seen[usize::from(level)] = drawn(delta);
    };

    // The first stale flip: each slot's first read of the leading mark's
    // recipe cell is a new reader edge, so the edge store grows once, as a
    // first re-centre's does (test 3). Read: 5 allocations, 1,152 bytes.
    // Bounded well under one allocation a slot, so a cost that grows with
    // the slots fails.
    let cold_start = Snapshot::now();
    flip(&mut phases, &mut delta, 1);
    let cold = Snapshot::now().since(cold_start).region(0);
    eprintln!(
        "first stale flip of 16 slots: allocs={}, alloc_bytes={}",
        cold.allocs, cold.alloc_bytes
    );
    assert!(
        cold.allocs <= 8 && cold.alloc_bytes <= 4_096,
        "the first stale flip grows the edge store once, not per slot: {cold:?}"
    );

    let start = Snapshot::now();
    for level in [2_u8, 0, 2, 1, 0] {
        flip(&mut phases, &mut delta, level);
    }

    // Row 3's units at seven digits (its column's width), then past it: the
    // overflow mark, first time. Each frame repaints row 3's slot alone.
    let set_units = |phases: &mut Phases, delta: &mut FrameDelta, units: u64| {
        let before = phases.visits();
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                s.rows[3].edit_if(marks, |r| {
                    r.units = units;
                    ((), true)
                });
            });
        }
        delta.reset();
        phases.frame(false, delta);
        assert_eq!(phases.visits().since(before).lane(PAINT), 1);
        drawn(delta)
    };
    let fits = set_units(&mut phases, &mut delta, 1_234_567);
    let overflow = set_units(&mut phases, &mut delta, 123_456_789_012);
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "warm level flips, a first blank flip and a first overflow mark must allocate 0: \
         {counts:?}"
    );

    // The paths ran: stale rows draw their leading mark (more quads than
    // live), blank rows draw dashes (fewer glyphs than live), the live
    // frames match, and the overflowing figure draws its mark.
    let [live_again, stale_rows, blank] = seen;
    assert_eq!(live_again, live, "live frames draw the same records");
    assert!(
        stale_rows.1 > live.1,
        "stale rows draw their mark: {stale_rows:?} vs {live:?}"
    );
    assert!(
        blank.0 < live.0,
        "blank rows draw dashes: {blank:?} vs {live:?}"
    );
    assert_eq!(
        overflow.0 + 3,
        fits.0,
        "the overflowing figure draws its 4-character mark where 7 digits fit: \
         {overflow:?} vs {fits:?}"
    );
}
