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
use kui_core::input::{
    Button as PointerButton, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text,
    WheelPhase,
};
use kui_core::layout::Align;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId,
    TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, KindId, QuadRec};
use kui_table::{
    Cell, Col, Cursor, Level, NavKeys, Picked, RowAction, RowInk, RowKey, Slot, Source, Table,
    TableState, Tone,
};
use kui_text::{DeclaredStyles, StyleId, TextStyle};
use kui_widgets::feel::Finish;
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
        /// The last `on_pick`'s cursor (a `Copy` cell nothing reads).
        picked: Local<Cursor>,
    }
}

fn on_pick(cx: &mut ActionCx<'_>, st: StateId<ShelfState>, (): (), picked: Picked) {
    cx.update(st, |s, marks| {
        let _ = s.picked.set(marks, picked.cursor);
    });
}

static WORDS: [&str; 3] = ["LIVE", "WAIT", "DONE"];

static ACTIONS: [RowAction; 3] = [
    RowAction::new(0, "Add")
        .width(40.0)
        .finish(Finish::Positive),
    RowAction::new(1, "Drop")
        .width(40.0)
        .finish(Finish::Negative)
        .group(1),
    RowAction::new(2, "Flat")
        .width(40.0)
        .finish(Finish::Warning)
        .group(1),
];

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
    state: StateId<ShelfState>,
    source: Source<ShelfState, ProductRow>,
    figures: StyleId,
    text: StyleId,
    actions: &'static [RowAction],
    /// Take the arrow keys and fire `on_pick`.
    keyed: bool,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let table = Table::new(&COLS, self.source, cell_fn, ink_fn)
            .words(&WORDS)
            .row_actions(self.actions)
            .styles(self.figures, self.text);
        if self.keyed {
            ui.add(
                table
                    .keys(NavKeys::ARROWS)
                    .on_pick(Action::new(self.state, (), on_pick)),
            );
        } else {
            ui.add(table);
        }
    }
}

fn setup(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
) -> (Phases, StateId<ShelfState>, FrameDelta) {
    setup_with(total_keys, slots, initial, (960, 1_100), &[])
}

fn setup_with(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    actions: &'static [RowAction],
) -> (Phases, StateId<ShelfState>, FrameDelta) {
    setup_screen(total_keys, slots, initial, viewport, actions, false)
}

