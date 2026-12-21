//! A bar chart in a headless window: what each change runs and records,
//! and that a chart after any history draws what a fresh mount of the same
//! state draws (charts design 1.14 §12 tests 10b, 10c, 18, 19 and 20).

use std::sync::Arc;

use kui_chart::ab::{ChartLoad, Shape, amount, board_cats, each_scale};
use kui_chart::labels;
use kui_chart::locale::{CivilDate, DateForm};
use kui_chart::{CatLabel, Cats, MAX_X_LABELS, Stack, X_LABEL_GAP};
use kui_core::node::CatalogId;
use kui_core::phase::{BUILD, MEASURE, PAINT, PLACE, PROPS};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, KindId, LineRec, Paint, QuadRec};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, THEME};
use kui_widgets::theme::{Srgb, Token};
use kui_widgets::{Palette, Scheme};

fn fonts() -> Arc<kui_text::FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

/// Every segment the window holds, each as its quads, its lines and its
/// glyph count, sorted: two windows that draw the same show the same list
/// whatever their node ids.
fn drawn(load: &ChartLoad) -> Vec<String> {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let mut out: Vec<String> = (delta.segments().iter())
        .map(|write| {
            let mut quads: Vec<QuadRec> = Vec::new();
            let mut lines: Vec<LineRec> = Vec::new();
            let mut glyphs = 0;
            for run in delta.runs_of(write) {
                if let Some(q) = delta.run_records::<QuadRec>(run) {
                    quads.extend_from_slice(q);
                }
                if let Some(l) = delta.run_records::<LineRec>(run) {
                    lines.extend_from_slice(l);
                }
                if let Some(g) = delta.run_records::<GlyphRec>(run) {
                    glyphs += g.len();
                }
            }
            format!("{quads:?} {lines:?} {glyphs}")
        })
        .collect();
    out.sort();
    out
}

/// The chart part of each segment the last frame wrote, by its kind's
/// number (1 the plot, 2 the category axis, 3 the value axis), sorted.
fn written_parts(load: &ChartLoad) -> Vec<u16> {
    let nodes = load.phases().nodes();
    let mut parts: Vec<u16> = (load.delta().segments().iter())
        .filter_map(|w| {
            let kind = nodes.node_at(w.id.index())?.kind();
            (kind.catalog() == CatalogId::CHART).then(|| u16::from(kind.local()))
        })
        .collect();
    parts.sort_unstable();
    parts
}

/// Each category's amounts scaled by `by` (a whole factor) and `minus`
/// subtracted, at the same labels.
fn scaled(data: &Cats, by: i64, minus: i64) -> Cats {
    let mut minor = Vec::new();
    for c in 0..data.cats().len() {
        minor.extend(data.row(c).iter().map(|v| v * by - minus));
    }
    let mut out = Cats::with_capacity(data.cats().len(), data.stacks().len());
    out.set_from(data.cats(), data.stacks(), &minor, data.scale());
    out
}

/// `data` written whole into chart 0.
fn write(load: &mut ChartLoad, data: &Cats) {
    write_cell(load, 0, data);
}

/// `data` written whole into cell `cell`.
fn write_cell(load: &mut ChartLoad, cell: usize, data: &Cats) {
    let data = data.clone();
    load.write(cell, move |c| {
        let changed = *c != data;
        *c = data;
        changed
    });
}

/// Test 10b: a value that changes inside the same ticks repaints the plot
/// alone, every time (the step asserts it), and the frame after runs
/// nothing.
#[test]
fn a_value_change_inside_the_ticks_repaints_the_plot_alone() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    for _ in 0..4 {
        assert_eq!(load.data_step(), 1);
    }
    let idle = load.frame();
    assert_eq!(
        idle.nodes_visited(),
        0,
        "a frame with no change runs nothing"
    );
    // The same over grouped bars.
    let shape = Shape {
        stack: Stack::Grouped,
        ..Shape::bars(12, 8)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    assert_eq!(load.data_step(), 1);
    assert_eq!(load.data_step(), 1);
}

