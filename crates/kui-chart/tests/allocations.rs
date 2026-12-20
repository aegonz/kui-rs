//! The chart's per-frame and per-update work allocates nothing: value and
//! date ticks, their labels, `Cats` and `Slices` writes, series pushes and
//! their windows' writes within the capacity reserved for them. The
//! controls grow past it and allocate.
//!
//! In a window: a value change inside the ticks, a live resize drag, and a
//! scheme switch allocate nothing once warm (charts design 1.14 §5.2), and
//! cutting money labels into parts in three locales allocates nothing.

use std::sync::Arc;

use kui_chart::ab::{ChartLoad, DRAG, Shape, TicksMoney};
use kui_chart::labels::{self, Unit};
use kui_chart::locale::{CivilDate, Currency, Fixed, Locale, Weekday};
use kui_chart::series::{Base, DrawSpec, Window};
use kui_chart::ticks::{LevelWidths, dates, nice, target_for};
use kui_chart::{CatLabel, Cats, Month, Series, Slices};
use kui_core::phase::{MEASURE, PAINT};
use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::fixture;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The allocations `f` makes on this thread.
fn allocs(f: impl FnOnce()) -> u64 {
    let start = Snapshot::now();
    f();
    Snapshot::now().since(start).allocs()
}

const WIDTHS: LevelWidths = LevelWidths {
    month_day: 45.0,
    medium: 90.0,
    year_month: 60.0,
    year: 32.0,
};

#[test]
fn ticks_labels_and_writes_allocate_nothing() {
    assert!(
        allocs(|| drop(std::hint::black_box(Box::new(1_u64)))) > 0,
        "control: the allocator counts"
    );
    let us = Locale::from_raw(&fixture("en_US").raw).0;
    let usd = Currency::code(*b"USD");
    let cats: Vec<CatLabel> = (1..=12)
        .map(|m| CatLabel::Month(Month::new(2026, m).unwrap()))
        .collect();
    let stacks = [CatLabel::text("North"), CatLabel::text("South")];
    let minor: Vec<i64> = (0..24).map(|i| i * 1_234).collect();
    let names = [CatLabel::text("East"), CatLabel::text("West")];
    let mut by_month = Cats::with_capacity(12, 2);
    let mut split = Slices::with_capacity(2);

    let n = allocs(|| {
        for lo in [-50_000, 0, 7] {
            let t = nice(
                Fixed::new(lo, 2),
                Fixed::new(123_456, 2),
                target_for(300.0),
                true,
            );
            for unit in [Unit::Number, Unit::Money(usd), Unit::Percent, Unit::Compact] {
                for v in t.iter() {
                    std::hint::black_box(labels::value(v, &t, unit, &us));
                }
            }
        }
        let from = CivilDate::new(2025, 12, 1).unwrap();
        for days in [30, 400, 4_000] {
            let to = CivilDate::from_days(from.days() + days).unwrap();
            let t = dates(from, to, 1_000.0 / days as f64, &WIDTHS, Weekday::Sunday);
            for i in 0..usize::from(t.count) {
                std::hint::black_box(labels::date_tick(&t, i, &us));
            }
        }
        for label in cats.iter().chain(&names) {
            std::hint::black_box(labels::cat(label, &us));
        }
        assert!(by_month.set_from(&cats, &stacks, &minor, 2));
        assert!(!by_month.set_from(&cats, &stacks, &minor, 2));
        assert!(by_month.set_one(3, 1, 7));
        std::hint::black_box(by_month.extent(true));
        assert!(split.set_from(&names, &[4_000, 1_500], 2));
        assert!(split.set_one(1, 1_600));
        std::hint::black_box(split.total());
    });
    assert_eq!(n, 0, "ticks, labels and writes within capacity");

    let grown = allocs(|| {
        let more: Vec<CatLabel> = (0..3).map(|i| CatLabel::text(["A", "B", "C"][i])).collect();
        std::hint::black_box(split.set_from(&more, &[1, 2, 3], 2));
    });
    assert!(
        grown > 1,
        "control: past capacity, the data grows ({grown})"
    );
}

