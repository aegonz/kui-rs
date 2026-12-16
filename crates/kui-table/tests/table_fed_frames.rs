//! The fed table's timing frames (`kui_table::ab`) hold their own gates:
//! every step asserts them, so a few steps each at 100,000 rows (and the
//! scroll at 1,000,000) run them here, with what the steps leave out: each
//! row in view shows its key's newest row, and each step paints at least
//! what it moved. The paints print with `--nocapture`.

use std::sync::Arc;

use kui_table::ab::{
    Drag, DragLoad, FedArrowLoad, FedScrollLoad, FlingLoad, ResortLoad, TicksLoad,
};

/// The rows the 30-row scenes show.
const SCENE_ROWS: u64 = 30;

#[test]
fn fed_frames_hold_their_gates() {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || Arc::new(kui_text::testing::plex_sans());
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
