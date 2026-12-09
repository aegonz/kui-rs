//! The table's tick: the timing check's `table/` frames (kui-render-bench's
//! `ab`) and the perfcheck row `table/tick_256x50`, one definition for both.
//! Not API.
//!
//! [`TickLoad`] mounts a 50-slot table over 256 keyed 128-byte product rows
//! in 8 fixed numeric columns (MT-D3 §3.10). Each [`TickLoad::step`] applies
//! 256 `Local::edit_if` writes that each change their row, then runs the
//! frame: Paint re-runs on exactly the 50 shown slots and nothing else runs.
//! Each step asserts that (0 Build, Measure, Place and Props visits, 50
//! Paint visits, 50 segments written, at least `MIN_GLYPHS` glyphs drawn),
//! so a step that did less stops the run instead of reading as faster. Each
//! step adds one to every row's `units`, so the figures drawn are not the
//! same from step to step: a run's glyph count only rises.
//!
//! The caller brings the theme and the fonts, so the table reaches no theme
//! crate and no test font of its own (kui-core's dependency gate).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::layout::Align;
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    BUILD, Config, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta, KindId};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{Component, Theme, Ui};

use crate::{Cell, Col, Level, RowInk, RowKey, Slot, Source, Table, TableState, Tone};

/// The keys the table names.
const TOTAL_KEYS: usize = 256;
/// The slots it mounts, each shown.
const VISIBLE_SLOTS: u16 = 50;
/// A row's height in logical points.
const ROW_H: f32 = 20.0;
/// The fewest glyphs a tick's frame draws: the digits, signs, points and
/// percent marks of its 50 slots' 400 figures, read from a run (2,154 and
/// 2,155 on alternate ticks). A slot that drew fewer cells, an overflow mark
/// or dashes in place of figures draws fewer. The `units` column grows by
/// one a tick, so the count only rises over a long run, until that column
/// passes seven digits (about ten million ticks).
const MIN_GLYPHS: u32 = 2_154;

/// A 128-byte product row (MT-D3 §3.10).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct ProductRow {
    low: i64,
    high: i64,
    mid: i64,
    change: i64,
    units: u64,
    on_hand: u64,
    rate_bps: i64,
    ratio_bps: i64,
    generation: u32,
    sign: i8,
    _pad: [u8; 59],
}

const _: () = assert!(size_of::<ProductRow>() == 128);

impl ProductRow {
    const fn new(seed: i64) -> Self {
        Self {
            low: 10_000 + seed * 5,
            high: 10_010 + seed * 5,
            mid: 10_005 + seed * 5,
            change: (seed % 40) - 20,
            units: 1_000 + seed.unsigned_abs() * 17,
            on_hand: 5_000 + seed.unsigned_abs() * 31,
            rate_bps: 2_450 + (seed % 300),
            ratio_bps: 5_000 - (seed % 400) * 5,
            generation: 1,
            sign: if seed % 2 == 0 { 1 } else { -1 },
            _pad: [0; 59],
        }
    }
}

kui_core::state! {
    struct ShelfState {
        table: TableState,
        rows: Box<[Local<ProductRow>]>,
        link_live: Local<bool>,
    }
}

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
        title: "RATIO",
        chars: 7,
        align: Align::Max,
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
    let chg_tone = if row.sign >= 0 {
        Tone::Positive
    } else {
        Tone::Negative
    };
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Plain),
        2 => Cell::Num(Num::scaled(Fixed::new(row.mid, 2)), Tone::Muted),
        3 => Cell::Num(Num::scaled(Fixed::new(row.change, 2)).with_sign(), chg_tone),
        4 => Cell::Num(Num::uint(row.units), Tone::Plain),
        5 => Cell::Num(Num::uint(row.on_hand), Tone::Plain),
        6 => Cell::Num(
            Num::scaled(Fixed::new(row.rate_bps, 2)).with_percent(),
            Tone::Plain,
        ),
        7 => Cell::Num(Num::scaled(Fixed::new(row.ratio_bps, 4)), Tone::Plain),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn ink_fn(rd: &Rd<'_, lane::Paint>, state: &ShelfState, _row: &ProductRow) -> RowInk {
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
struct TickScreen {
    source: Source<ShelfState, ProductRow>,
    figures: StyleId,
    text: StyleId,
}

impl Component for TickScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Table::new(&COLS, self.source, cell_fn, ink_fn).styles(self.figures, self.text));
    }
}