fn fonts() -> Arc<kui_text::FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

#[test]
fn money_labels_cut_into_parts_allocate_nothing() {
    let mut load = TicksMoney::new();
    load.step();
    let n = allocs(|| {
        for _ in 0..200 {
            std::hint::black_box(load.step());
        }
    });
    assert_eq!(n, 0, "ticks, labels and parts in three locales");
}

#[test]
fn a_value_change_and_a_resize_drag_allocate_nothing_once_warm() {
    let theme = &kui_theme_rubber::THEME;
    let mut load = ChartLoad::new(theme, fonts(), Shape::bars(12, 8), None);
    for _ in 0..4 {
        load.data_step();
    }
    let n = allocs(|| {
        for _ in 0..50 {
            load.data_step();
        }
    });
    assert_eq!(n, 0, "a value change inside the ticks");

    // One whole drag out and back warms every width's labels; the next
    // allocates nothing.
    let frames = 2 * DRAG.0 / DRAG.1;
    for _ in 0..frames {
        load.resize_step();
    }
    let n = allocs(|| {
        for _ in 0..frames {
            load.resize_step();
        }
    });
    assert_eq!(n, 0, "a live resize drag, once warm");

    let mut big = ChartLoad::new(theme, fonts(), Shape::bars(125, 8), None);
    big.data_step();
    big.data_step();
    let n = allocs(|| {
        for _ in 0..20 {
            big.data_step();
        }
    });
    assert_eq!(n, 0, "a value change on 1,000 bars");
}

/// A chart named over another cell remounts its frame: one mount's
/// allocations, a bounded few, the same every time (no growth with the
/// number of rebinds).
#[test]
fn a_rebind_costs_one_mount() {
    let theme = &kui_theme_rubber::THEME;
    let mut load = ChartLoad::new(theme, fonts(), Shape::board(2), None);
    // Warm both ways once: the node table's and the shape cache's first use.
    for cell in [1, 0, 1, 0] {
        load.pick(cell);
        load.frame();
    }
    let mut counts = Vec::new();
    for cell in [1, 0, 1, 0, 1, 0] {
        let n = allocs(|| {
            load.pick(cell);
            load.frame();
        });
        counts.push(n);
    }
    eprintln!("a_rebind_costs_one_mount: allocations a rebind {counts:?}");
    assert!(counts.iter().all(|&n| n == counts[0]), "{counts:?}");
    // One today: the state's boxed lens. The node table and the memo
    // slots reuse what the warm-up freed.
    assert!(
        counts[0] <= 4,
        "a rebind allocates a mount's few: {counts:?}"
    );
}

/// A year of daily bars: a value change allocates nothing once warm (the
/// category axis does not run; its memo compares the labels it can show).
#[test]
fn a_year_of_days_value_change_allocates_nothing() {
    let mut load = year_of_days();
    load.data_step();
    load.data_step();
    let n = allocs(|| {
        for _ in 0..20 {
            load.data_step();
        }
    });
    assert_eq!(n, 0, "a value change on a year of days");
}

/// A chart of a year of days, one bar a day.
fn year_of_days() -> ChartLoad {
    let theme = &kui_theme_rubber::THEME;
    let data = kui_chart::ab::year_of_days();
    ChartLoad::with_data(theme, fonts(), Shape::bars(365, 1), None, &data)
}

/// A live resize drag over a year of days, where the category axis widens
/// its stride until its end labels clear (the drag passes widths that need
/// it), allocates nothing once warm.
#[test]
fn a_year_of_days_resize_drag_allocates_nothing_once_warm() {
    let mut load = year_of_days();
    let frames = 2 * DRAG.0 / DRAG.1;
    let mut widened = 0_u32;
    for _ in 0..frames {
        load.resize_step();
        widened += u32::from(load.x_widened(0));
    }
    assert!(
        widened > 0,
        "the drag passes widths whose stride is widened"
    );
    let n = allocs(|| {
        for _ in 0..frames {
            load.resize_step();
        }
    });
    assert_eq!(n, 0, "a live resize drag over a year of days, once warm");
}