/// A change of the ticks repaints the value axis too, and the plot; the
/// category axis does not run.
#[test]
fn a_change_of_the_ticks_repaints_the_value_axis() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    let data = scaled(&board_cats(12, 8), 3, 0);
    write(&mut load, &data);
    let v = load.frame();
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(PROPS), 0);
    let parts = written_parts(&load);
    assert!(
        parts.contains(&1) && parts.contains(&3),
        "the plot and the value axis: {parts:?}"
    );
    // And the readout over the plot, when the plot's size changes.
    assert!(v.lane(PAINT) <= 4, "{v:?}");
}

/// Test 10c: the value axis's width after the data fell from about
/// 1,000,000 to 900 is a fresh mount's over the same data.
#[test]
fn the_axis_width_after_a_fall_equals_a_fresh_mount() {
    each_scale(the_axis_width_after_a_fall_equals_a_fresh_mount_at);
}

fn the_axis_width_after_a_fall_equals_a_fresh_mount_at(scale: f32) {
    let one = Cats::with_capacity(3, 2);
    let mut big = one;
    let names = [
        CatLabel::text("One"),
        CatLabel::text("Two"),
        CatLabel::text("Three"),
    ];
    let groups = [CatLabel::text("A"), CatLabel::text("B")];
    big.set_from(
        &names,
        &groups,
        &[50_000_000, 50_000_000, 30_000_000, 20_000_000, 1_000, 1_000],
        2,
    );
    let mut small = big.clone();
    small.set_from(
        &names,
        &groups,
        &[45_000, 45_000, 30_000, 20_000, 100, 100],
        2,
    );
    let shape = Shape::bars(3, 2).at(scale);
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &big);
    let wide = drawn(&load);
    write(&mut load, &small);
    load.frame();
    let fell = drawn(&load);
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &small);
    assert_ne!(wide, fell, "the fall changed the chart");
    assert_eq!(fell, drawn(&fresh), "as a fresh mount draws it");
}

/// A second palette: Soft Rubber's own with another accent.
const TEAL: Palette = PERSIMMON
    .derive("Teal")
    .with(Token::Accent, Srgb::hex(0x1a_b5_a8))
    .with(Token::AccentHi, Srgb::hex(0x3d_c7_bb))
    .with(Token::AccentLo, Srgb::hex(0x08_8f_83));

/// Test 18 (interim): a scheme switch and a palette switch run no chart
/// node and write no chart record: every colour is a palette slot.
#[test]
fn scheme_and_palette_switches_record_nothing() {
    let night: Scheme = DARK_TITANIUM
        .derive("chart test night")
        .with(Token::Bg, Srgb::hex(0x20_24_2a))
        .with(Token::ChartGrid, Srgb::white(0.08));
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::board(4), Some(night));
    // Every colour the charts drew is a palette slot.
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let (mut quads, mut lines) = (0, 0);
    for write in delta.segments() {
        for run in delta.runs_of(write) {
            for q in delta.run_records::<QuadRec>(run).unwrap_or_default() {
                assert!(
                    matches!(q.fill_paint(), Some(Paint::Palette { .. })),
                    "{q:?}"
                );
                quads += 1;
            }
            for l in delta.run_records::<LineRec>(run).unwrap_or_default() {
                assert!(
                    matches!(l.color_paint(), Some(Paint::Palette { .. })),
                    "{l:?}"
                );
                lines += 1;
            }
        }
    }
    assert!(
        quads >= 4 * 97 && lines >= 4 * 3,
        "{quads} quads, {lines} lines"
    );
    for _ in 0..4 {
        assert!(load.scheme_step() >= 1);
    }
    let themes = load.themes();
    let teal = themes.add_palette(&mut load.phases_mut().lease(), TEAL);
    let first = themes.palette(&load.phases_mut().lease());
    for palette in [teal, first, teal] {
        assert!(themes.set_palette(&mut load.phases_mut().lease(), palette));
        let v = load.frame();
        assert_eq!(v.nodes_visited(), 0, "a palette switch runs no chart node");
        assert_eq!(load.delta().segments().len(), 0, "and writes no record");
        assert!(
            !load.delta().palette_writes().is_empty(),
            "the slots change"
        );
    }
}

