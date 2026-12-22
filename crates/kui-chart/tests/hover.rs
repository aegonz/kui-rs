//! The bar chart's hover readout and pick, in a window with no display
//! (`kui_chart::ab::ChartLoad`).

use std::sync::Arc;

use kui_chart::ab::{Board, ChartLoad, Shape, amount, board_cats, each_scale};
use kui_chart::{CatLabel, Cats, Hit, Hover, Legend, Pick, Stack};
use kui_core::cells::Local;
use kui_core::node::CatalogId;
use kui_core::phase::{BUILD, MEASURE, Marks, PAINT, PLACE, PROPS};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, LineRec, QuadRec};
use kui_theme_rubber::THEME;

fn fonts() -> Arc<kui_text::FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

/// The plot's and the readout's kind numbers.
const PLOT: u16 = 1;
const READOUT: u16 = 4;

/// The chart part of each segment the last frame wrote, by its kind's
/// number, sorted.
fn written(load: &ChartLoad) -> Vec<u16> {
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

/// Every segment the window holds that draws anything, each as its quads,
/// its lines and its glyphs' origins and colours, sorted: two windows that
/// draw the same show the same list whatever their node ids and atlas
/// slots.
fn drawn(load: &ChartLoad) -> Vec<String> {
    drawn_where(load, |_| true)
}

/// [`drawn`], of the chart nodes of kind number `kind` alone.
fn drawn_of(load: &ChartLoad, kind: u16) -> Vec<String> {
    drawn_where(load, |k| k == Some(kind))
}

/// [`drawn`], of the segments whose node's chart kind number (`None` off
/// the chart catalog) `keep` keeps.
fn drawn_where(load: &ChartLoad, keep: impl Fn(Option<u16>) -> bool) -> Vec<String> {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    let mut out: Vec<String> = (delta.segments().iter())
        .filter(|write| {
            let kind = nodes.node_at(write.id.index()).map(|n| n.kind());
            keep(kind.and_then(|k| (k.catalog() == CatalogId::CHART).then(|| u16::from(k.local()))))
        })
        .filter_map(|write| {
            let mut quads: Vec<QuadRec> = Vec::new();
            let mut lines: Vec<LineRec> = Vec::new();
            let mut glyphs: Vec<([f32; 2], u32)> = Vec::new();
            for run in delta.runs_of(write) {
                if let Some(q) = delta.run_records::<QuadRec>(run) {
                    quads.extend_from_slice(q);
                }
                if let Some(l) = delta.run_records::<LineRec>(run) {
                    lines.extend_from_slice(l);
                }
                if let Some(g) = delta.run_records::<GlyphRec>(run) {
                    glyphs.extend(g.iter().map(|g| (g.origin, g.color().bits())));
                }
            }
            let empty = quads.is_empty() && lines.is_empty() && glyphs.is_empty();
            (!empty).then(|| format!("{quads:?} {lines:?} {glyphs:?}"))
        })
        .collect();
    out.sort();
    out
}

/// The first chart's readout as the window holds it.
fn readout(load: &ChartLoad) -> Vec<String> {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    (delta.segments().iter())
        .filter(|w| {
            nodes.node_at(w.id.index()).is_some_and(|n| {
                n.kind().catalog() == CatalogId::CHART && u16::from(n.kind().local()) == READOUT
            })
        })
        .map(|write| {
            let glyphs: Vec<GlyphRec> = (delta.runs_of(write).iter())
                .filter_map(|run| delta.run_records::<GlyphRec>(run))
                .flatten()
                .copied()
                .collect();
            format!("{glyphs:?}")
        })
        .collect()
}

/// Test 11: a hover writes the readout's segment alone; the plot's
/// records stay as they are.
#[test]
fn a_hover_repaints_the_readout_alone() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    let plot = drawn(&load);
    assert_eq!(load.band_records(0), 0, "no card before the pointer comes");
    // The first hover also measures the card, once.
    load.hover_on(0);
    for _ in 0..30 {
        assert_eq!(load.hover_step(), 1);
        assert_eq!(written(&load), [READOUT], "the readout's segment alone");
    }
    assert!(load.band_records(0) > 0, "a card");
    load.leave();
    load.frame();
    assert_eq!(load.band_records(0), 0, "the card goes with the pointer");
    assert_eq!(drawn(&load), plot, "and the window draws as before");
}

/// Past 24 categories the axis holds one label in every few: a card over a
/// label it does not hold, wider than every label it does, still holds it,
/// measured in that frame's Measure; a hover over a held label measures
/// nothing.
#[test]
fn the_card_holds_a_label_the_axis_does_not() {
    each_scale(the_card_holds_a_label_the_axis_does_not_at);
}

fn the_card_holds_a_label_the_axis_does_not_at(scale: f32) {
    let (shape, data) = dense();
    let shape = shape.at(scale);
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    load.hover_on(4);
    let narrow = load.card(0).0.expect("a card");
    assert_eq!(load.hover_on(6).lane(MEASURE), 0, "a held label");
    let v = load.hover_on(5);
    assert_eq!(
        v.lane(MEASURE),
        1,
        "the readout measures the label it shows"
    );
    let [x0, _, x1, _] = load.card(0).0.expect("a card");
    assert!(x1 - x0 > narrow[2] - narrow[0], "the card widens for it");
    for [x, _] in readout_glyphs(&load) {
        assert!((x0..x1).contains(&x), "a glyph at {x} outside {x0}..{x1}");
    }
}

/// 30 categories, `C0` to `C29` but for the fifth, far wider; two stacks.
/// The axis holds the even ones' labels.
fn dense() -> (Shape, Cats) {
    let n = 30;
    let names: Vec<CatLabel> = (0..n)
        .map(|i| {
            if i == 5 {
                CatLabel::text("A far wider category, 5")
            } else {
                CatLabel::text(&format!("C{i}"))
            }
        })
        .collect();
    let stacks: Vec<CatLabel> = ["A", "B"].map(CatLabel::text).to_vec();
    let minor: Vec<i64> = (0..n * 2).map(|i| 100 + i as i64).collect();
    let mut data = Cats::with_capacity(n, 2);
    data.set_from(&names, &stacks, &minor, 2);
    (Shape::bars(n, 2), data)
}

/// The card over a label the axis does not hold is as wide as that label
/// needs, whatever was hovered before: it draws as a fresh mount draws it,
/// after a wider label, over a narrower one the axis does not hold and over
/// one it does.
#[test]
fn a_dense_hover_history_draws_as_a_fresh_mount() {
    each_scale(a_dense_hover_history_draws_as_a_fresh_mount_at);
}

fn a_dense_hover_history_draws_as_a_fresh_mount_at(scale: f32) {
    let (shape, data) = dense();
    let shape = shape.at(scale);
    for (before, at) in [(5, 7), (5, 4)] {
        let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
        load.hover_on(before);
        load.hover_on(at);
        let mut fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
        fresh.hover_on(at);
        assert_eq!(drawn(&load), drawn(&fresh), "{before}, then {at}");
    }
}