/// Under a legend of toggles: a value change builds nothing (the legend
/// reads the stacks' names through their memo; the step asserts 0 Build)
/// and allocates nothing, and a press, once warm, allocates nothing (the
/// names' shared texts are kept).
#[test]
fn a_legend_s_value_change_and_press_allocate_nothing_once_warm() {
    let theme = &kui_theme_rubber::THEME;
    let shape = Shape {
        legend: Some(kui_chart::Legend::toggles()),
        ..Shape::bars(12, 8)
    };
    let mut load = ChartLoad::new(theme, fonts(), shape, None);
    for _ in 0..4 {
        load.data_step();
    }
    let n = allocs(|| {
        for _ in 0..20 {
            load.data_step();
        }
    });
    assert_eq!(n, 0, "a value change under a legend");
    let at = load.toggles()[1];
    for _ in 0..4 {
        load.click(at);
        load.frame();
    }
    let n = allocs(|| {
        for _ in 0..10 {
            load.click(at);
            load.frame();
        }
    });
    assert_eq!(n, 0, "a press, once warm");
}

/// A rebind under a legend of toggles: a mount's allocations, the same
/// every time (the legend's entries and their names mount afresh). Prints
/// the thread's instructions a rebind: a release run gives the number the
/// notes quote.
#[test]
fn a_rebind_under_a_legend_costs_one_mount() {
    let theme = &kui_theme_rubber::THEME;
    let shape = Shape {
        legend: Some(kui_chart::Legend::toggles()),
        ..Shape::board(2)
    };
    let mut load = ChartLoad::new(theme, fonts(), shape, None);
    for cell in [1, 0, 1, 0] {
        load.pick(cell);
        load.frame();
    }
    let (mut counts, mut instructions) = (Vec::new(), Vec::new());
    for cell in [1, 0, 1, 0, 1, 0] {
        let start = kui_counters::cpu::CpuReading::start();
        let n = allocs(|| {
            load.pick(cell);
            load.frame();
        });
        let spent = kui_counters::cpu::CpuReading::end().since(start);
        counts.push(n);
        instructions.push(spent.thread_instructions);
    }
    eprintln!(
        "a_rebind_under_a_legend_costs_one_mount: allocations {counts:?}, \
         thread instructions {instructions:?}"
    );
    assert!(counts.iter().all(|&n| n == counts[0]), "{counts:?}");
    assert!(counts[0] <= REBIND_LEGEND_ALLOCS, "{counts:?}");
}

/// The most allocations a rebind under an 8-entry legend makes (11
/// measured: the frame's and the legend's entries and their names, mounted
/// afresh).
const REBIND_LEGEND_ALLOCS: u64 = 12;

/// Re-wrapping a multi-row legend across width changes allocates nothing
/// once warm.
#[test]
fn a_legend_width_change_rewraps_without_allocating() {
    let theme = &kui_theme_rubber::THEME;
    let shape = Shape {
        legend: Some(kui_chart::Legend::toggles()),
        ..Shape::bars(12, 16)
    };
    let mut load = ChartLoad::new(theme, fonts(), shape, None);
    let row_count = |load: &ChartLoad| {
        let mut ys: Vec<f32> = load.toggles().into_iter().map(|[_, y]| y).collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() < 1.0);
        ys.len()
    };
    let widths = [960, 480, 320, 720, 640];
    let mut distinct_rows = Vec::new();
    for width in widths {
        load.phases_mut().set_viewport(width, 240, 1.0);
        load.frame();
        distinct_rows.push(row_count(&load));
    }
    distinct_rows.sort_unstable();
    distinct_rows.dedup();
    assert!(
        distinct_rows.len() >= 3,
        "sweep crossed multiple row counts: {distinct_rows:?}"
    );
    let n = allocs(|| {
        for width in widths {
            load.phases_mut().set_viewport(width, 240, 1.0);
            load.frame();
        }
    });
    assert_eq!(n, 0, "width changes re-wrapping legend allocate nothing");
}

