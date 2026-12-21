//! The bar chart's legend, target lines, over and under, and horizontal
//! bars, in a window with no display (`kui_chart::ab::ChartLoad`).

use std::sync::Arc;

use kui_chart::ab::{ChartLoad, Shape, board_cats, each_scale};
use kui_chart::{CatLabel, Cats, Legend, Stack};
use kui_core::node::CatalogId;
use kui_core::phase::PAINT;
use kui_records::{DeltaCapacity, FrameDelta, LineRec, Paint, QuadRec};
use kui_theme_rubber::THEME;

fn fonts() -> Arc<kui_text::FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

/// The chart's own kinds: the plot, the category axis, the value axis.
const PLOT: u16 = 1;
const AXES: [u16; 3] = [1, 2, 3];
const SWATCH: u16 = 5;

/// Each segment the window holds whose node is one of the chart's
/// `kinds`, as its kind, quads and lines and glyph count, sorted.
fn parts(load: &ChartLoad, kinds: &[u16]) -> Vec<String> {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    let mut out: Vec<String> = (delta.segments().iter())
        .filter_map(|write| {
            let kind = nodes.node_at(write.id.index())?.kind();
            let local = u16::from(kind.local());
            (kind.catalog() == CatalogId::CHART && kinds.contains(&local)).then_some((local, write))
        })
        .map(|(kind, write)| {
            let (quads, lines) = records(&delta, write);
            let glyphs: usize = (delta.runs_of(write).iter())
                .filter(|r| r.kind == kui_records::KindId::Glyph)
                .map(|r| r.count as usize)
                .sum();
            format!("{kind} {quads:?} {lines:?} {glyphs}")
        })
        .collect();
    out.sort();
    out
}

/// A segment's quads and lines.
fn records(delta: &FrameDelta, write: &kui_records::SegmentWrite) -> (Vec<QuadRec>, Vec<LineRec>) {
    let (mut quads, mut lines) = (Vec::new(), Vec::new());
    for run in delta.runs_of(write) {
        if let Some(q) = delta.run_records::<QuadRec>(run) {
            quads.extend_from_slice(q);
        }
        if let Some(l) = delta.run_records::<LineRec>(run) {
            lines.extend_from_slice(l);
        }
    }
    (quads, lines)
}

/// The plot's quads and lines, from the window's whole picture.
fn plot(load: &ChartLoad) -> (Vec<QuadRec>, Vec<LineRec>) {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    let write = (delta.segments().iter())
        .find(|w| {
            nodes.node_at(w.id.index()).is_some_and(|n| {
                n.kind().catalog() == CatalogId::CHART && u16::from(n.kind().local()) == PLOT
            })
        })
        .expect("a plot segment");
    records(&delta, write)
}

