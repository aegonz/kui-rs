//! The fed table's timing frames (`kui_table::ab`) hold their own gates:
//! every step asserts them, so a few steps each at 100,000 rows (and the
//! scroll at 1,000,000) run them here, with what the steps leave out: each
//! row in view shows its key's newest row, and each step paints at least
//! what it moved. The paints print with `--nocapture`.

use std::sync::Arc;

use kui_table::ab::{
    CrossingLoad, Drag, DragLoad, FedArrowLoad, FedResizeLoad, FedScrollLoad, FedSelectLoad,
    FlingLoad, PinnedDragLoad, PinnedScrollLoad, ResortLoad, TicksLoad, TotalsFilterLoad,
};

/// The rows the 30-row scenes show.
const SCENE_ROWS: u64 = 30;

#[test]
fn fed_frames_hold_their_gates() {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || {
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ))
    };
    for drag in [Drag::Random, Drag::Cold, Drag::Text] {
        let mut load = DragLoad::new(theme, fonts(), 100_000, drag);
        let paints: Vec<u64> = (0..12)
            .map(|_| {
                let paints = load.step();
                load.assert_shown();
                paints
            })
            .collect();
        eprintln!("{drag:?} drag paints {paints:?}");
        // A drag's step lands far from the last: every row in view is new.
        assert!(
            paints.iter().all(|&p| p >= SCENE_ROWS),
            "{drag:?}: every step paints the rows in view: {paints:?}"
        );
        // To the end, where the rows from the base are fewer than Rows'
        // body and a rebase changes its height, within it, and out again:
        // each step checks its measures.
        for f in [1.0, 0.92, 0.5] {
            let _ = load.step_to(f);
            load.assert_shown();
        }
    }
    // At 102,000 rows the rows from the bases near the end are 12,288,
    // 11,888 and 7,792: the move into 11,888 changes Rows' height and not
    // its selection and hover nodes' box (12,288 rows both), so only Rows
    // and its parent measure. Each step checks its measures.
    let mut load = DragLoad::new(theme, fonts(), 102_000, Drag::Random);
    for i in (700..=1_000).chain((700..1_000).rev()) {
        let _ = load.step_to(f64::from(i) / 1_000.0);
    }
    load.assert_shown();
    assert!(
        load.height_only_moves() > 0,
        "the sweep changes Rows' height and not the box"
    );
    let mut fling = FlingLoad::new(theme, fonts());
    let paints: Vec<u64> = (0..300)
        .map(|i| {
            let paints = fling.step();
            if i % 25 == 0 {
                fling.assert_shown();
            }
            paints
        })
        .collect();
    eprintln!("fling paints (first 12) {:?}", &paints[..12]);
    // At 20,000 pt/s a frame brings rows in: the slots that show them paint.
    assert!(
        paints[..12].iter().all(|&p| p > 0),
        "a fast fling frame paints its new rows: {paints:?}"
    );
    let mut ticks = TicksLoad::new(theme, fonts());
    let paints: Vec<u64> = (0..12)
        .map(|_| {
            let paints = ticks.step();
            ticks.assert_shown();
            paints
        })
        .collect();
    eprintln!("ticks paints {paints:?}");
    // Two ticked rows in view leave it: the slots that show the rows coming
    // in paint, at least.
    assert!(
        paints.iter().all(|&p| p >= 2),
        "a tick frame paints the rows it brings in: {paints:?}"
    );
    // The same ticks on a source that keeps the cursor's row in a cell of
    // its own paint the same, and copy nothing: no drained row is the
    // cursor's.
    let mut cell = TicksLoad::with_cursor_cell(theme, fonts());
    let copies = kui_table::testing::cursor_copies();
    let cell_paints: Vec<u64> = (0..12)
        .map(|_| {
            let paints = cell.step();
            cell.assert_shown();
            paints
        })
        .collect();
    assert_eq!(cell_paints, paints, "the cursor's cell paints nothing");
    assert_eq!(
        kui_table::testing::cursor_copies(),
        copies,
        "a tick of another row copies nothing"
    );
    // The cursor on a ticking row: its row leaves the view and comes back
    // by turns, so each frame copies it into its cell, and the cell holds
    // the row each step wrote.
    let mut ticking = TicksLoad::with_cursor_ticking(theme, fonts());
    let mut per_step = Vec::with_capacity(12);
    for _ in 0..12 {
        let before = kui_table::testing::cursor_copies();
        let _ = ticking.step();
        ticking.assert_shown();
        per_step.push(kui_table::testing::cursor_copies() - before);
    }
    eprintln!("ticking cursor copies a step {per_step:?}");
    assert!(
        per_step.iter().all(|&n| (1..=2).contains(&n)),
        "a ticking cursor's row is copied once or twice a frame: {per_step:?}"
    );
    let mut resort = ResortLoad::new(theme, fonts());
    let paints: Vec<u64> = (0..6)
        .map(|_| {
            let paints = resort.step();
            resort.assert_shown();
            paints
        })
        .collect();
    eprintln!("resort paints {paints:?}");
    assert!(
        paints.iter().all(|&p| p >= SCENE_ROWS),
        "a re-sort repaints the rows in view: {paints:?}"
    );
    let mut scroll = FedScrollLoad::new(theme, fonts());
    let props: Vec<u64> = (0..6)
        .map(|_| {
            let props = scroll.step();
            scroll.assert_shown();
            props
        })
        .collect();
    eprintln!("scroll in the window, Props {props:?}");
    // Past both ends of the walk and back: each step asserts its one Paint.
    let mut arrow = FedArrowLoad::new(theme, fonts());
    for _ in 0..12 {
        assert_eq!(arrow.step(), 1, "an arrow repaints the selection node");
        arrow.assert_shown();
    }
}