/// Test 14: a first hover sweep across every category allocates nothing
/// once the stacks' names have been drawn (one card shows them all); a
/// pointer that stays inside a bar, a click and a pick allocate nothing
/// either.
#[test]
fn a_first_hover_sweep_allocates_nothing_once_the_names_are_warm() {
    let theme = &kui_theme_rubber::THEME;
    let shape = Shape {
        pick: true,
        ..Shape::bars(12, 8)
    };
    let mut load = ChartLoad::new(theme, fonts(), shape, None);
    // One card: the eight names, once.
    load.hover_on(0);
    let n = allocs(|| {
        // Across the 12 categories and back: each label and amount new.
        for _ in 0..22 {
            load.hover_step();
        }
    });
    assert_eq!(n, 0, "a first sweep");
    // The sweep ends where it began, over category 0.
    let n = allocs(|| {
        for _ in 0..10 {
            load.still_step(0);
        }
    });
    assert_eq!(n, 0, "a pointer inside one bar");
    let at = load.over(6);
    load.click(at);
    load.frame();
    let n = allocs(|| {
        for cat in [3, 7] {
            load.click(load.over(cat));
            load.frame();
        }
    });
    assert_eq!(n, 0, "a click and its pick");
}

/// A year of days: the category axis holds one label in every few, so a
/// card over a day it does not hold shapes that label once, as a name is.
/// A second sweep across the year and back allocates nothing.
#[test]
fn a_year_of_days_second_hover_sweep_allocates_nothing() {
    let mut load = year_of_days();
    // Across the 365 days and back to the second. Over a day the axis does not
    // hold, the readout's Measure runs too, and measures that label.
    let sweep = |load: &mut ChartLoad| {
        for cat in (0..365).chain((1..364).rev()) {
            let v = load.hover_on(cat);
            assert_eq!(v.lane(PAINT), 1, "{cat}: the readout's Paint alone");
            assert!(v.lane(MEASURE) <= 1, "{cat}: the readout's Measure at most");
        }
    };
    sweep(&mut load);
    let n = allocs(|| sweep(&mut load));
    assert_eq!(n, 0, "a second sweep");
}

#[test]
fn series_pushes_and_window_writes_allocate_nothing() {
    let mut series = Series::with_capacity(200_001);
    let mut sparse = Series::with_capacity(300);
    let at = |i: u32| f64::from(i) * 1.37;
    let pushes = allocs(|| {
        // Past 4,096 points: the tree's build and appends, in its room.
        for i in 0..200_000 {
            series.push(at(i), f64::from(i % 1_009)).unwrap();
        }
        for i in 0..300 {
            sparse
                .push(
                    f64::from(i) * 10.0,
                    (f64::from(i) / 9.0).sin() * 40.0 + 50.0,
                )
                .unwrap();
        }
    });
    assert_eq!(
        pushes, 0,
        "pushes within capacity, the tree's build included"
    );

    let mut base = Base::new();
    let mut window = Window::for_series(&series, 2_000.0);
    let mut smooth = Window::for_series(&sparse, 2_000.0).smooth(true);
    let rect = [0.0, 0.0, 2_000.0, 400.0];
    let draw = DrawSpec {
        scale: 1.0,
        stroke_pt: 2.0,
    };
    let writes = allocs(|| {
        for (from, to) in [
            (10_000.0, 100_000.0),
            (12_000.0, 102_000.0), // inside the margin
            (60_000.0, 150_000.0), // past it
            (60_000.0, 61_000.0),  // a zoom
        ] {
            let map = base.follow(rect, from..to, 0.0..1_009.0);
            std::hint::black_box(series.window(&mut window, &map, draw));
            std::hint::black_box(series.y_range(from..to));
        }
        series.push(at(200_000), 1.0).unwrap();
        let map = base.follow(rect, 0.0..3_000.0, 0.0..100.0);
        std::hint::black_box(sparse.window(&mut smooth, &map, draw));
    });
    assert_eq!(writes, 0, "window writes within the room reserved");
    assert!(window.stats().writes >= 3 && smooth.stats().smoothed);

    let grown = allocs(|| series.push(at(200_001), 1.0).unwrap());
    assert!(
        grown > 0,
        "control: a push past capacity allocates ({grown})"
    );
}