/// The table's tick, mounted and settled (see the module doc).
pub struct TickLoad {
    phases: Phases,
    delta: FrameDelta,
    state: StateId<ShelfState>,
    tick: i64,
}

impl TickLoad {
    /// Mount the table under `theme` with `fonts`, run its first frame, and
    /// wait (up to 10 s) for its figures' numeric table to land, so no step
    /// measures that wait.
    ///
    /// # Panics
    ///
    /// If the numeric table does not land within 10 s.
    #[must_use]
    pub fn new(theme: &Theme, fonts: Arc<FontLibrary>) -> Self {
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
            let themes = theme.install(&mut lease);
            let st = lease.insert_state(|cx| ShelfState {
                table: TableState::new(cx, VISIBLE_SLOTS, ROW_H),
                rows: (0..TOTAL_KEYS as i64)
                    .map(|i| cx.local(ProductRow::new(i)))
                    .collect(),
                link_live: cx.local(true),
            });
            lease.update(st, |s: &mut ShelfState, marks: &mut Marks| {
                // 50 shown slots spread across the 256 keys (0, 5, 10, ..., 245).
                let slots = (0..u32::from(VISIBLE_SLOTS)).map(|i| Slot::row(i * 5));
                s.table.set_rows(marks, slots, TOTAL_KEYS as u32);
            });
            (themes, st)
        };

        let source = Source::new(ShelfState::table(state), row_at);
        let mut phases = unrooted.root(themes.root(TickScreen {
            source,
            figures,
            text,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        phases.frame(true, &mut delta);

        // Wait for `figures`' numeric table to land before any step
        // (MT-D3 §3.10).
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
            assert!(Instant::now() < deadline, "the numeric table did not land");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Settle the waiter's repaint once the numeric table has landed.
        delta.reset();
        phases.frame(false, &mut delta);

        Self {
            phases,
            delta,
            state,
            tick: 1,
        }
    }

    /// One tick: [`Self::apply`], then [`Self::frame`]. Returns the frame's
    /// Paint visits (50).
    ///
    /// # Panics
    ///
    /// As [`Self::frame`].
    #[inline]
    pub fn step(&mut self) -> u64 {
        self.apply();
        self.frame()
    }

    /// The tick's applies: 256 `edit_if` writes (50 shown rows, 206 not
    /// shown), each changing its row. Counted apart from the frame when the
    /// tick's cost is split.
    #[inline]
    pub fn apply(&mut self) {
        let tick = self.tick;
        self.tick = tick.wrapping_add(1);
        let mut lease = self.phases.lease();
        lease.update(self.state, |s, marks| {
            for (k, cell) in s.rows.iter_mut().enumerate() {
                let delta = ((tick + k as i64) & 3) + 1;
                cell.edit_if(marks, |r| {
                    r.low = 10_000 + (k as i64) * 5 + delta;
                    r.high = r.low + 10;
                    r.mid = r.low + 5;
                    r.change = (delta - 2) * 10;
                    r.units = r.units.wrapping_add(1);
                    r.sign = if (tick + k as i64) & 1 == 0 { 1 } else { -1 };
                    ((), true)
                });
            }
        });
    }

    /// The tick's frame, after [`Self::apply`]. Returns its Paint visits
    /// (50).
    ///
    /// # Panics
    ///
    /// If the frame ran any Build, Measure, Place or Props visit, did not
    /// repaint exactly the 50 shown slots into 50 segments, or drew fewer
    /// than `MIN_GLYPHS` glyphs.
    #[inline]
    pub fn frame(&mut self) -> u64 {
        let before = self.phases.visits();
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
        let glyphs: u32 = (self.delta.segments().iter())
            .flat_map(|write| self.delta.runs_of(write))
            .filter(|run| run.kind == KindId::Glyph)
            .map(|run| run.count)
            .sum();
        assert!(
            glyphs >= MIN_GLYPHS,
            "tick must draw every shown figure: {glyphs} glyphs, at least {MIN_GLYPHS}"
        );
        v.lane(PAINT)
    }
}
