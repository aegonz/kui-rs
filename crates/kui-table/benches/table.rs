//! Criterion + `kui-perfcheck` benchmark for `kui-table` MT-12 (MT-D3 §3.10):
//!
//! - `table/tick_256x50`: 256 applies (`Local::edit_if` on a 128-byte quote
//!   row), 50 changed visible rows across 8 fixed numeric columns. Asserts
//!   strictly `B == 0`, `M == 0`, `P == 0`, `Props == 0`, `Paint == 50`,
//!   `segments == 50`, and exact `0` heap allocations after warm-up.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::cells::Local;
use kui_core::layout::Align;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_table::{Cell, Col, Level, RowInk, RowKey, Slot, Source, Table, TableState, Tone};
use kui_text::{DeclaredStyles, StyleId, TextStyle};
use kui_widgets::{Component, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const TOTAL_KEYS: usize = 256;
const VISIBLE_SLOTS: u16 = 50;
const ROW_H: f32 = 20.0;
const WARMUP_ITERS: u64 = 32;
const SAMPLE_ITERS: u64 = 120;

/// Realistic 128-byte desk quote row (MT-D3 §3.10).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct QuoteRow {
    bid: i64,
    ask: i64,
    last: i64,
    change: i64,
    volume: u64,
    open_interest: u64,
    iv_bps: i64,
    delta_bps: i64,
    generation: u32,
    sign: i8,
    _pad: [u8; 59],
}

const _: () = assert!(size_of::<QuoteRow>() == 128);

impl QuoteRow {
    const fn new(seed: i64) -> Self {
        Self {
            bid: 10_000 + seed * 5,
            ask: 10_010 + seed * 5,
            last: 10_005 + seed * 5,
            change: (seed % 40) - 20,
            volume: 1_000 + seed.unsigned_abs() * 17,
            open_interest: 5_000 + seed.unsigned_abs() * 31,
            iv_bps: 2_450 + (seed % 300),
            delta_bps: 5_000 - (seed % 400) * 5,
            generation: 1,
            sign: if seed % 2 == 0 { 1 } else { -1 },
            _pad: [0; 59],
        }
    }
}

kui_core::state! {
    struct DeskState {
        table: TableState,
        rows: Box<[Local<QuoteRow>]>,
        link_live: Local<bool>,
    }
}

static COLS: [Col; 8] = [
    Col {
        id: 0,
        title: "BID",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "ASK",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 2,
        title: "LAST",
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
        title: "VOL",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 5,
        title: "OI",
        chars: 7,
        align: Align::Max,
        priority: 2,
    },
    Col {
        id: 6,
        title: "IV",
        chars: 7,
        align: Align::Max,
        priority: 3,
    },
    Col {
        id: 7,
        title: "DELTA",
        chars: 7,
        align: Align::Max,
        priority: 3,
    },
];

#[inline(never)]
fn row_at(state: &DeskState, key: RowKey) -> &Local<QuoteRow> {
    let idx = (key as usize).min(state.rows.len() - 1);
    &state.rows[idx]
}

#[inline(never)]
fn cell_fn(row: &QuoteRow, col: u8) -> Cell {
    let chg_tone = if row.sign >= 0 {
        Tone::Positive
    } else {
        Tone::Negative
    };
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.bid, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.ask, 2)), Tone::Plain),
        2 => Cell::Num(Num::scaled(Fixed::new(row.last, 2)), Tone::Muted),
        3 => Cell::Num(Num::scaled(Fixed::new(row.change, 2)).with_sign(), chg_tone),
        4 => Cell::Num(Num::uint(row.volume), Tone::Plain),
        5 => Cell::Num(Num::uint(row.open_interest), Tone::Plain),
        6 => Cell::Num(
            Num::scaled(Fixed::new(row.iv_bps, 2)).with_percent(),
            Tone::Plain,
        ),
        7 => Cell::Num(Num::scaled(Fixed::new(row.delta_bps, 4)), Tone::Plain),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn ink_fn(rd: &Rd<'_, lane::Paint>, state: &DeskState, _row: &QuoteRow) -> RowInk {
    let level = if *rd.local(&state.link_live) {
        Level::Live
    } else {
        Level::Stale
    };
    RowInk {
        level,
        alert_until: None,
    }
}

#[derive(PartialEq)]
struct BenchScreen {
    source: Source<DeskState, QuoteRow>,
    figures: StyleId,
    text: StyleId,
}