/// A chart never hovered measures no card, at its mount or a locale
/// switch; the first hover measures it, in that frame, and the next runs
/// no Measure.
#[test]
fn a_chart_never_hovered_measures_no_card() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::board(2), None);
    assert!(!load.readout_measured(0) && !load.readout_measured(1));
    load.locale_step();
    assert!(!load.readout_measured(0) && !load.readout_measured(1));
    let v = load.hover_on(3);
    assert_eq!(v.lane(MEASURE), 1, "the first chart's readout");
    assert!(load.readout_measured(0) && !load.readout_measured(1));
    assert!(load.band_records(0) > 0, "and its card shows");
    assert_eq!(load.hover_step(), 1);
}

/// A chart the pointer has left measures nothing at a locale switch or a
/// new category list; it measures in the frame the pointer comes back, and
/// the card holds the new label.
#[test]
fn a_chart_left_measures_nothing_until_the_pointer_comes_back() {
    each_scale(a_chart_left_measures_nothing_until_the_pointer_comes_back_at);
}

fn a_chart_left_measures_nothing_until_the_pointer_comes_back_at(scale: f32) {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8).at(scale), None);
    load.hover_on(3);
    load.leave();
    load.frame();
    let measured = load.readout_measures(0);
    assert_eq!(measured, 1, "the first hover's");
    load.locale_step();
    assert_eq!(load.readout_measures(0), measured, "a locale switch");
    let board = board_cats(12, 8);
    let names: Vec<CatLabel> = (0..12)
        .map(|c| {
            if c == 3 {
                CatLabel::text("A month with a far longer name")
            } else {
                board.cats()[c]
            }
        })
        .collect();
    let minor: Vec<i64> = (0..12).flat_map(|c| board.row(c).to_vec()).collect();
    let mut renamed = Cats::with_capacity(12, 8);
    renamed.set_from(&names, board.stacks(), &minor, 2);
    put(&mut load, renamed);
    load.frame();
    assert_eq!(load.readout_measures(0), measured, "a new category list");
    let v = load.hover_on(3);
    assert_eq!(v.lane(MEASURE), 1, "the readout's, in the frame it shows");
    assert_eq!(load.readout_measures(0), measured + 1);
    let [x0, _, x1, _] = load.card(0).0.expect("a card");
    for [x, _] in readout_glyphs(&load) {
        assert!((x0..x1).contains(&x), "a glyph at {x} outside {x0}..{x1}");
    }
}

/// After a hover and a leave, a locale switch runs as on charts never
/// hovered: the same nodes in each lane, and the same records.
#[test]
fn a_locale_switch_after_a_hover_runs_as_on_charts_never_hovered() {
    let mut never = ChartLoad::new(&THEME, fonts(), Shape::board(4), None);
    let mut left = ChartLoad::new(&THEME, fonts(), Shape::board(4), None);
    left.hover_on(3);
    left.leave();
    left.frame();
    for step in 0..4 {
        let loc = Arc::clone(&never.locales()[(step + 1) % 2]);
        never.pin(Arc::clone(&loc));
        left.pin(loc);
        let (a, b) = (never.frame(), left.frame());
        let lanes = [
            ("Build", BUILD),
            ("Measure", MEASURE),
            ("Place", PLACE),
            ("Props", PROPS),
            ("Paint", PAINT),
        ];
        for (name, lane) in lanes {
            assert_eq!(a.lane(lane), b.lane(lane), "{step}: {name}");
        }
        assert_eq!(drawn(&left), drawn(&never), "{step}");
    }
    assert_eq!(left.readout_measures(0), 1, "the hover's alone");
}

/// Test 12: a pointer that moves inside one bar writes no cell, so it asks
/// for no frame and no node runs.
#[test]
fn a_move_inside_one_bar_writes_no_cell() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    let v = load.hover_on(3);
    assert_eq!(v.lane(PAINT), 1, "the first move shows the card");
    // The move itself writes nothing, so it asks for no frame.
    let [x, y] = load.over(3);
    load.move_to([x + 1.0, y]);
    assert_eq!(load.idle_step(), 0, "a move inside one bar wants no frame");
    load.frame();
    for _ in 0..6 {
        assert_eq!(load.still_step(3), 0);
    }
}

/// Test 13: the card stays inside the plot at every category, flipping
/// before its slot at the plot's far end, on upright and horizontal charts,
/// tall and empty categories and a narrow plot.
#[test]
fn the_card_stays_inside_the_plot() {
    each_scale(the_card_stays_inside_the_plot_at);
}

fn the_card_stays_inside_the_plot_at(scale: f32) {
    let mut empty_first = board_cats(12, 8);
    for k in 0..8 {
        empty_first.set_one(0, k, 0);
    }
    let shapes = [
        (Shape::bars(12, 8).at(scale), board_cats(12, 8)),
        (Shape::bars(12, 8).at(scale), empty_first),
        (
            Shape {
                horizontal: true,
                ..Shape::bars(12, 8).at(scale)
            },
            board_cats(12, 8),
        ),
        (
            // A narrow plot: a card wider than half of it.
            Shape {
                size: (260, 240),
                ..Shape::bars(6, 8).at(scale)
            },
            board_cats(6, 8),
        ),
    ];
    for (shape, data) in shapes {
        let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
        for cat in 0..shape.cats {
            load.hover_on(cat);
            let (card, [w, h]) = load.card(0);
            let [x0, y0, x1, y1] = card.unwrap_or_else(|| panic!("{shape:?} {cat}: no card"));
            let fits = |a: f32, b: f32, room: f32| a >= 0.0 && (b <= room || a == 0.0);
            assert!(
                fits(x0, x1, w) && fits(y0, y1, h),
                "{shape:?} {cat}: {card:?} in {w}x{h}"
            );
            if !shape.horizontal && x1 - x0 < w / 2.0 {
                let slot = w / shape.cats as f32;
                let (start, end) = (cat as f32 * slot, (cat + 1) as f32 * slot);
                // Beside its slot: past its end, or before its start.
                assert!(x0 >= end - 1.0 || x1 <= start + 1.0, "{cat}: {card:?}");
            }
        }
        // The last category's card flips before its slot.
        if !shape.horizontal && shape.size.0 > 300 {
            let (card, [w, _]) = load.card(0);
            let [_, _, x1, _] = card.expect("a card");
            assert!(x1 <= w - w / shape.cats as f32, "flipped: {card:?}");
        }
    }
}

/// Test 14b: four charts and a pointer off their plots hold nothing in the
/// band, and a card leaves nothing behind.
#[test]
fn readouts_off_the_plots_hold_nothing_in_the_band() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::board(4), None);
    for chart in 0..4 {
        assert_eq!(load.band_records(chart), 0, "{chart}");
    }
    for _ in 0..8 {
        assert_eq!(load.away_step(), 0);
    }
    load.hover_on(5);
    assert!(load.band_records(0) > 0, "a card");
    load.move_to(load.off(1));
    load.frame();
    for chart in 0..4 {
        assert_eq!(load.band_records(chart), 0, "{chart}: none left");
    }
}