fn setup_screen(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    actions: &'static [RowAction],
    keyed: bool,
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
    unrooted.set_viewport(viewport.0, viewport.1, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ShelfState {
            table: TableState::new(cx, slots, 20.0),
            rows: (0..total_keys as i64)
                .map(|i| cx.local(ProductRow::new(i)))
                .collect(),
            picked: cx.local(Cursor::default()),
        });
        lease.update(st, |s: &mut ShelfState, marks: &mut Marks| {
            s.table.set_rows(marks, initial);
        });
        (themes, st)
    };
    let source = Source::keyed(ShelfState::table(state), row_at);
    let mut phases = unrooted.root(themes.root(Screen {
        state,
        source,
        figures,
        text,
        actions,
        keyed,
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
                s.table.set_rows(marks, order.into_iter().map(Slot::row));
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

    // Repeated reorders among already-shown keys allocate 0 and repaint no
    // slot: each key keeps its slot (W6a-1), so the slots only move, and
    // Rows alone places and paints (its fills alternate by position). The
    // same slots stay live, so nothing measures. Before W6a-1 slot p showed
    // position p, and every slot was re-keyed and repainted.
    let start = Snapshot::now();
    for rot in 1..=20_u32 {
        let before = phases.visits();
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                s.table
                    .set_rows(marks, (0..48_u32).map(|i| Slot::row((i + rot) % 48)));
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
            (0, 0, 1, 0, 1)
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
            s.table.set_rows(marks, (48..96_u32).map(Slot::row));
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
                s.table.set_rows(marks, (base..base + 48).map(Slot::row));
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

/// Contract §10 item 1: with the pointer over a row that ticks, a tick repaints
/// the 50 slots and the hover node, which reads the hovered row's level (51
/// Paints, 50 segments: the hover draws what it drew); while the hovered row is
/// still, the other rows' ticks repaint their slots alone, and no hover
/// segment. Both allocate nothing.
#[test]
fn a_tick_of_the_hovered_row_repaints_the_hover_node_too() {
    let (mut phases, state, mut delta) = setup_with(
        256,
        50,
        (0..50_u32).map(|i| Slot::row(i * 5)),
        (1_120, 1_100),
        &ACTIONS,
    );
    // The pointer over slot 3 (key 15): y = head 20 + 3 * 20 + 10.
    let now = Instant::now();
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(40.0, 90.0),
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);

    let tick = |phases: &mut Phases, delta: &mut FrameDelta, n: i64, hovered: bool| {
        let before = phases.visits();
        phases.lease().update(state, |s, marks| {
            for (k, cell) in s.rows.iter_mut().enumerate() {
                if k == 15 && !hovered {
                    continue;
                }
                cell.edit_if(marks, |r| {
                    r.low = 10_000 + (k as i64) * 5 + n;
                    ((), true)
                });
            }
        });
        delta.reset();
        phases.frame(false, delta);
        let v = phases.visits().since(before);
        (v.lane(PAINT), delta.segments().len())
    };
    // Warm both paths once.
    let _ = tick(&mut phases, &mut delta, 1, true);
    let _ = tick(&mut phases, &mut delta, 2, false);

    let start = Snapshot::now();
    for n in 3..=20_i64 {
        // The hover node repaints and draws what it drew (the row stays
        // live), so it sends no new segment.
        assert_eq!(
            tick(&mut phases, &mut delta, n, true),
            (51, 50),
            "the hovered row ticks: 50 slots and the hover node paint"
        );
        assert_eq!(
            tick(&mut phases, &mut delta, n + 100, false),
            (49, 49),
            "the hovered row is still: the 49 other slots, no hover segment"
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "hovered ticks allocate 0: {counts:?}"
    );
}

#[test]
fn tick_256x50_with_row_actions_allocates_zero_and_draws_no_microkey_quads() {
    let (mut phases, state, mut delta) = setup_with(
        256,
        50,
        (0..50_u32).map(|i| Slot::row(i * 5)),
        (1_120, 1_100),
        &ACTIONS,
    );

    // Positive control: the counting allocator observes a planted allocation.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(7_u64));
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
    for tick in 1..=60_i64 {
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
        // Non-hovered ticking slots emit flat action labels only: zero quads/shadows!
        let mut total_quads = 0_usize;
        let mut total_glyphs = 0_usize;
        for seg in delta.segments() {
            for run in delta.runs_of(seg) {
                if let Some(q) = delta.run_records::<QuadRec>(run) {
                    total_quads += q.len();
                }
                if let Some(g) = delta.run_records::<GlyphRec>(run) {
                    total_glyphs += g.len();
                }
            }
        }
        assert_eq!(
            total_quads, 0,
            "non-hovered ticking rows with row_actions must draw 0 quads/shadows"
        );
        assert!(
            total_glyphs > 0,
            "ticking rows must still draw figures and action labels"
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "60 live 256x50 ticks with row actions must allocate 0: {counts:?}"
    );
}

#[test]
fn hover_and_wheel_over_rows_allocate_zero_with_positive_control() {
    let (mut phases, _state, mut delta) =
        setup_with(80, 50, (0..50_u32).map(Slot::row), (1_120, 220), &ACTIONS);

    // Warm up hover + wheel once so Hover segment & scroll scratch hold capacity.
    let t0 = Instant::now();
    let mut pending = Pending::new();
    for step in 0..3_u32 {
        let now = t0 + Duration::from_millis(u64::from(step) * 8);
        pending.push(Input::Move {
            at: Point::new(1_040.0, 30.0 + (step as f32) * 20.0),
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
    }
    pending.push(Input::Move {
        at: Point::new(1_040.0, 70.0),
        stamp: Stamp::at(t0 + Duration::from_millis(40)),
    });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, -20.0),
        phase: WheelPhase::None,
        stamp: Stamp::at(t0 + Duration::from_millis(40)),
    });
    phases.dispatch(&mut pending, t0 + Duration::from_millis(40));
    delta.reset();
    phases.frame(false, &mut delta);

    // Positive control.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(19_u64));
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert_eq!(ctrl.allocs, 1, "positive control must count 1 allocation");

    let start = Snapshot::now();
    let mut ts = t0 + Duration::from_millis(80);
    // 25 pointer moves across rows and action buttons: 0 B/M/P, 1 Hover Paint, 0 allocs.
    for i in 0..25_u32 {
        ts += Duration::from_millis(8);
        let before = phases.visits();
        let x = 995.0 + ((i % 3) as f32) * 42.0;
        let y = 30.0 + ((i % 8) as f32) * 20.0;
        pending.push(Input::Move {
            at: Point::new(x, y),
            stamp: Stamp::at(ts),
        });
        phases.dispatch(&mut pending, ts);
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
            (0, 0, 0, 0, 1),
            "hover move #{i} must run strictly 1 Hover Paint and 0 B/M/P/Props"
        );
    }
    // 10 steady wheel ticks over rows (already past offset 0): 0 B/M/P, 2 Props, 1 Hover Paint, 0 allocs.
    for i in 0..10_u32 {
        ts += Duration::from_millis(8);
        let before = phases.visits();
        pending.push(Input::Move {
            at: Point::new(1_040.0, 90.0),
            stamp: Stamp::at(ts),
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, -20.0),
            phase: WheelPhase::None,
            stamp: Stamp::at(ts),
        });
        phases.dispatch(&mut pending, ts);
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
            (0, 0, 0, 2, 1),
            "steady wheel tick #{i} over rows must run 0 B/M/P, 2 Props, 1 Hover Paint"
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "hover moves and wheel ticks over rows must allocate 0: {counts:?}"
    );
}

#[test]
fn arrow_1000_allocates_zero_with_positive_control() {
    // 64 rows in a 10-row viewport (head 20 + scroll 200) so walking arrows
    // exercises both in-view selection moves and margin-2 reveal scrolling.
    let (mut phases, state, mut delta) =
        setup_with(64, 64, (0..64_u32).map(Slot::row), (960, 220), &[]);

    // Warm up selection + reveal across the full range so scratch buffers hold capacity.
    {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            let _ = s.table.select(marks, Some(20), 0);
        });
    }
    delta.reset();
    phases.frame(false, &mut delta);
    for step in 0..40_u32 {
        let key = 20 + (step % 15);
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                let _ = s.table.select(marks, Some(key), 0);
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
    }

    // Positive control: the counting allocator observes a planted allocation.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(14_u64));
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert_eq!(ctrl.allocs, 1, "positive control must count 1 allocation");

    // 1,000 select + reveal moves staying away from offset 0 (rows 12..=38) so
    // Head stays still: strictly 0 B/M/P, 1 Paint (Selection; a slot reads no
    // look), 0 allocs.
    let mut cur = 20_u32;
    let mut dir = 1_i32;
    {
        let mut lease = phases.lease();
        lease.update(state, |s, marks| {
            let _ = s.table.select(marks, Some(cur), 0);
        });
    }
    delta.reset();
    phases.frame(false, &mut delta);

    let start = Snapshot::now();
    for _ in 0..1_000_u32 {
        if cur >= 38 {
            dir = -1;
        } else if cur <= 12 {
            dir = 1;
        }
        cur = cur.saturating_add_signed(dir);
        let before = phases.visits();
        {
            let mut lease = phases.lease();
            lease.update(state, |s, marks| {
                let _ = s.table.select(marks, Some(cur), 0);
            });
        }
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
            (0, 0, 0, 1),
            "arrow move must run 0 B/M/P and strictly 1 Paint (Selection)"
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "1,000 select + reveal arrow moves must allocate 0: {counts:?}"
    );
}