impl Component for BenchScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Table::new(&COLS, self.source, cell_fn, ink_fn).styles(self.figures, self.text));
    }
}

struct TickBench {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<DeskState>,
    tick: i64,
}

impl TickBench {
    fn new() -> Self {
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
            let themes = kui_theme_rubber::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| DeskState {
                table: TableState::new(cx, VISIBLE_SLOTS, ROW_H),
                rows: (0..TOTAL_KEYS as i64)
                    .map(|i| cx.local(QuoteRow::new(i)))
                    .collect(),
                link_live: cx.local(true),
            });
            lease.update(st, |s: &mut DeskState, marks: &mut Marks| {
                // Mount 50 visible slots spread across the 256 keys (0, 5, 10, ..., 245).
                let slots = (0..u32::from(VISIBLE_SLOTS)).map(|i| Slot::row(i * 5));
                s.table.set_rows(marks, slots, TOTAL_KEYS as u32);
            });
            (themes, st)
        };

        let source = Source::new(DeskState::table(state), row_at);
        let mut phases = unrooted.root(themes.root(BenchScreen {
            source,
            figures,
            text,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        phases.frame(true, &mut delta);

        // Wait for `figures`' NumericFace table to land before timing (MT-D3 §3.10).
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let landed = {
                let engine = phases.text_mut().expect("text engine installed");
                engine.drain_numeric();
                engine.numeric(figures).is_some()
            };
            if landed {
                break;
            }
            assert!(Instant::now() < deadline, "NumericFace table did not land");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Settle the waiter repaint once the numeric table has landed.
        delta.reset();
        phases.frame(false, &mut delta);

        Self {
            phases,
            delta,
            state,
            tick: 1,
        }
    }

    #[inline]
    fn step(&mut self) -> u64 {
        let tick = self.tick;
        self.tick = tick.wrapping_add(1);
        let before = self.phases.visits();

        // 256 applies via `edit_if` on 128-byte rows (50 shown, 206 unshown).
        {
            let mut lease = self.phases.lease();
            lease.update(self.state, |s, marks| {
                for (k, cell) in s.rows.iter_mut().enumerate() {
                    let delta = ((tick + k as i64) & 3) + 1;
                    cell.edit_if(marks, |r| {
                        r.bid = 10_000 + (k as i64) * 5 + delta;
                        r.ask = r.bid + 10;
                        r.last = r.bid + 5;
                        r.change = (delta - 2) * 10;
                        r.volume = r.volume.wrapping_add(1);
                        r.sign = if (tick + k as i64) & 1 == 0 { 1 } else { -1 };
                        ((), true)
                    });
                }
            });
        }

        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
        let v = self.phases.visits().since(before);
        assert_eq!(v.lane(BUILD), 0, "tick must run 0 Build");
        assert_eq!(v.lane(MEASURE), 0, "tick must run 0 Measure");
        assert_eq!(v.lane(PLACE), 0, "tick must run 0 Place");
        assert_eq!(v.lane(PROPS), 0, "tick must run 0 Props");
        assert_eq!(
            v.lane(PAINT),
            u64::from(VISIBLE_SLOTS),
            "tick must repaint exactly the 50 visible slots"
        );
        assert_eq!(
            self.delta.segments().len(),
            usize::from(VISIBLE_SLOTS),
            "tick must emit exactly 50 painted slot segments"
        );
        v.lane(PAINT)
    }

    fn sample_allocs(&mut self) -> AllocTotals {
        for _ in 0..WARMUP_ITERS {
            black_box(self.step());
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE_ITERS {
            black_box(self.step());
        }
        let counts = Snapshot::now().since(start).region(0);
        AllocTotals {
            iters: SAMPLE_ITERS,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

fn table_benches(c: &mut Criterion) {
    let mut group = c.benchmark_group("table");
    let mut bench: Option<TickBench> = None;
    group.bench_function("tick_256x50", move |b| {
        let fx = bench.get_or_insert_with(|| {
            let mut fx = TickBench::new();
            let totals = fx.sample_allocs();
            assert_eq!(
                totals.allocs, 0,
                "table/tick_256x50 must allocate 0: {totals:?}"
            );
            eprintln!(
                "{}",
                kui_perf_schema::format_alloc_totals_line("table/tick_256x50", &totals)
            );
            fx
        });
        b.iter(|| black_box(fx.step()));
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = table_benches
);
criterion_main!(benches);