/// Test 19: a locale switch re-records each axis once, and the month labels
/// change language; a frame after runs nothing.
#[test]
fn a_locale_switch_re_records_each_axis_once() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 2), None);
    let en = drawn(&load);
    let [us, de] = load.locales().clone();
    load.pin(Arc::clone(&de));
    let v = load.frame();
    assert_eq!(v.lane(BUILD), 0, "{v:?}");
    let parts = written_parts(&load);
    assert!(
        parts == [2, 3] || parts == [1, 2, 3],
        "each axis once, and the plot if the value axis's width moved: {parts:?}"
    );
    assert_ne!(en, drawn(&load), "the labels are de-DE's");
    // The months' names differ in the two locales, and both axes drew.
    let march = CatLabel::Month(kui_chart::Month::new(2026, 3).unwrap());
    assert_ne!(
        labels::cat(&march, &us).as_str(),
        labels::cat(&march, &de).as_str()
    );
    assert_eq!(load.frame().nodes_visited(), 0, "nothing after");
    load.pin(us);
    load.frame();
    assert_eq!(en, drawn(&load), "back in en-US, as it was");
}

/// A daily category axis that crosses New Year writes the year on its
/// first label and where the year changes: "Dec 30, 2025", "Dec 31",
/// "Jan 1, 2026", "Jan 2", "Jan 3" in en-US.
#[test]
fn a_daily_axis_writes_the_year_where_it_changes() {
    each_scale(a_daily_axis_writes_the_year_where_it_changes_at);
}

fn a_daily_axis_writes_the_year_where_it_changes_at(scale: f32) {
    let days: Vec<CatLabel> = [
        (2025, 12, 30),
        (2025, 12, 31),
        (2026, 1, 1),
        (2026, 1, 2),
        (2026, 1, 3),
    ]
    .iter()
    .map(|&(y, m, d)| CatLabel::Day(CivilDate::new(y, m, d).unwrap()))
    .collect();
    let mut data = Cats::with_capacity(5, 1);
    data.set_from(
        &days,
        &[CatLabel::text("All")],
        &[100, 200, 300, 400, 500],
        0,
    );
    let mut load = ChartLoad::with_data(&THEME, fonts(), Shape::bars(5, 1).at(scale), None, &data);
    let us = Arc::clone(&load.locales()[0]);
    let expected: usize = days
        .iter()
        .enumerate()
        .map(|(i, label)| {
            let text = match (i, label) {
                (0 | 2, CatLabel::Day(day)) => labels::date(*day, DateForm::Medium, &us),
                _ => labels::cat(label, &us),
            };
            // A space is a glyph too.
            text.as_str().chars().count()
        })
        .sum();
    // Redraw the category axis alone, by a width change that keeps every
    // label shown.
    load.resize(700, 240);
    load.frame();
    let axis_glyphs: Vec<usize> = (load.delta().segments().iter())
        .map(|w| {
            (load.delta().runs_of(w).iter())
                .filter(|r| r.kind == KindId::Glyph)
                .map(|r| r.count as usize)
                .sum()
        })
        .collect();
    assert!(
        axis_glyphs.contains(&expected),
        "a segment drew {expected} glyphs: {axis_glyphs:?}"
    );
}

/// Test 20: after data changes (negatives included), resizes and locale
/// switches, the chart draws what a fresh mount of the final state draws.
#[test]
fn any_history_draws_as_a_fresh_mount() {
    each_scale(any_history_draws_as_a_fresh_mount_at);
}