/// Test 14c: a wheel over the plot clears the hover, and the page still
/// scrolls. (Read in the hover cell as the wheel lands: a frame after the
/// scroll may hover what then lies under the pointer.)
#[test]
fn a_wheel_clears_the_hover_and_the_page_still_scrolls() {
    let shape = Shape {
        scroll: true,
        shared: true,
        size: (640, 240),
        ..Shape::board(2)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(3);
    assert!(load.band_records(0) > 0, "a card");
    assert!(load.shared_hover().at.is_some());
    load.wheel();
    assert_eq!(load.shared_hover().at, None, "the wheel clears it");
    load.frame();
    assert!(load.scrolled() > 0.0, "and the page scrolls");
}

/// Test 14d: data that shrinks under a still pointer hides the readout
/// until the pointer moves; no index goes past the data.
#[test]
fn a_readout_hides_when_the_data_shrinks_under_it() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    load.hover_on(11);
    assert!(load.band_records(0) > 0, "a card");
    put(&mut load, board_cats(6, 8));
    load.frame();
    assert_eq!(load.band_records(0), 0, "no category 11");
    assert_eq!(load.card(0).0, None);
    // Fewer stacks under the same categories: hidden as well.
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    load.hover_on(4);
    put(&mut load, board_cats(12, 3));
    load.frame();
    assert_eq!(load.band_records(0), 0, "another stack count");
    load.hover_on(5);
    assert!(load.band_records(0) > 0, "back at the next move");
}

/// `data` written whole into the first chart's cell.
fn put(load: &mut ChartLoad, data: Cats) {
    load.write(0, move |c| {
        let changed = *c != data;
        *c = data;
        changed
    });
}

/// Test 14e: a value that changes under a still pointer changes the card
/// in that frame.
#[test]
fn a_value_change_under_a_still_pointer_shows_in_the_card() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    load.hover_on(3);
    let (before, records) = (readout(&load), load.band_records(0));
    // $233.00 to $356.45, and the total to $2,119.45: as many glyphs.
    load.write(0, |c| c.set_one(3, 2, amount(3, 2) + 12_345));
    let v = load.frame();
    assert_eq!((v.lane(MEASURE), v.lane(PLACE)), (0, 0), "no layout");
    assert!(written(&load).contains(&READOUT), "the card repaints");
    assert_eq!(load.band_records(0), records, "the same card");
    assert_ne!(readout(&load), before, "with the new amount");
}

/// The card is as wide as its longest category label: every glyph it draws
/// stands inside it.
#[test]
fn the_card_holds_its_longest_label() {
    each_scale(the_card_holds_its_longest_label_at);
}

fn the_card_holds_its_longest_label_at(scale: f32) {
    // Short names and small amounts: the label sets the card's width.
    let names: Vec<CatLabel> = (1..=12)
        .map(|i| CatLabel::text(&format!("A long category name {i}")))
        .collect();
    let stacks: Vec<CatLabel> = ["A", "B", "C", "D", "E", "F", "G", "H"]
        .map(CatLabel::text)
        .to_vec();
    let minor: Vec<i64> = (0..12 * 8).map(|i| 100 + i).collect();
    let mut data = Cats::with_capacity(12, 8);
    data.set_from(&names, &stacks, &minor, 2);
    let shape = Shape::bars(12, 8).at(scale);
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    for cat in 0..12 {
        load.hover_on(cat);
        let [x0, _, x1, _] = load.card(0).0.expect("a card");
        for [x, _] in readout_glyphs(&load) {
            assert!(
                (x0..x1).contains(&x),
                "{cat}: a glyph at {x} outside {x0}..{x1}"
            );
        }
    }
}

/// The first chart's readout's glyph origins, in its plot.
fn readout_glyphs(load: &ChartLoad) -> Vec<[f32; 2]> {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    let mut out = Vec::new();
    for write in delta.segments() {
        let readout = nodes.node_at(write.id.index()).is_some_and(|n| {
            n.kind().catalog() == CatalogId::CHART && u16::from(n.kind().local()) == READOUT
        });
        if !readout {
            continue;
        }
        for run in delta.runs_of(write) {
            if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                out.extend(glyphs.iter().map(|g| g.origin));
            }
        }
        break;
    }
    out
}