/// The chart parts the last frame wrote, by kind, sorted.
fn written(load: &ChartLoad) -> Vec<u16> {
    let nodes = load.phases().nodes();
    let mut out: Vec<u16> = (load.delta().segments().iter())
        .filter_map(|w| {
            let kind = nodes.node_at(w.id.index())?.kind();
            (kind.catalog() == CatalogId::CHART).then(|| u16::from(kind.local()))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// `data` written whole into board cell `cell`.
fn write_cell(load: &mut ChartLoad, cell: usize, data: &Cats) {
    let data = data.clone();
    load.write(cell, move |c| {
        let changed = *c != data;
        *c = data;
        changed
    });
}

/// `data` with stack `k`'s amounts made 0.
fn zeroed(data: &Cats, k: usize) -> Cats {
    let mut minor = Vec::new();
    for c in 0..data.cats().len() {
        minor.extend((data.row(c).iter().enumerate()).map(|(s, &v)| if s == k { 0 } else { v }));
    }
    let mut out = Cats::with_capacity(data.cats().len(), data.stacks().len());
    out.set_from(data.cats(), data.stacks(), &minor, data.scale());
    out
}

/// One target a category, in cents, at the board's labels.
fn targets(minor: &[i64]) -> Cats {
    let base = board_cats(minor.len(), 1);
    let mut out = Cats::with_capacity(minor.len(), 1);
    out.set_from(base.cats(), &[CatLabel::text("Budget")], minor, 2);
    out
}

/// A hidden stack draws as the same stack at 0: the plot and both axes
/// equal a chart whose data holds zeros there (stacked and grouped).
#[test]
fn a_hidden_stack_draws_as_a_zeroed_one() {
    each_scale(a_hidden_stack_draws_as_a_zeroed_one_at);
}

fn a_hidden_stack_draws_as_a_zeroed_one_at(scale: f32) {
    for stack in [Stack::Stacked, Stack::Grouped] {
        let shape = Shape {
            stack,
            legend: Some(Legend::toggles()),
            ..Shape::bars(12, 4).at(scale)
        };
        let mut hidden = ChartLoad::new(&THEME, fonts(), shape, None);
        let toggles = hidden.toggles();
        assert_eq!(toggles.len(), 4, "a toggle a stack");
        hidden.click(toggles[2]);
        hidden.frame();
        assert!(written(&hidden).contains(&PLOT), "the plot repaints");
        assert!(written(&hidden).contains(&SWATCH), "the swatch dims");

        let mut zero = ChartLoad::new(&THEME, fonts(), shape, None);
        write_cell(&mut zero, 0, &zeroed(&board_cats(12, 4), 2));
        zero.frame();
        assert_eq!(parts(&hidden, &AXES), parts(&zero, &AXES), "{stack:?}");
    }
}

/// A toggle pressed twice shows its stack again: the window draws as it
/// did before the first press.
#[test]
fn a_toggle_pressed_twice_draws_as_before() {
    let shape = Shape {
        legend: Some(Legend::toggles()),
        ..Shape::bars(12, 4)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let before = parts(&load, &[1, 2, 3, SWATCH]);
    let at = load.toggles()[1];
    load.click(at);
    load.frame();
    assert_ne!(parts(&load, &[1, 2, 3, SWATCH]), before, "hidden");
    load.click(at);
    load.frame();
    assert_eq!(parts(&load, &[1, 2, 3, SWATCH]), before);
}

/// The toggles hold while the stack list does: new amounts over the same
/// stacks keep a stack hidden; a write that changes the list shows every
/// stack; data back on the old list hides the same stack again; a press
/// over another list starts afresh.
#[test]
fn the_toggles_hold_while_the_stack_list_does() {
    let shape = Shape {
        legend: Some(Legend::toggles()),
        ..Shape::bars(12, 4)
    };
    let base = board_cats(12, 4);
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let at = load.toggles()[2];
    load.click(at);
    load.frame();
    // New amounts, the same stacks: stack 2 stays hidden.
    write_cell(&mut load, 0, &zeroed(&base, 1));
    load.frame();
    let mut want = ChartLoad::new(&THEME, fonts(), shape, None);
    write_cell(&mut want, 0, &zeroed(&zeroed(&base, 1), 2));
    want.frame();
    assert_eq!(parts(&load, &AXES), parts(&want, &AXES), "kept");

    // Three stacks: another list, every stack shows.
    let three = board_cats(12, 3);
    write_cell(&mut load, 0, &three);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &three);
    let all = [1, 2, 3, SWATCH];
    assert_eq!(parts(&load, &all), parts(&fresh, &all), "a new list");
    // The four again: the toggle comes back with its list.
    write_cell(&mut load, 0, &base);
    load.frame();
    let mut toggled = ChartLoad::new(&THEME, fonts(), shape, None);
    let two = toggled.toggles()[2];
    toggled.click(two);
    toggled.frame();
    assert_eq!(
        parts(&load, &all),
        parts(&toggled, &all),
        "the old list back"
    );

    // A press over the three-stack list starts afresh and drops the four's
    // toggle: back on the four, every stack shows.
    write_cell(&mut load, 0, &three);
    load.frame();
    let at = load.toggles()[0];
    load.click(at);
    load.frame();
    let mut pressed = ChartLoad::with_data(&THEME, fonts(), shape, None, &three);
    let first = pressed.toggles()[0];
    pressed.click(first);
    pressed.frame();
    assert_eq!(
        parts(&load, &all),
        parts(&pressed, &all),
        "only the press over the three"
    );
    write_cell(&mut load, 0, &base);
    load.frame();
    let fresh = ChartLoad::new(&THEME, fonts(), shape, None);
    assert_eq!(
        parts(&load, &all),
        parts(&fresh, &all),
        "a press over another list"
    );

    // The same names in another order is another list too.
    let at = load.toggles()[0];
    load.click(at);
    load.frame();
    let mut swapped = Cats::with_capacity(12, 4);
    let mut stacks = base.stacks().to_vec();
    stacks.swap(0, 3);
    let minor: Vec<i64> = (0..12).flat_map(|c| base.row(c).to_vec()).collect();
    swapped.set_from(base.cats(), &stacks, &minor, base.scale());
    write_cell(&mut load, 0, &swapped);
    load.frame();
    let fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &swapped);
    assert_eq!(parts(&load, &all), parts(&fresh, &all), "reordered");
}

/// A legend of names takes no press: it holds no toggle.
#[test]
fn a_legend_of_names_holds_no_toggle() {
    let shape = Shape {
        legend: Some(Legend::names()),
        ..Shape::bars(12, 4)
    };
    let load = ChartLoad::new(&THEME, fonts(), shape, None);
    assert!(load.toggles().is_empty());
    assert_eq!(
        parts(&load, &[SWATCH]).len(),
        4,
        "a swatch a stack, all drawn"
    );
}

/// A target draws one dashed line a category, inside the plot, and a
/// target past every amount widens the ticks to take it in.
#[test]
fn targets_are_dashed_lines_one_a_category_inside_the_plot() {
    each_scale(targets_are_dashed_lines_one_a_category_inside_the_plot_at);
}

fn targets_are_dashed_lines_one_a_category_inside_the_plot_at(scale: f32) {
    let shape = Shape {
        target: Some(1),
        ..Shape::bars(12, 4).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    // Among the stacked sums ($466 to $2,094).
    let goals: Vec<i64> = (0..12).map(|c| 150_000 + 10_000 * c).collect();
    write_cell(&mut load, 1, &targets(&goals));
    load.frame();
    let (quads, lines) = plot(&load);
    let dashed: Vec<&LineRec> = lines.iter().filter(|l| l.dash() != 0).collect();
    assert_eq!(dashed.len(), 12, "a line a category: {lines:?}");
    let bg = quads[0].rect;
    for line in &dashed {
        let paint = line.color_paint();
        assert!(matches!(paint, Some(Paint::Palette { .. })), "{paint:?}");
    }
    // Every bar and the background inside the plot; the lines within its
    // height (their ends are checked against the background's rect).
    assert!(
        quads
            .iter()
            .all(|q| q.rect[1] >= bg[1] && q.rect[3] <= bg[3])
    );
    let before = parts(&load, &[3]);
    // Targets far past the data: the value axis widens its ticks.
    let goals: Vec<i64> = (0..12).map(|_| 9_000_000).collect();
    write_cell(&mut load, 1, &targets(&goals));
    load.frame();
    assert!(written(&load).contains(&3), "the value axis repaints");
    assert_ne!(parts(&load, &[3]), before);
}

/// Over and under: one stack shown, each bar takes the over or the under
/// colour by its target; more stacks keep their own colours and lay a
/// soft over part on what passes the target.
#[test]
fn over_and_under_colour_the_bars_by_their_targets() {
    let slot = |p: Paint| match p {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => panic!("a literal colour"),
    };
    // Four stacks: a target of 0 puts every bar past it, each laying its
    // soft over part, in the over colour; a target past every sum lays
    // none.
    let shape = Shape {
        target: Some(1),
        over_under: true,
        ..Shape::bars(12, 4)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    write_cell(&mut load, 1, &targets(&[0; 12]));
    load.frame();
    let (quads, _) = plot(&load);
    assert_eq!(quads.len(), 1 + 2 * 48, "a bar and its over part each");
    let over_parts: Vec<u16> = (quads[2..].iter().step_by(2))
        .filter_map(QuadRec::fill_paint)
        .map(slot)
        .collect();
    let over = over_parts[0];
    assert!(over_parts.iter().all(|&s| s == over), "{over_parts:?}");
    // $3,000, past every sum, and near enough that no bar falls under a
    // pixel.
    write_cell(&mut load, 1, &targets(&[300_000; 12]));
    load.frame();
    assert_eq!(plot(&load).0.len(), 1 + 48, "nothing over");

    // One stack: categories 0, 4 and 8 over their targets take the over
    // colour, the nine under another.
    let shape = Shape {
        target: Some(1),
        over_under: true,
        ..Shape::bars(12, 1)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let data = board_cats(12, 1);
    let goals: Vec<i64> = (0..12)
        .map(|c| {
            let v = data.row(c)[0];
            if c % 4 == 0 { v - 100 } else { v + 100 }
        })
        .collect();
    write_cell(&mut load, 1, &targets(&goals));
    load.frame();
    let (quads, _) = plot(&load);
    let bars: Vec<u16> = (quads[1..].iter())
        .filter_map(QuadRec::fill_paint)
        .map(slot)
        .collect();
    assert_eq!(bars.len(), 12, "{quads:?}");
    for (c, &s) in bars.iter().enumerate() {
        assert_eq!(s == over, c % 4 == 0, "category {c}: {bars:?}, over {over}");
    }
}

/// The palette slot of each quad the plot draws after its background: a
/// bar, and right after it its soft over part, if any.
fn inks(load: &ChartLoad) -> Vec<u16> {
    (plot(load).0[1..].iter())
        .map(|q| match q.fill_paint() {
            Some(Paint::Palette { slot, .. }) => slot,
            other => panic!("a palette colour: {other:?}"),
        })
        .collect()
}

/// `rows` of amounts in cents, a category each, at the board's labels.
fn amounts(rows: &[&[i64]]) -> Cats {
    let base = board_cats(rows.len(), rows[0].len());
    let minor: Vec<i64> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    let mut out = Cats::with_capacity(rows.len(), rows[0].len());
    out.set_from(base.cats(), base.stacks(), &minor, 2);
    out
}

/// Bars below zero against a target below zero: a bar is over when its
/// amount is, on a chart of one stack and of more. One that ends at or
/// under the target lays no over part, though it passes the target's line
/// on its way down; one that ends above it is over whole.
#[test]
fn bars_below_zero_are_over_by_their_lower_end() {
    let shape = |stacks, stack| Shape {
        target: Some(1),
        over_under: true,
        stack,
        ..Shape::bars(3, stacks)
    };
    // Against -$50: under at -$100 and at -$50, over at -$30.
    let goals = targets(&[-5_000; 3]);
    let mut one = ChartLoad::new(&THEME, fonts(), shape(1, Stack::Stacked), None);
    write_cell(&mut one, 0, &amounts(&[&[-10_000], &[-5_000], &[-3_000]]));
    write_cell(&mut one, 1, &goals);
    one.frame();
    let one = inks(&one);
    assert_eq!(one.len(), 3, "a bar each: {one:?}");
    let (under, over) = (one[0], one[2]);
    assert_eq!(one[1], under, "at the target is not over it");
    assert_ne!(under, over);

    // The same sums in two stacks, the first of each above the target's
    // line; then the same amounts side by side.
    let data = amounts(&[&[-4_000, -6_000], &[-2_500, -2_500], &[-1_000, -2_000]]);
    for (stack, parts) in [
        // Only the last category's sum is over: both its bars.
        (Stack::Stacked, [0, 0, 2]),
        // -$40, both at -$25, and both of the last.
        (Stack::Grouped, [1, 2, 2]),
    ] {
        let mut two = ChartLoad::new(&THEME, fonts(), shape(2, stack), None);
        write_cell(&mut two, 0, &data);
        write_cell(&mut two, 1, &goals);
        two.frame();
        let quads = plot(&two).0;
        let mut found = [0; 3];
        for (quad, &ink) in quads[1..].iter().zip(&inks(&two)) {
            if ink == over {
                let [x0, _, x1, _] = quad.rect;
                let slot = two.plot()[2] / 3.0;
                found[((x0 + x1) / 2.0 / slot) as usize] += 1;
            }
        }
        assert_eq!(found, parts, "{stack:?}");
    }
}

/// The value axis takes in the targets drawn, and no other: neither a
/// target of a second stack, nor one for a category the data does not have
/// yet (a year's budgets over a quarter's data), however large.
#[test]
fn only_the_drawn_targets_widen_the_value_axis() {
    let shape = Shape {
        target: Some(1),
        ..Shape::bars(3, 2)
    };
    let drawn = |target: &Cats| {
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        write_cell(&mut load, 1, target);
        load.frame();
        parts(&load, &AXES)
    };
    let plain = drawn(&targets(&[30_000, 40_000, 90_000]));
    let far = 100_000_000;
    let second = amounts(&[&[30_000, far], &[40_000, far], &[90_000, far]]);
    assert_eq!(drawn(&second), plain, "a second stack of targets");
    let year = targets(&[30_000, 40_000, 90_000, far, far, far]);
    assert_eq!(drawn(&year), plain, "targets past the data's categories");
    // A drawn one does widen it.
    assert_ne!(drawn(&targets(&[30_000, 40_000, far])), plain);
}

/// Horizontal bars grow rightward from 0: each bar's left edge at or past
/// the plot's left, its height the same in a category, the categories
/// from the top.
#[test]
fn horizontal_bars_grow_rightward_from_the_left() {
    each_scale(horizontal_bars_grow_rightward_from_the_left_at);
}

fn horizontal_bars_grow_rightward_from_the_left_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        ..Shape::bars(6, 1).at(scale)
    };
    let load = ChartLoad::new(&THEME, fonts(), shape, None);
    let (quads, _) = plot(&load);
    let bg = quads[0].rect;
    let bars: Vec<[f32; 4]> = quads[1..].iter().map(|q| q.rect).collect();
    assert_eq!(bars.len(), 6);
    for w in bars.windows(2) {
        assert!(w[0][3] <= w[1][1], "top to bottom: {bars:?}");
        assert!(w[0][2] < w[1][2], "the board's amounts grow: {bars:?}");
    }
    // Every positive amount from the zero line, at the plot's left.
    assert!(bars.iter().all(|b| b[0] == bg[0]), "{bars:?} {bg:?}");
}

/// Test 20 over a horizontal chart with a target and a legend: after data
/// changes, resizes, a target change and a stack hidden and shown, the
/// chart draws what a fresh mount of the final state draws.
#[test]
fn a_horizontal_chart_s_history_draws_as_a_fresh_mount() {
    each_scale(a_horizontal_chart_s_history_draws_as_a_fresh_mount_at);
}

fn a_horizontal_chart_s_history_draws_as_a_fresh_mount_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        target: Some(1),
        over_under: true,
        legend: Some(Legend::toggles()),
        ..Shape::bars(12, 4).at(scale)
    };
    let base = board_cats(12, 4);
    let goals: Vec<i64> = (0..12).map(|c| 60_000 + 5_000 * c).collect();
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    write_cell(&mut load, 1, &targets(&goals));
    load.frame();
    let at = load.toggles()[3];
    load.click(at);
    load.frame();
    write_cell(&mut load, 0, &zeroed(&base, 1));
    load.frame();
    load.resize(900, 300);
    load.frame();
    // The legend moved with the resize.
    let at = load.toggles()[3];
    load.click(at);
    load.frame();
    load.resize(640, 240);
    load.frame();
    write_cell(&mut load, 0, &base);
    load.frame();

    let mut fresh = ChartLoad::new(&THEME, fonts(), shape, None);
    write_cell(&mut fresh, 1, &targets(&goals));
    fresh.frame();
    assert_eq!(
        parts(&load, &[1, 2, 3, SWATCH]),
        parts(&fresh, &[1, 2, 3, SWATCH])
    );
}

/// Down a horizontal chart's left, no two category labels' lines come
/// within 2 points of each other, the end ones' shift inside the axis
/// included, and each is inside the axis: a height sweep over 60 months.
#[test]
fn horizontal_category_labels_clear_one_another() {
    each_scale(horizontal_category_labels_clear_one_another_at);
}

fn horizontal_category_labels_clear_one_another_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        ..Shape::bars(60, 1).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    for height in (120..=900).step_by(13) {
        load.resize(640, height);
        load.frame();
        let (axis, shown) = load.x_labels(0);
        assert!(!shown.is_empty(), "at {height}");
        for pair in shown.windows(2) {
            let gap = pair[1][0] - (pair[0][0] + pair[0][1]);
            assert!(gap >= 2.0 - 1e-3, "at {height}: a gap of {gap}: {shown:?}");
        }
        for &[at, long] in &shown {
            assert!(
                at >= 0.0 && (at + long <= axis + 1e-3 || shown.len() == 1),
                "at {height}: inside {axis}: {shown:?}"
            );
        }
    }
}