/// A table that pins its first column, split: a sideways wheel moves its
/// three ports and paints nothing, a thumb drag paints both halves of each
/// row it brings in, and a crossing rebuilds each way. A filter's apply
/// repaints a totals row with the filter's sums. Each step asserts its own
/// gates; the counts print with `--nocapture`.
#[test]
fn pinned_and_totals_frames_hold_their_gates() {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || Arc::new(kui_text::testing::plex_sans());
    let mut scroll = PinnedScrollLoad::new(theme, fonts());
    for _ in 0..6 {
        assert_eq!(scroll.step(), 3, "the three ports' Props");
        scroll.assert_shown();
    }
    let mut drag = PinnedDragLoad::new(theme, fonts());
    let paints: Vec<u64> = (0..12)
        .map(|_| {
            let paints = drag.step();
            drag.assert_shown();
            paints
        })
        .collect();
    eprintln!("pinned drag paints {paints:?}");
    assert!(
        paints.iter().all(|&p| p >= 2 * SCENE_ROWS),
        "a pinned drag paints both halves of the rows in view: {paints:?}"
    );
    let mut crossing = CrossingLoad::new(theme, fonts());
    let builds: Vec<u64> = (0..3).map(|_| crossing.step()).collect();
    eprintln!("crossing pair builds {builds:?}");
    let mut filter = TotalsFilterLoad::new(theme, fonts());
    let paints: Vec<u64> = (0..6)
        .map(|_| {
            let paints = filter.step();
            filter.assert_shown();
            paints
        })
        .collect();
    eprintln!("totals filter paints {paints:?}");
}

/// A Shift-click across 100,000 rows of a multi-select fed table
/// (`table/select_range_100k`) selects every row from the first to it and
/// repaints Rows' fills and the selection and hover nodes, no slot's look:
/// each step asserts no Build, Measure, Place or Props.
#[test]
fn a_shift_click_across_100k_rows_repaints_no_row() {
    let theme = &kui_theme_rubber::THEME;
    let mut load = FedSelectLoad::new(theme, rubber_fonts());
    let paints: Vec<u64> = (0..8)
        .map(|_| {
            let paints = load.step();
            load.assert_shown();
            paints
        })
        .collect();
    eprintln!("Shift-click paints {paints:?}");
    assert!(
        paints.iter().all(|&p| p == 3),
        "Rows, the selection node and the hover node: {paints:?}"
    );
}

/// Test 33 (design 1.5 §9): each frame of a column resize drag on a fed
/// table over 100,000 rows builds nothing, and lays out and paints the
/// head, the realized slots and the few nodes between them, never the
/// rows; the rows in view show their keys' rows and the column follows
/// the drag. Each step asserts it.
#[test]
fn resize_is_window_bounded() {
    let theme = &kui_theme_rubber::THEME;
    let mut load = FedResizeLoad::new(theme, rubber_fonts());
    let paints: Vec<u64> = (0..40)
        .map(|_| {
            let paints = load.step();
            load.assert_shown();
            paints
        })
        .collect();
    eprintln!("resize drag paints {paints:?}");
}

/// Test 33's cost (design 1.5 §9): a resize drag frame's instructions on
/// the frame's thread are the same at 1,000 and 100,000 rows, within 10 %,
/// so nothing in the frame walks the order (a walk of 100,000 keys costs
/// several times the band). The visits above cannot see a walk; the
/// thread's instruction counter can.
#[cfg(target_os = "macos")]
#[test]
fn resize_cost_does_not_grow_with_the_rows() {
    use kui_counters::cpu::CpuReading;
    let theme = &kui_theme_rubber::THEME;
    let per_frame = |count: u32| {
        let mut load = FedResizeLoad::rows(theme, rubber_fonts(), count);
        // A full turn of the drag's widths, so every shape is cached.
        for _ in 0..30 {
            let _ = load.step();
        }
        let start = CpuReading::start();
        for _ in 0..90 {
            std::hint::black_box(load.step());
        }
        CpuReading::end().since(start).thread_instructions / 90
    };
    let small = per_frame(1_000);
    let large = per_frame(100_000);
    eprintln!("resize drag: {small} instructions a frame at 1,000 rows, {large} at 100,000");
    assert!(small > 0, "control: the counter reads");
    assert!(
        large * 10 <= small * 11,
        "a frame at 100,000 rows costs {large}, at 1,000 rows {small}: more than 10 % more"
    );
}

/// Plex Sans with the rubber theme's icon sets, the fonts the theme's
/// icons draw from.
fn rubber_fonts() -> Arc<kui_text::FontLibrary> {
    Arc::new(
        kui_text::FontLibrary::builder()
            .system_fonts(kui_text::SystemFonts::None)
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(kui_text::testing::PLEX_SANS_FAMILY)
            .icon_sets(kui_theme_rubber::RUBBER_GLYPHS.sets())
            .build(),
    )
}