/// Press and release `key` on the focused node.
fn press_key(phases: &mut Phases, pending: &mut Pending, key: NamedKey, at: Instant) {
    for (pressed, t) in [(true, at), (false, at + Duration::from_millis(4))] {
        pending.push(Input::Key {
            key: Key::Named(key),
            code: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: Text::EMPTY,
            command: None,
            stamp: Stamp::at(t),
        });
        phases.dispatch(pending, t);
    }
}

/// Key-driven arrows on a focused table allocate nothing: 1,000
/// `ArrowDown`/`ArrowUp` presses, each with its release, walk keys 12 to 38 and
/// back on a 64-row table in a 10-row viewport, each firing an `on_pick` that
/// writes a `Copy` cell; each frame runs 0 Build/Measure/Place and one Paint,
/// the selection node's.
#[test]
fn key_driven_arrows_with_on_pick_allocate_zero_with_positive_control() {
    let (mut phases, state, mut delta) =
        setup_screen(64, 64, (0..64_u32).map(Slot::row), (960, 220), &[], true);
    let t0 = Instant::now();
    let mut pending = Pending::new();
    // Click row 5: focuses the table and selects key 5.
    let at = Point::new(100.0, 130.0);
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(t0),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0),
    });
    phases.dispatch(&mut pending, t0);
    pending.push(Input::Up {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0 + Duration::from_millis(5)),
    });
    phases.dispatch(&mut pending, t0 + Duration::from_millis(5));
    delta.reset();
    phases.frame(false, &mut delta);

    // Warm up: walk to key 38 and back to 12, so the reveal scrolls both ways.
    let mut ts = t0 + Duration::from_millis(100);
    for key in std::iter::repeat_n(NamedKey::ArrowDown, 33)
        .chain(std::iter::repeat_n(NamedKey::ArrowUp, 26))
    {
        ts += Duration::from_millis(8);
        press_key(&mut phases, &mut pending, key, ts);
        delta.reset();
        phases.frame(false, &mut delta);
    }
    let cursor = |phases: &mut Phases| {
        let lease = phases.lease();
        let shelf = lease.state(state).expect("shelf");
        (shelf.table.cursor(&lease), *shelf.picked.get(&lease))
    };
    let at_12 = Cursor {
        key: Some(12),
        band: 0,
    };
    assert_eq!(cursor(&mut phases), (at_12, at_12));

    // Positive control.
    let ctrl_start = Snapshot::now();
    let planted = black_box(Box::new(16_u64));
    let ctrl = Snapshot::now().since(ctrl_start).region(0);
    drop(planted);
    assert_eq!(ctrl.allocs, 1, "positive control must count 1 allocation");

    let mut cur = 12_u32;
    let mut dir = 1_i32;
    let start = Snapshot::now();
    for _ in 0..1_000_u32 {
        if cur >= 38 {
            dir = -1;
        } else if cur <= 12 {
            dir = 1;
        }
        cur = cur.saturating_add_signed(dir);
        let key = if dir > 0 {
            NamedKey::ArrowDown
        } else {
            NamedKey::ArrowUp
        };
        ts += Duration::from_millis(8);
        let before = phases.visits();
        press_key(&mut phases, &mut pending, key, ts);
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
            (0, 0, 0, 1),
            "a key-driven arrow must run 0 B/M/P and strictly 1 Paint (Selection)"
        );
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(
        (counts.allocs, counts.alloc_bytes),
        (0, 0),
        "1,000 key-driven arrows with on_pick must allocate 0: {counts:?}"
    );
    let want = Cursor {
        key: Some(cur),
        band: 0,
    };
    assert_eq!(cursor(&mut phases), (want, want));
}