fn any_history_draws_as_a_fresh_mount_at(scale: f32) {
    let shape = Shape::bars(12, 8).at(scale);
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let base = board_cats(12, 8);
    let [us, de] = load.locales().clone();
    write(&mut load, &scaled(&base, 40, 0));
    load.frame();
    load.resize(900, 300);
    load.frame();
    load.pin(de);
    write(&mut load, &scaled(&base, 2, 30_000));
    load.frame();
    load.pin(us);
    load.resize(640, 240);
    let last = scaled(&base, 1, 20_000);
    write(&mut load, &last);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &last);
    assert_eq!(drawn(&load), drawn(&fresh));
    // And after a resize drag, the same.
    for _ in 0..30 {
        load.resize_step();
    }
    load.resize(640, 240);
    load.frame();
    assert_eq!(drawn(&load), drawn(&fresh));
    let v = load.frame();
    assert_eq!(
        (v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0),
        "a settled chart runs nothing"
    );
}

/// A chart named over another cell mounts afresh and draws that cell's
/// data, as a fresh mount over it does.
#[test]
fn a_chart_named_over_another_cell_draws_it() {
    let shape = Shape::board(2);
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let other = scaled(&board_cats(12, 8), 5, 0);
    write_cell(&mut load, 1, &other);
    load.frame();
    load.pick(1);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &other);
    assert_eq!(drawn(&load), drawn(&fresh));
    // A change to the new cell reaches the chart; one to the old does not.
    write_cell(&mut load, 0, &scaled(&board_cats(12, 8), 9, 0));
    assert_eq!(
        load.frame().nodes_visited(),
        0,
        "the old cell has no reader"
    );
}

/// `n` days from July 1, 2025 (so a year of them crosses New Year), one
/// stack of $700 to $1,000 a day: past what [`ChartLoad::data_step`]
/// writes, so its steps keep the ticks.
fn days(n: usize) -> Cats {
    let from = CivilDate::new(2025, 7, 1).unwrap().days();
    let labels: Vec<CatLabel> = (0..n)
        .map(|i| CatLabel::Day(CivilDate::from_days(from + i as i64).unwrap()))
        .collect();
    let minor: Vec<i64> = (0..n).map(|i| 70_000 + 3_000 * (i % 11) as i64).collect();
    let mut data = Cats::with_capacity(n, 1);
    data.set_from(&labels, &[CatLabel::text("Spent")], &minor, 2);
    data
}

/// No two category labels are drawn closer than [`X_LABEL_GAP`], the end
/// labels' shift inside the axis included, and each is inside the axis: a
/// width sweep over 12 months and over a year of days (whose first label
/// carries the year, so it is the widest and always shifts).
#[test]
fn category_labels_clear_one_another_at_every_width() {
    each_scale(category_labels_clear_one_another_at_every_width_at);
}

fn category_labels_clear_one_another_at_every_width_at(scale: f32) {
    for data in [board_cats(12, 1), days(365)] {
        let n = data.cats().len();
        let mut load =
            ChartLoad::with_data(&THEME, fonts(), Shape::bars(n, 1).at(scale), None, &data);
        for width in (120..=1_400).step_by(9) {
            load.resize(width, 240);
            load.frame();
            let (axis, shown) = load.x_labels(0);
            assert!(
                !shown.is_empty() && shown.len() <= MAX_X_LABELS,
                "{n} at {width}: {shown:?}"
            );
            for pair in shown.windows(2) {
                let gap = pair[1][0] - (pair[0][0] + pair[0][1]);
                assert!(
                    gap >= X_LABEL_GAP - 1e-3,
                    "{n} at {width}: a gap of {gap}: {shown:?}"
                );
            }
            for &[x, w] in &shown {
                assert!(
                    x >= 0.0 && (x + w <= axis + 1e-3 || shown.len() == 1),
                    "{n} at {width}: inside {axis}: {shown:?}"
                );
            }
        }
    }
}