/// A width-only resize of a horizontal chart never runs its category axis
/// (its constraints do not follow the width): the plot, the value axis and
/// the readout repaint, and one node above the chart that writes nothing.
#[test]
fn a_width_only_resize_of_a_horizontal_chart_runs_no_category_axis() {
    each_scale(a_width_only_resize_of_a_horizontal_chart_runs_no_category_axis_at);
}

fn a_width_only_resize_of_a_horizontal_chart_runs_no_category_axis_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        ..Shape::bars(12, 2).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    for width in (644..=800).step_by(4) {
        load.resize(width, 240);
        let visits = load.frame();
        assert_eq!(
            visits.lane(PAINT),
            4,
            "at {width}: the plot, the value axis, the readout and a node above them"
        );
        let wrote = written(&load);
        assert!(
            !wrote.contains(&2),
            "at {width}: no category axis wrote: {wrote:?}"
        );
    }
}

/// On a 640-wide chart with 8 or 16 toggling stacks, the legend wraps into
/// rows inside the chart in stack order, every entry is clickable (including
/// entries past the first row), and the plot shrinks by the added legend rows.
#[test]
fn a_wide_legend_wraps_into_rows_inside_the_chart() {
    each_scale(a_wide_legend_wraps_into_rows_inside_the_chart_at);
}