/// Test 14f: a click on a bar runs the pick with that bar, not the one the
/// pointer last hovered; a click between bars runs nothing.
#[test]
fn a_click_picks_the_bar_under_it() {
    let shape = Shape {
        pick: true,
        ..Shape::bars(12, 8)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(2);
    load.click(load.over(5));
    load.frame();
    assert_eq!(load.picked(), Some(Pick { cat: 5, stack: 0 }));
    // Above every bar of category 7: no bar, no pick.
    let [x, _] = load.over(7);
    let top = load.plot()[1] + 1.0;
    load.click([x, top]);
    load.frame();
    assert_eq!(load.picked(), Some(Pick { cat: 5, stack: 0 }), "kept");
}

/// Test 22: an idle chart, the pointer gone, wants no frame for 2 s.
#[test]
fn an_idle_chart_wants_no_frame() {
    let mut load = ChartLoad::new(&THEME, fonts(), Shape::bars(12, 8), None);
    assert_eq!(load.idle_step(), 0);
    load.hover_on(3);
    load.hover_step();
    load.frame();
    assert_eq!(load.idle_step(), 0, "a card that stays still wants none");
    load.leave();
    load.frame();
    assert_eq!(load.idle_step(), 0);
}

/// Test 20 with the pointer: after hovers, a wheel, data changes and
/// resizes, a hovered chart draws what a fresh mount hovered at the same
/// category draws.
#[test]
fn a_hovered_history_draws_as_a_fresh_mount() {
    each_scale(a_hovered_history_draws_as_a_fresh_mount_at);
}

fn a_hovered_history_draws_as_a_fresh_mount_at(scale: f32) {
    let shape = Shape::bars(12, 8).at(scale);
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(0);
    for _ in 0..5 {
        load.hover_step();
    }
    load.wheel();
    load.frame();
    load.write(0, |c| c.set_one(4, 1, 99_000));
    load.frame();
    load.resize(900, 300);
    load.frame();
    load.resize(640, 240);
    load.frame();
    load.hover_on(4);
    let mut data = board_cats(12, 8);
    data.set_one(4, 1, 99_000);
    let mut fresh = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    fresh.hover_on(4);
    assert_eq!(drawn(&load), drawn(&fresh));
}

/// Charts that share the app's hover cell show one hover, and an app may
/// set it; charts that share its hidden cell hide the same stacks, and a
/// rebind keeps them.
#[test]
fn shared_cells_show_one_hover_and_hide_the_same_stacks() {
    let shape = Shape {
        shared: true,
        legend: Some(Legend::toggles()),
        ..Shape::board(2)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(3);
    assert!(
        load.band_records(0) > 0 && load.band_records(1) > 0,
        "both cards"
    );
    // The app shows category 7 from elsewhere.
    let board = load.board();
    load.phases_mut()
        .lease()
        .update(board, |b: &mut Board, marks: &mut Marks| {
            set(
                &mut b.hover,
                marks,
                Hover::of(Hit {
                    index: 7,
                    series: None,
                }),
            );
        });
    load.frame();
    let first = load.card(0).0.expect("a card");
    let second = load.card(1).0.expect("a card");
    assert_eq!(first[0], second[0], "the same category in both");
    // A press in the first legend hides the stack in both charts.
    let toggles = load.toggles();
    assert_eq!(toggles.len(), 16);
    load.click(toggles[2]);
    load.frame();
    let plots = written(&load).iter().filter(|&&kind| kind == PLOT).count();
    assert_eq!(plots, 2, "both plots repaint");
    let hidden = drawn_of(&load, PLOT);
    // The first chart named over another cell of the same data keeps it.
    load.pick(1);
    load.frame();
    assert_eq!(
        drawn_of(&load, PLOT),
        hidden,
        "a rebind keeps the app's cell"
    );
}

/// Two charts that share the board's hover, `with` applied.
fn shared_board(with: impl FnOnce(Shape) -> Shape) -> ChartLoad {
    let shape = with(Shape {
        shared: true,
        ..Shape::board(2)
    });
    ChartLoad::new(&THEME, fonts(), shape, None)
}

/// Makes chart `i`'s amounts 100 times [`amount`]'s, with no frame: its
/// value labels take more room, so its plot gets narrower, and no other
/// chart changes.
fn raise_100_times(load: &mut ChartLoad, i: usize) {
    load.write(i, |c| {
        let mut changed = false;
        for cat in 0..12 {
            for k in 0..8 {
                changed |= c.set_one(cat, k, 100 * amount(cat, k));
            }
        }
        changed
    });
}

/// Takes the last of chart `i`'s 8 stacks away, its amounts added to the
/// stack before it, with no frame: the ticks, the axes and the plot's size
/// stay as they are.
fn drop_a_stack(load: &mut ChartLoad, i: usize) {
    load.write(i, |c| {
        let minor: Vec<i64> = (0..12)
            .flat_map(|cat| {
                let row = c.row(cat);
                let mut kept = row[..7].to_vec();
                kept[6] += row[7];
                kept
            })
            .collect();
        let (cats, stacks) = (c.cats().to_vec(), c.stacks()[..7].to_vec());
        c.set_from(&cats, &stacks, &minor, 2)
    });
}

/// Neither chart of `load` shows a card, or anything else in the overlay
/// band, and the frame that hid them left nothing for the next.
#[track_caller]
fn hidden_on_both(load: &mut ChartLoad) {
    for chart in 0..2 {
        assert_eq!(load.card(chart).0, None, "chart {chart}'s card");
        assert_eq!(load.band_records(chart), 0, "chart {chart}'s band");
    }
    assert_eq!(load.frame().nodes_visited(), 0, "the next frame is idle");
}

/// Both charts of `load` show a card.
#[track_caller]
fn shown_on_both(load: &ChartLoad) {
    for chart in 0..2 {
        assert!(load.card(chart).0.is_some(), "chart {chart}'s card");
        assert!(load.band_records(chart) > 0, "chart {chart}'s band");
    }
}

/// The plot under a still pointer gets narrower, and no move comes: the
/// chart that shares its hover, whose own plot stays as it was, hides its
/// card in that frame too. The next move shows both again.
#[test]
fn a_shared_hover_hides_on_every_chart_when_its_plot_resizes() {
    let mut load = shared_board(|s| s);
    load.hover_on(3);
    shown_on_both(&load);
    let (own, peer) = (load.card(0).1, load.card(1).1);
    raise_100_times(&mut load, 0);
    load.frame();
    assert_ne!(load.card(0).1, own, "the hovered plot changed size");
    assert_eq!(load.card(1).1, peer, "the other did not");
    hidden_on_both(&mut load);
    load.hover_on(5);
    shown_on_both(&load);
}

/// The data under a still pointer loses a stack, its plot's size as it
/// was: both charts hide the hover in that frame.
#[test]
fn a_shared_hover_hides_on_every_chart_when_its_data_changes_shape() {
    let mut load = shared_board(|s| s);
    load.hover_on(3);
    shown_on_both(&load);
    let own = load.card(0).1;
    drop_a_stack(&mut load, 0);
    load.frame();
    assert_eq!(load.card(0).1, own, "the plot's size is as it was");
    hidden_on_both(&mut load);
    load.hover_on(5);
    shown_on_both(&load);
}

/// The same two changes on charts in a column that gives way in a row
/// narrower than they would be: it asks each chart its size in dry runs
/// first. Those drop what a body writes: both charts hide the hover all the
/// same.
#[test]
fn a_shared_hover_hides_on_charts_measured_dry_first() {
    for change in [raise_100_times, drop_a_stack] {
        let mut load = shared_board(|s| Shape {
            asked: true,
            size: (400, 600),
            ..s
        });
        load.hover_on(3);
        shown_on_both(&load);
        change(&mut load, 0);
        load.resize(400, 590);
        let visits = load.frame();
        assert!(visits.dry_runs() > 0, "a dry run came first");
        hidden_on_both(&mut load);
    }
}

/// An app whose view reads the hover it hands its charts: a resize and a
/// change of the data's shape under a still pointer hide the hover on both
/// charts and never run that view, so the app's cell is not written in the
/// frame (a debug build would stop at such a write).
#[test]
fn an_app_that_reads_its_shared_hover_is_left_alone() {
    for change in [raise_100_times, drop_a_stack] {
        let mut load = shared_board(|s| Shape {
            reads_hover: true,
            ..s
        });
        let visits = load.hover_on(3);
        assert_eq!(visits.lane(BUILD), 1, "the app's view reads the hover");
        shown_on_both(&load);
        let held = load.shared_hover();
        change(&mut load, 0);
        let visits = load.frame();
        assert_eq!(visits.lane(BUILD), 0, "and nothing runs it now");
        assert_eq!(load.shared_hover(), held, "its cell is as it was");
        hidden_on_both(&mut load);
    }
}

/// What keeps a shared hover: a new amount under the still pointer, and a
/// resize of the other chart's plot. Neither changes the hovered plot.
#[test]
fn a_shared_hover_stays_while_its_plot_is_as_it_was() {
    let mut load = shared_board(|s| s);
    load.hover_on(3);
    let (own, peer) = (load.card(0).1, load.card(1).1);
    load.write(0, |c| c.set_one(3, 1, amount(3, 1) + 500));
    let visits = load.frame();
    assert_eq!(visits.lane(PLACE), 0, "a new amount places nothing");
    assert_eq!(
        visits.lane(PAINT),
        2,
        "it repaints its own plot and card, and not the other chart's"
    );
    assert_eq!((load.card(0).1, load.card(1).1), (own, peer));
    shown_on_both(&load);
    raise_100_times(&mut load, 1);
    load.frame();
    assert_eq!(load.card(0).1, own, "the hovered plot is as it was");
    assert_ne!(load.card(1).1, peer, "the other plot changed size");
    shown_on_both(&load);
}

/// A move that comes between a window's resize and its frame is made over
/// the plot as it was: the frame hides it on both charts.
#[test]
fn a_shared_hover_made_before_a_resize_s_frame_hides_on_every_chart() {
    let mut load = shared_board(|s| s);
    load.resize(700, 480);
    load.move_to(load.over(3));
    load.frame();
    hidden_on_both(&mut load);
}

/// The chart whose plot made the shared hover unmounts under a still
/// pointer, its place taken by one over other data: its state is gone, and
/// a readout that paints then hides the hover. Once the window has told the
/// old plot that the pointer left, both charts show the same.
#[test]
fn a_shared_hover_goes_with_the_chart_that_made_it() {
    let mut load = shared_board(|s| s);
    load.hover_on(3);
    shown_on_both(&load);
    load.pick(2);
    load.frame();
    let cards = |load: &ChartLoad| (0..2).filter(|&i| load.card(i).0.is_some()).count();
    assert_eq!(
        cards(&load),
        1,
        "the other chart keeps its card for this frame: a state's removal marks no reader (F-1334)"
    );
    load.write(1, |c| c.set_one(3, 1, amount(3, 1) + 500));
    load.frame();
    assert_eq!(cards(&load), 0, "it hides it when it next paints");
    load.phases_mut().rehover(std::time::Instant::now());
    load.frame();
    assert_eq!(load.shared_hover().at, None, "the old plot was told");
    assert_eq!(cards(&load), 0);
}

/// The second chart makes the shared hover, over the first one's category:
/// both show it, and both hide it when the second's plot gets narrower.
#[test]
fn the_second_chart_makes_a_shared_hover_as_the_first_does() {
    let mut load = shared_board(|s| s);
    let at = load.over(3);
    let below = load.card(1).1;
    load.hover_on(3);
    let made_by_first = load.shared_hover();
    // The second chart stands under the first, as wide.
    let down = load.off(1)[1] - load.off(0)[1];
    load.move_to([at[0], at[1] + down]);
    load.frame();
    shown_on_both(&load);
    assert_ne!(load.shared_hover(), made_by_first, "another chart's");
    assert_eq!(load.shared_hover().at.map(|h| h.index), Some(3));
    raise_100_times(&mut load, 1);
    load.frame();
    assert_ne!(load.card(1).1, below, "its plot changed size");
    hidden_on_both(&mut load);
}

/// The data under a still pointer loses its last category: both charts hide
/// the hover in that frame, over whatever category it was.
#[test]
fn a_shared_hover_hides_on_every_chart_when_a_category_goes() {
    let mut load = shared_board(|s| s);
    load.hover_on(3);
    shown_on_both(&load);
    load.write(0, |c| {
        let kept = board_cats(11, 8);
        let changed = *c != kept;
        *c = kept;
        changed
    });
    load.frame();
    hidden_on_both(&mut load);
}

/// A shared hover shows on a chart of another size: the second chart's
/// amounts are 100 times the first's, so its value axis is wider and its
/// plot narrower. Both hide it when the plot it was made over changes under
/// a still pointer.
#[test]
fn a_shared_hover_shows_on_charts_of_another_size() {
    let shape = Shape {
        shared: true,
        ..Shape::board(2)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    raise_100_times(&mut load, 1);
    load.frame();
    let (first, second) = (load.card(0).1, load.card(1).1);
    assert!(first[0] > second[0], "plots {first:?} and {second:?}");
    load.hover_on(3);
    let (card, [w, _]) = load.card(1);
    let [x0, _, x1, _] = card.expect("the second chart shows the hover");
    let slot = w / 12.0;
    assert!(
        x0 >= 4.0 * slot - 1.0 || x1 <= 3.0 * slot + 1.0,
        "beside category 3's slot: {card:?}, {w} wide"
    );
    assert!(load.band_records(1) > 0);
    // A resize under the still pointer.
    load.resize(700, 480);
    load.frame();
    hidden_on_both(&mut load);
}

/// A move up one stacked bar, across each of its segments and past its
/// top, repaints nothing: the card lists every stack either way. The cell
/// keeps the stack under the pointer, for the app.
#[test]
fn a_move_up_one_bar_repaints_nothing() {
    for shared in [false, true] {
        let shape = Shape {
            shared,
            ..Shape::bars(12, 8)
        };
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        load.hover_on(3);
        let [x, bottom] = load.over(3);
        let top = load.plot()[1] + 2.0;
        let mut under = Vec::new();
        let steps = ((bottom - top) / 4.0) as u16;
        for y in (0..=steps).map(|i| bottom - 4.0 * f32::from(i)) {
            load.move_to([x, y]);
            let v = load.frame();
            assert_eq!(v.lane(MEASURE), 0, "{shared}, {y}: no measure");
            assert_eq!(v.lane(PAINT), 0, "{shared}, {y}: no repaint");
            assert_eq!(load.delta().segments().len(), 0, "{shared}, {y}");
            if shared {
                under.push(load.shared_hover().at.and_then(|h| h.series));
            }
        }
        if shared {
            under.dedup();
            let want: Vec<Option<u32>> = (0..8).map(Some).chain([None]).collect();
            assert_eq!(under, want, "the cell follows the segment");
        }
    }
}

/// The swatch of a card over one stack shown, with over and under, takes
/// its bar's colour, over the target and under it: on one stack, and on
/// eight with seven hidden.
#[test]
fn a_one_stack_over_under_card_shows_the_bar_s_colour() {
    let one = Shape {
        target: Some(1),
        over_under: true,
        ..Shape::bars(12, 1)
    };
    let eight = Shape {
        legend: Some(Legend::toggles()),
        ..Shape { stacks: 8, ..one }
    };
    for shape in [one, eight] {
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        if shape.stacks == 8 {
            for k in 1..8 {
                load.click(load.toggles()[k]);
                load.frame();
            }
            assert_eq!(bars_in(&load, 0).len(), 1, "one stack shown");
        }
        // Category 2's target under its first stack, category 5's over it.
        load.write(1, |t| {
            t.set_one(2, 0, amount(2, 0) - 5_000) | t.set_one(5, 0, amount(5, 0) + 5_000)
        });
        load.frame();
        let mut inks = Vec::new();
        for cat in [2, 5] {
            load.hover_on(cat);
            let bars = bars_in(&load, cat);
            assert_eq!(bars.len(), 1, "{}: one bar", shape.stacks);
            let swatches: Vec<QuadRec> = (shapes_of(&load, READOUT).0)
                .into_iter()
                .filter(swatch)
                .collect();
            assert_eq!(swatches.len(), 1, "{}: one line", shape.stacks);
            assert_eq!(
                swatches[0].fill(),
                bars[0].fill(),
                "{}: {cat}",
                shape.stacks
            );
            inks.push(bars[0].fill());
        }
        assert_ne!(inks[0], inks[1], "{}: over and under", shape.stacks);
    }
}

/// Past eight shown stacks the card shows how many more, then the rule
/// and the total of every shown stack.
#[test]
fn more_than_eight_stacks_show_how_many_more() {
    each_scale(more_than_eight_stacks_show_how_many_more_at);
}

fn more_than_eight_stacks_show_how_many_more_at(scale: f32) {
    let shape = Shape::bars(12, 10).at(scale);
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(2);
    load.hover_on(3);
    let mut fresh = ChartLoad::new(&THEME, fonts(), shape, None);
    fresh.hover_on(3);
    assert_eq!(drawn(&load), drawn(&fresh), "as a fresh mount");
    let (quads, lines) = shapes_of(&load, READOUT);
    assert_eq!(quads.iter().filter(|q| swatch(q)).count(), 8, "8 lines");
    assert_eq!(lines.len(), 1, "the rule");
    let rule = lines[0].ab[1];
    let glyphs = readout_glyphs(&load);
    let rows = |above: bool| {
        let mut ys: Vec<f32> = (glyphs.iter())
            .filter(|g| (g[1] < rule) == above)
            .map(|g| g[1])
            .collect();
        ys.sort_by(f32::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        ys
    };
    assert_eq!(rows(false).len(), 1, "the total alone under the rule");
    let last = *rows(true).last().expect("rows above the rule");
    let more = (glyphs.iter())
        .filter(|g| g[1] < rule && (g[1] - last).abs() < 0.5)
        .count();
    assert_eq!(more, 2, "`+2` just above the rule");
}

/// A stack the legend hides leaves the card, which then lists the shown
/// stacks in their bars' colours, as a fresh mount does; a click picks the
/// bar where it now sits, and on a grouped chart the hidden stack's empty
/// slot picks nothing.
#[test]
fn a_hidden_stack_leaves_the_card_and_the_pick() {
    each_scale(a_hidden_stack_leaves_the_card_and_the_pick_at);
}

fn a_hidden_stack_leaves_the_card_and_the_pick_at(scale: f32) {
    // Tall enough for a 2-row wrapped 8-stack legend plus all 7 remaining card lines.
    let shape = Shape {
        pick: true,
        legend: Some(Legend::toggles()),
        size: (640, 300),
        fill: true,
        ..Shape::bars(12, 8).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(3);
    load.click(load.toggles()[2]);
    load.frame();
    load.hover_on(3);
    let mut fresh = ChartLoad::new(&THEME, fonts(), shape, None);
    fresh.click(fresh.toggles()[2]);
    fresh.frame();
    fresh.hover_on(3);
    assert_eq!(drawn(&load), drawn(&fresh), "as a fresh mount");
    let bars = bars_in(&load, 3);
    assert_eq!(bars.len(), 7);
    let swatches: Vec<_> = (shapes_of(&load, READOUT).0.iter())
        .filter(|q| swatch(q))
        .map(QuadRec::fill)
        .collect();
    let inks: Vec<_> = bars.iter().map(QuadRec::fill).collect();
    assert_eq!(swatches, inks, "7 lines, in the shown bars' colours");
    // The third bar up is stack 3's now.
    let [px, py, _, _] = load.plot();
    let [x0, y0, x1, y1] = bars[2].rect;
    load.click([px + (x0 + x1) / 2.0, py + (y0 + y1) / 2.0]);
    load.frame();
    assert_eq!(load.picked(), Some(Pick { cat: 3, stack: 3 }));
    // Grouped, the hidden stack keeps its slot, empty.
    let grouped = Shape {
        stack: Stack::Grouped,
        ..shape
    };
    let mut load = ChartLoad::new(&THEME, fonts(), grouped, None);
    load.click(load.toggles()[2]);
    load.frame();
    let [px, py, _, _] = load.plot();
    let bars = bars_in(&load, 3);
    assert_eq!(bars.len(), 7);
    // Between stack 1's bar and stack 3's, at stack 1's mid-height: stack
    // 2's taller bar would stand there.
    let [_, y0, x1, y1] = bars[1].rect;
    let x = f32::midpoint(x1, bars[2].rect[0]);
    load.click([px + x, py + f32::midpoint(y0, y1)]);
    load.frame();
    assert_eq!(load.picked(), None, "an empty slot picks nothing");
}

/// On a narrow plot where the card fits beside a middle slot on neither side,
/// the card sits along the value axis inside the plot, clear of the hovered
/// category's bars, with fewer stacks where it must. Where that would leave
/// it less than half of them it is whole, over the bars' end.
#[test]
fn a_narrow_plot_s_card_clears_the_bars_or_keeps_every_stack() {
    each_scale(a_narrow_plot_s_card_clears_the_bars_or_keeps_every_stack_at);
}

fn a_narrow_plot_s_card_clears_the_bars_or_keeps_every_stack_at(scale: f32) {
    let mut shortened = 0;
    for height in [240, 320] {
        let shape = Shape {
            size: (260, height),
            fill: true,
            ..Shape::bars(6, 8).at(scale)
        };
        let data = board_cats(6, 8);
        let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
        for cat in 0..shape.cats {
            load.hover_on(cat);
            let (card, [w, h]) = load.card(0);
            let [x0, y0, x1, y1] = card.unwrap_or_else(|| panic!("cat {cat}: no card"));
            assert!(
                x0 >= 0.0 && y0 >= 0.0 && x1 <= w + 0.01 && y1 <= h + 0.01,
                "cat {cat}: card {card:?} outside {w}x{h}"
            );
            let bars = bars_in(&load, cat);
            assert!(!bars.is_empty(), "cat {cat}: no bars");
            let covers = bars.iter().any(|bar| {
                let [bx0, by0, bx1, by1] = bar.rect;
                x0 < bx1 && x1 > bx0 && y0 < by1 && y1 > by0
            });
            let listed = (shapes_of(&load, READOUT).0.iter())
                .filter(|q| swatch(q))
                .count();
            assert!(listed >= 4, "cat {cat} in {w}x{h}: {listed} of 8 stacks");
            assert!(
                !covers || listed == 8,
                "cat {cat} in {w}x{h}: card {card:?} covers its bars and lists {listed}"
            );
            shortened += usize::from(listed < 8);
        }
    }
    assert!(shortened > 0, "a card is shortened to clear its bars");
}

/// On a horizontal chart a card that fits neither under nor over its
/// category's slot, nor past its bars, lists fewer stacks, down to half of
/// them, and stands beside the slot: on the board, whatever the category, it
/// is inside the plot and covers none of its bars.
#[test]
fn a_horizontal_chart_s_card_covers_no_bar() {
    each_scale(a_horizontal_chart_s_card_covers_no_bar_at);
}

fn a_horizontal_chart_s_card_covers_no_bar_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        ..Shape::bars(12, 8).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    let mut shortened = 0;
    for cat in 0..shape.cats {
        load.hover_on(cat);
        let (card, [w, h]) = load.card(0);
        let [x0, y0, x1, y1] = card.unwrap_or_else(|| panic!("cat {cat}: no card"));
        assert!(
            x0 >= 0.0 && y0 >= 0.0 && x1 <= w + 0.01 && y1 <= h + 0.01,
            "cat {cat}: card {card:?} outside {w}x{h}"
        );
        let bars = bars_in_axis(&load, cat, true);
        assert_eq!(bars.len(), 8, "cat {cat}: its bars");
        for bar in bars {
            let [bx0, by0, bx1, by1] = bar.rect;
            assert!(
                x1 <= bx0 || x0 >= bx1 || y1 <= by0 || y0 >= by1,
                "cat {cat}: card {card:?} covers bar {:?}",
                bar.rect
            );
        }
        let listed = (shapes_of(&load, READOUT).0.iter())
            .filter(|q| swatch(q))
            .count();
        assert!(listed >= 4, "cat {cat}: at least half its stacks");
        shortened += usize::from(listed < 8);
    }
    assert!(shortened > 0, "a long bar shortens its card");
}

/// Where the room beside a horizontal chart's slot would leave a card less
/// than half its stacks, the card stays whole: a long bar between two others
/// still shows each amount and their total.
#[test]
fn a_horizontal_card_keeps_its_stacks_where_there_is_little_room() {
    each_scale(a_horizontal_card_keeps_its_stacks_where_there_is_little_room_at);
}

fn a_horizontal_card_keeps_its_stacks_where_there_is_little_room_at(scale: f32) {
    let shape = Shape {
        horizontal: true,
        ..Shape::bars(3, 2).at(scale)
    };
    let mut data = board_cats(3, 2);
    for k in 0..2 {
        data.set_one(1, k, 10 * amount(1, k));
    }
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    for cat in 0..3 {
        load.hover_on(cat);
        let (quads, lines) = shapes_of(&load, READOUT);
        let listed = quads.iter().filter(|q| swatch(q)).count();
        assert_eq!(
            (listed, lines.len()),
            (2, 1),
            "cat {cat}: both, and a total"
        );
        let (card, [w, h]) = load.card(0);
        let [x0, y0, x1, y1] = card.expect("a card");
        assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= w + 0.01 && y1 <= h + 0.01);
    }
}

/// A category with no bar, on a plot too narrow for the card beside a slot,
/// keeps every line: there is no bar to clear. (Half this plot's height holds
/// a card of half the stacks, so a bar taken to stand there would shorten
/// it.)
#[test]
fn a_category_with_no_bar_keeps_every_line_of_its_card() {
    each_scale(a_category_with_no_bar_keeps_every_line_of_its_card_at);
}

fn a_category_with_no_bar_keeps_every_line_of_its_card_at(scale: f32) {
    let shape = Shape {
        size: (260, 320),
        fill: true,
        ..Shape::bars(6, 8).at(scale)
    };
    let mut data = board_cats(6, 8);
    for k in 0..8 {
        data.set_one(3, k, 0);
    }
    let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
    load.hover_on(3);
    let listed = (shapes_of(&load, READOUT).0.iter())
        .filter(|q| swatch(q))
        .count();
    assert_eq!(listed, 8);
}

/// A plot shorter than a card of one row lights the hovered slot and draws
/// no card.
#[test]
fn a_plot_shorter_than_a_row_lights_its_slot_alone() {
    each_scale(a_plot_shorter_than_a_row_lights_its_slot_alone_at);
}

fn a_plot_shorter_than_a_row_lights_its_slot_alone_at(scale: f32) {
    let shape = Shape {
        size: (640, 40),
        fill: true,
        ..Shape::bars(12, 2).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    load.hover_on(3);
    let (card, [_, h]) = load.card(0);
    assert!(h > 0.0 && h < 20.0, "a plot {h} points tall");
    assert_eq!(card, None);
    assert_eq!(load.band_records(0), 1, "the slot");
}

/// As the window gets shorter the card stays whole while the plot holds it,
/// and gives up stacks from the first height at which it is one row too
/// tall: it never stands past the plot, nor lists fewer than would fit.
#[test]
fn a_card_one_row_too_tall_is_shortened() {
    each_scale(a_card_one_row_too_tall_is_shortened_at);
}

fn a_card_one_row_too_tall_is_shortened_at(scale: f32) {
    let shown = |height: u32| {
        let shape = Shape {
            size: (640, height),
            fill: true,
            ..Shape::bars(12, 8).at(scale)
        };
        let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
        load.hover_on(3);
        let (card, [_, h]) = load.card(0);
        let [_, y0, _, y1] = card.unwrap_or_else(|| panic!("{height}: no card"));
        assert!(y0 >= 0.0 && y1 <= h + 0.01, "{height}: {card:?} past {h}");
        let quads = shapes_of(&load, READOUT).0;
        let tops: Vec<f32> = (quads.iter().filter(|q| swatch(q)))
            .map(|q| q.rect[1])
            .collect();
        (tops.len(), y1 - y0, tops[1] - tops[0], h)
    };
    let (listed, whole, pitch, _) = shown(400);
    assert_eq!(listed, 8, "a tall plot holds them all");
    let mut one_too_tall = 0;
    for height in (180..=260).step_by(5) {
        let (listed, tall, _, plot) = shown(height);
        if whole <= plot {
            assert_eq!(listed, 8, "{height}: a card {whole} tall in {plot}");
        } else {
            assert!(listed < 8, "{height}: a card {whole} tall in {plot}");
            assert!(tall + pitch > plot, "{height}: room for a line more");
            one_too_tall += usize::from(whole - plot <= pitch);
        }
    }
    assert!(one_too_tall > 0, "no plot one row too short");
}

/// On a short plot where all eight stacks cannot fit, the card stays inside
/// the plot, caps its listed stacks to the available height, shows `+n` for
/// the omitted stacks above the rule, and keeps the total below it.
#[test]
fn a_short_plot_caps_card_lines_and_counts_the_rest() {
    each_scale(a_short_plot_caps_card_lines_and_counts_the_rest_at);
}

fn a_short_plot_caps_card_lines_and_counts_the_rest_at(scale: f32) {
    let shape = Shape {
        size: (640, 150),
        fill: true,
        ..Shape::bars(12, 8).at(scale)
    };
    let mut load = ChartLoad::new(&THEME, fonts(), shape, None);
    for cat in 0..shape.cats {
        load.hover_on(cat);
        let (card, [w, h]) = load.card(0);
        let [x0, y0, x1, y1] = card.unwrap_or_else(|| panic!("cat {cat}: no card"));
        assert!(
            x0 >= 0.0 && y0 >= 0.0 && x1 <= w + 0.01 && y1 <= h + 0.01,
            "cat {cat}: card {card:?} overflows {w}x{h}"
        );
        let (quads, lines) = shapes_of(&load, READOUT);
        let swatches = quads.iter().filter(|q| swatch(q)).count();
        assert!(
            swatches < 8,
            "cat {cat}: short plot ({h} pt) should cap below 8 stacks, got {swatches}"
        );
        assert_eq!(lines.len(), 1, "cat {cat}: total rule");
        // As many as fit: one more line would pass the plot.
        let mut tops = quads.iter().filter(|q| swatch(q)).map(|q| q.rect[1]);
        let pitch = -tops.next().expect("a stack") + tops.next().expect("two stacks");
        assert!(y1 - y0 + pitch > h, "cat {cat}: room for a line more");
        let rule = lines[0].ab[1];
        let glyphs = readout_glyphs(&load);
        let rows = |above: bool| {
            let mut ys: Vec<f32> = glyphs
                .iter()
                .filter(|g| (g[1] < rule) == above)
                .map(|g| g[1])
                .collect();
            ys.sort_by(f32::total_cmp);
            ys.dedup_by(|a, b| (*a - *b).abs() < 0.5);
            ys
        };
        assert_eq!(rows(false).len(), 1, "cat {cat}: total row under rule");
        // Header + swatches + `+n` row above the rule.
        let above = rows(true);
        assert_eq!(
            above.len(),
            1 + swatches + 1,
            "cat {cat}: header + {swatches} lines + `+n` row above rule"
        );
        let last = *above.last().expect("`+n` row");
        let more_glyphs = glyphs
            .iter()
            .filter(|g| g[1] < rule && (g[1] - last).abs() < 0.5)
            .count();
        assert_eq!(
            more_glyphs,
            1 + (8 - swatches).to_string().len(),
            "cat {cat}: `+{}` glyphs",
            8 - swatches
        );
    }
}

/// An all-negative category centres its card on the bars' far end away from
/// zero (the bottom upright, the left horizontal), rather than on the zero
/// line.
#[test]
fn an_all_negative_category_centres_the_card_on_its_bars_far_end() {
    each_scale(an_all_negative_category_centres_the_card_on_its_bars_far_end_at);
}

fn an_all_negative_category_centres_the_card_on_its_bars_far_end_at(scale: f32) {
    let cats: Vec<CatLabel> = (1..=6)
        .map(|m| CatLabel::Month(kui_chart::Month::new(2026, m).unwrap()))
        .collect();
    let stacks = [CatLabel::text("A"), CatLabel::text("B")];
    // Cat 2 is all-negative at -40,000 total; cat 0 reaches +80,000 and cat 5
    // reaches -80,000 so cat 2's far end sits comfortably inside the plot.
    let minor = [
        40_000, 40_000, // cat 0: +800
        20_000, 10_000, // cat 1: +300
        -25_000, -15_000, // cat 2: -400 (all negative, un-clamped)
        15_000, 15_000, // cat 3: +300
        -10_000, -10_000, // cat 4: -200
        -40_000, -40_000, // cat 5: -800
    ];
    let mut data = Cats::with_capacity(6, 2);
    data.set_from(&cats, &stacks, &minor, 2);

    for horizontal in [false, true] {
        let shape = Shape {
            horizontal,
            size: (640, 320),
            fill: true,
            ..Shape::bars(6, 2).at(scale)
        };
        let mut load = ChartLoad::with_data(&THEME, fonts(), shape, None, &data);
        load.hover_on(2);
        let (card, [w, h]) = load.card(0);
        let [x0, y0, x1, y1] = card.expect("a card");
        let bars = bars_in_axis(&load, 2, horizontal);
        assert_eq!(bars.len(), 2, "two negative bars");
        if horizontal {
            let far = bars.iter().map(|b| b.rect[0]).fold(f32::INFINITY, f32::min);
            let zero = bars
                .iter()
                .map(|b| b.rect[2])
                .fold(f32::NEG_INFINITY, f32::max);
            let mid = f32::midpoint(x0, x1);
            assert!(
                (zero - far) > 20.0,
                "non-trivial negative bar: {far}..{zero}"
            );
            assert!(
                (mid - far).abs() <= 1.0,
                "horizontal card {card:?} (mid {mid}) not centred on far {far} (zero {zero}) in {w}x{h}"
            );
        } else {
            let zero = bars.iter().map(|b| b.rect[1]).fold(f32::INFINITY, f32::min);
            let far = bars
                .iter()
                .map(|b| b.rect[3])
                .fold(f32::NEG_INFINITY, f32::max);
            let mid = f32::midpoint(y0, y1);
            assert!(
                (far - zero) > 20.0,
                "non-trivial negative bar: {zero}..{far}"
            );
            assert!(
                (mid - far).abs() <= 1.0,
                "upright card {card:?} (mid {mid}) not centred on far {far} (zero {zero}) in {w}x{h}"
            );
        }
    }
}

/// Like [`bars_in`], supporting both upright and horizontal charts.
fn bars_in_axis(load: &ChartLoad, cat: usize, horizontal: bool) -> Vec<QuadRec> {
    let [px, py, w, h] = load.plot();
    let quads = shapes_of(load, PLOT).0;
    let cross = if horizontal { h } else { w };
    let slot = cross / load.shape().cats as f32;
    let within = cat as f32 * slot..(cat + 1) as f32 * slot;
    quads
        .into_iter()
        .skip(1)
        .map(|mut q| {
            let [x0, y0, x1, y1] = q.rect;
            q.rect = [x0 - px, y0 - py, x1 - px, y1 - py];
            q
        })
        .filter(|q| {
            let mid = if horizontal {
                f32::midpoint(q.rect[1], q.rect[3])
            } else {
                f32::midpoint(q.rect[0], q.rect[2])
            };
            within.contains(&mid)
        })
        .collect()
}

/// The first chart's node of kind number `kind`: its quads and its lines,
/// in its plot.
fn shapes_of(load: &ChartLoad, kind: u16) -> (Vec<QuadRec>, Vec<LineRec>) {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    load.phases().replay(&mut delta);
    let nodes = load.phases().nodes();
    let (mut quads, mut lines) = (Vec::new(), Vec::new());
    for write in delta.segments() {
        let of_kind = nodes.node_at(write.id.index()).is_some_and(|n| {
            n.kind().catalog() == CatalogId::CHART && u16::from(n.kind().local()) == kind
        });
        if !of_kind {
            continue;
        }
        for run in delta.runs_of(write) {
            if let Some(q) = delta.run_records::<QuadRec>(run) {
                quads.extend_from_slice(q);
            }
            if let Some(l) = delta.run_records::<LineRec>(run) {
                lines.extend_from_slice(l);
            }
        }
        break;
    }
    (quads, lines)
}

/// The first chart's bars in category `cat`'s slot, in its plot, in the
/// order they are drawn (each stack's in turn). The plot is no segment root,
/// so its records stand in the window: its background, drawn first over the
/// whole plot, is checked against [`ChartLoad::plot`].
fn bars_in(load: &ChartLoad, cat: usize) -> Vec<QuadRec> {
    let [px, py, w, h] = load.plot();
    let quads = shapes_of(load, PLOT).0;
    let background = [px, py, px + w, py + h];
    assert!(
        (quads[0].rect.iter().zip(background)).all(|(a, b)| (a - b).abs() < 0.5),
        "the plot's background first: {:?}, the plot {background:?}",
        quads[0].rect
    );
    let slot = w / load.shape().cats as f32;
    let within = cat as f32 * slot..(cat + 1) as f32 * slot;
    (quads.into_iter().skip(1))
        .map(|mut q| {
            let [x0, y0, x1, y1] = q.rect;
            q.rect = [x0 - px, y0 - py, x1 - px, y1 - py];
            q
        })
        .filter(|q| within.contains(&f32::midpoint(q.rect[0], q.rect[2])))
        .collect()
}

/// Whether `quad` is a card line's swatch: 8 points square.
fn swatch(quad: &QuadRec) -> bool {
    let [x0, y0, x1, y1] = quad.rect;
    ((x1 - x0) - 8.0).abs() < 0.01 && ((y1 - y0) - 8.0).abs() < 0.01
}

/// Writes `v` to `cell`.
fn set<T: PartialEq>(cell: &mut Local<T>, marks: &mut Marks, v: T) {
    let _ = cell.set(marks, v);
}