/// A year of daily bars, mounted: at most [`MAX_X_LABELS`] labels, a
/// value step repaints the plot alone (the step asserts it: the label
/// memo holds only the labels the axis can show, so a write that keeps
/// them runs no axis), and after a data change and a resize it draws as a
/// fresh mount.
#[test]
fn a_year_of_days_draws_as_a_fresh_mount() {
    each_scale(a_year_of_days_draws_as_a_fresh_mount_at);
}

fn a_year_of_days_draws_as_a_fresh_mount_at(scale: f32) {
    let data = days(365);
    let shape = Shape::bars(365, 1).at(scale);
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    assert!(load.x_labels(0).1.len() <= MAX_X_LABELS);
    for _ in 0..4 {
        assert_eq!(load.data_step(), 1);
    }
    let changed = scaled(&data, 2, 0);
    write(&mut load, &changed);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &changed);
    assert_eq!(drawn(&load), drawn(&fresh));
    load.resize(900, 300);
    load.frame();
    load.resize(640, 240);
    load.frame();
    assert_eq!(drawn(&load), drawn(&fresh));
    assert_eq!(load.x_labels(0).1, fresh.x_labels(0).1);
}

/// A one-cent change moves no bar a pixel: the plot's Paint runs alone,
/// equals what is stored, and writes no segment (why the timing rows step
/// by $500: a step that wrote nothing would time nothing).
#[test]
fn a_cent_s_change_paints_the_plot_and_writes_nothing() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    for step in 0..4_i64 {
        let v = amount(0, 0) + 1 - (step & 1);
        load.write(0, move |c| c.set_one(0, 0, v));
        let visits = load.frame();
        assert_eq!(
            [BUILD, MEASURE, PLACE, PROPS, PAINT].map(|lane| visits.lane(lane)),
            [0, 0, 0, 0, 1],
            "step {step}: the plot's Paint alone"
        );
        assert!(
            load.delta().segments().is_empty(),
            "step {step}: nothing written"
        );
    }
}

/// The edges, mounted and written: no categories, one, all zeros, all
/// negatives, and a window 0 points tall. None panics, and each draws as
/// a fresh mount over the same data.
#[test]
fn edge_data_draws_as_a_fresh_mount() {
    each_scale(edge_data_draws_as_a_fresh_mount_at);
}

fn edge_data_draws_as_a_fresh_mount_at(scale: f32) {
    let base = board_cats(12, 2);
    let edges = [
        ("empty", Cats::with_capacity(12, 2)),
        ("one category", board_cats(1, 2)),
        ("all zeros", scaled(&base, 0, 0)),
        ("all negatives", scaled(&base, -1, 0)),
    ];
    let shape = Shape::bars(12, 2).at(scale);
    for (name, data) in &edges {
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        write(&mut load, data);
        load.frame();
        let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, data);
        assert_eq!(drawn(&load), drawn(&fresh), "{name}");
    }
    // A window 0 points tall, written to, then given its height back.
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.resize(640, 0);
    load.frame();
    let last = scaled(&base, 3, 0);
    write(&mut load, &last);
    load.frame();
    load.resize(640, 240);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &last);
    assert_eq!(drawn(&load), drawn(&fresh), "after a 0-point height");
}

/// A width-only resize drag never runs a value axis (the step asserts the
/// exact visits: the value axis's constraints do not follow the width).
#[test]
fn a_width_only_drag_runs_no_value_axis() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::board(2), None);
    for _ in 0..20 {
        assert_eq!(
            load.resize_step(),
            7,
            "two plots, two category axes, two readouts and a node above them"
        );
        let parts = written_parts(&load);
        assert!(!parts.contains(&3), "no value axis wrote: {parts:?}");
        // The one more Paint is a node above the charts: it writes nothing,
        // and the readouts, with no pointer, draw nothing.
        let nodes = load.phases().nodes();
        let others = (load.delta().segments().iter())
            .filter_map(|w| nodes.node_at(w.id.index()))
            .filter(|n| n.kind().catalog() != CatalogId::CHART)
            .count();
        assert_eq!(others, 0, "only chart parts wrote");
    }
}