fn a_wide_legend_wraps_into_rows_inside_the_chart_at(scale: f32) {
    let single = ChartLoad::new(
        &THEME,
        fonts(),
        Shape {
            legend: Some(Legend::toggles()),
            ..Shape::bars(12, 2).at(scale)
        },
        None,
    );
    let single_plot_h = single.plot()[3];

    for (stacks, min_rows) in [(8, 2_usize), (16, 3_usize)] {
        let shape = Shape {
            legend: Some(Legend::toggles()),
            ..Shape::bars(12, stacks).at(scale)
        };
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        let toggles = load.toggles();
        assert_eq!(toggles.len(), stacks, "{stacks}: one toggle per stack");
        let mut rows_y: Vec<f32> = Vec::new();
        for (k, &[cx, cy]) in toggles.iter().enumerate() {
            assert!(
                cx > 0.0 && cx < 640.0 && cy > 0.0 && cy < 240.0,
                "{stacks} stack {k}: toggle center ({cx}, {cy}) outside 640x240"
            );
            if let Some(&last_y) = rows_y.last() {
                if (cy - last_y).abs() > 1.0 {
                    assert!(cy > last_y, "{stacks} stack {k}: rows flow downward");
                    rows_y.push(cy);
                } else {
                    assert!(
                        cx > toggles[k - 1][0],
                        "{stacks} stack {k}: entries flow left-to-right in row"
                    );
                }
            } else {
                rows_y.push(cy);
            }
        }
        assert!(
            rows_y.len() >= min_rows,
            "{stacks}: expected at least {min_rows} rows, got {} ({rows_y:?})",
            rows_y.len()
        );
        // Every toggle, and every swatch, inside the chart.
        for (k, rect) in load.toggle_rects().into_iter().enumerate() {
            let [x, y, w, h] = rect;
            assert!(
                x >= 0.0 && y >= 0.0 && x + w <= 640.0 + 0.01 && y + h <= 240.0 + 0.01,
                "{stacks} stack {k}: toggle {rect:?} outside 640x240"
            );
        }
        let nodes = load.phases().nodes();
        let (mut seen, mut idx) = (0, 0_u32);
        while seen < nodes.len() {
            if let Some(node) = nodes.node_at(idx) {
                seen += 1;
                let kind = node.kind();
                if kind.catalog() == CatalogId::CHART && u16::from(kind.local()) == SWATCH {
                    let [x, y, w, h] = load.phases().abs_rect(node.id()).expect("swatch rect");
                    assert!(
                        x >= 0.0 && y >= 0.0 && x + w <= 640.0 + 0.01 && y + h <= 240.0 + 0.01,
                        "{stacks}: swatch rect [{x}, {y}, {w}, {h}] outside 640x240"
                    );
                }
            }
            idx += 1;
        }
        let plot_h = load.plot()[3];
        assert!(
            plot_h < single_plot_h - 10.0,
            "{stacks}: plot height {plot_h} should shrink under single-row {single_plot_h}"
        );
        // Clicking the last toggle (on a wrapped row) hides its stack.
        let before = plot(&load).0.len();
        load.click(toggles[stacks - 1]);
        load.frame();
        let after = plot(&load).0.len();
        assert_eq!(
            before - after,
            12,
            "{stacks}: clicking last wrapped toggle hides 12 bars ({before} -> {after})"
        );
        if stacks == 8 {
            // And the first toggle of the second row.
            load.click(toggles[6]);
            load.frame();
            assert_eq!(plot(&load).0.len(), after - 12);
        }
    }
}
