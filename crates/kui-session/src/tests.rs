//! The crate's tests: placement matching and fitting, the file's entry by
//! entry load, and the launch marker, each test in a folder of its own.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use kui_persist::{Access, Flushed, Opened, ReadOnly, StoreOptions};
use serde_json::{Value, json};

use kui_types::Remembered;

use crate::{
    DisplaySetKey, LastLaunch, MARKER, Matched, Placements, Rect, SavedPlacement, ScreenFacts,
    SessionFile, Size, WindowSession, WindowState, open, resolve,
};

/// A folder of its own for one test, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(test: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kui-session-{test}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

const NO_MIN: Size = Size { w: 0.0, h: 0.0 };
const NO_MAX: Size = Size {
    w: f64::INFINITY,
    h: f64::INFINITY,
};

/// A display: its UUID (none when empty), vendor, model, serial and name,
/// and its visible frame, which has a menu bar 25 points tall above it and
/// no Dock.
fn screen(uuid: &str, ids: (u32, u32, u32), name: &str, visible: Rect) -> ScreenFacts {
    ScreenFacts {
        uuid: (!uuid.is_empty()).then(|| uuid.to_owned()),
        vendor: ids.0,
        model: ids.1,
        serial: ids.2,
        name: name.to_owned(),
        scale: 2.0,
        bounds: rect(visible.x, visible.y - 25.0, visible.w, visible.h + 25.0),
        visible,
        main: false,
    }
}

fn laptop() -> ScreenFacts {
    ScreenFacts {
        main: true,
        bounds: rect(0.0, 0.0, 1512.0, 982.0),
        ..screen(
            "LAPTOP",
            (1552, 41_234, 0),
            "Built-in",
            rect(0.0, 38.0, 1512.0, 944.0),
        )
    }
}

fn dell() -> ScreenFacts {
    screen(
        "DELL",
        (4268, 41_000, 77),
        "DELL U2723",
        rect(1512.0, 25.0, 2560.0, 1415.0),
    )
}

/// One window on `screens[on]` at the global `frame`, recorded for that
/// display set.
fn placed(screens: &[ScreenFacts], on: usize, frame: Rect) -> Placements {
    let mut placements = Placements::default();
    placements.record(
        DisplaySetKey::of(screens),
        SavedPlacement::capture(&screens[on], frame, frame, WindowState::Normal),
    );
    placements
}

/// The saved display is found by UUID, then vendor, model and serial, then
/// the one display of its vendor and model, then the one of its name, then
/// the main display; two identical monitors with no serial stay apart only
/// by UUID.
#[test]
fn resolve_display_chain() {
    let twin = |uuid: &str, x: f64| screen(uuid, (16, 9, 0), "Twin", rect(x, 0.0, 1920.0, 1055.0));
    let saved_on =
        |saved: ScreenFacts| placed(&[laptop(), saved], 1, rect(2000.0, 100.0, 800.0, 600.0));
    let matched = |placements: &Placements, screens: &[ScreenFacts]| {
        let resolved = resolve(placements, screens, NO_MIN, NO_MAX).expect("a placement");
        (resolved.screen, resolved.matched)
    };

    // Saved on the right twin: found by its UUID wherever it now is.
    let placements = saved_on(twin("B", 3432.0));
    let now = [laptop(), twin("A", 3432.0), twin("B", 1512.0)];
    assert_eq!(matched(&placements, &now), (2, Matched::Uuid));
    // Without its UUID: two of that model, none of that name alone: main.
    let placements = saved_on(twin("", 3432.0));
    let now = [twin("", 1512.0), twin("", 3432.0), laptop()];
    assert_eq!(matched(&placements, &now), (2, Matched::Main));
    // One of them: that model.
    assert_eq!(
        matched(&placements, &[laptop(), twin("", 1512.0)]),
        (1, Matched::Model)
    );
    // A serial: the same vendor, model and serial, beside another of its model.
    let placements = saved_on(screen("", (4268, 41_000, 77), "DELL", dell().visible));
    let now = [
        screen("", (4268, 41_000, 12), "DELL", dell().visible),
        laptop(),
        screen("", (4268, 41_000, 77), "DELL", dell().visible),
    ];
    assert_eq!(matched(&placements, &now), (2, Matched::Serial));
    // A new UUID and model, the same name: that name.
    let placements = saved_on(screen("OLD", (1, 1, 0), "Studio", dell().visible));
    let now = [laptop(), screen("NEW", (2, 2, 0), "Studio", dell().visible)];
    assert_eq!(matched(&placements, &now), (1, Matched::Name));
    // Nothing alike: the main display, wherever it is listed.
    let now = [dell(), laptop()];
    assert_eq!(matched(&placements, &now), (1, Matched::Main));
    // None flagged main: the first listed.
    assert_eq!(
        matched(&placements, &[dell(), twin("A", 0.0)]),
        (0, Matched::Main)
    );

    // Two monitors that report one serial for every unit: the serial names
    // neither, and neither does their model or name.
    let same = |x: f64| screen("", (4268, 41_000, 1), "DELL", rect(x, 0.0, 2560.0, 1415.0));
    let placements = saved_on(same(3432.0));
    assert_eq!(
        matched(&placements, &[laptop(), same(1512.0), same(4072.0)]),
        (0, Matched::Main)
    );
    // A display that reports no vendor and model is not found by them, and
    // one with no name is not found by its name.
    let anonymous = |name: &str| screen("", (0, 0, 0), name, dell().visible);
    let placements = saved_on(anonymous("Generic"));
    assert_eq!(
        matched(&placements, &[laptop(), anonymous("Other")]),
        (0, Matched::Main)
    );
    let placements = saved_on(anonymous(""));
    let unnamed = screen("", (5, 5, 0), "", dell().visible);
    assert_eq!(
        matched(&placements, &[laptop(), unnamed]),
        (0, Matched::Main)
    );

    // No display, or no placement: nothing to resolve.
    assert!(resolve(&placements, &[], NO_MIN, NO_MAX).is_none());
    assert!(resolve(&Placements::default(), &[laptop()], NO_MIN, NO_MAX).is_none());
}

/// A frame saved on a 5K display that is gone opens inside the main
/// display's visible frame, shrunk to fit, never below the minimum size.
#[test]
fn resolve_fallback_clamps() {
    let five_k = screen(
        "5K",
        (1552, 44_000, 9),
        "Studio Display",
        rect(1512.0, 25.0, 2560.0 * 2.0, 2800.0),
    );
    let placements = placed(&[laptop(), five_k], 1, rect(1600.0, 200.0, 4000.0, 2400.0));
    let only = [ScreenFacts {
        main: true,
        ..screen("MAIN", (1, 2, 3), "Main", rect(0.0, 25.0, 1440.0, 875.0))
    }];

    let resolved = resolve(&placements, &only, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(resolved.matched, Matched::Main);
    assert_eq!(resolved.frame, rect(0.0, 25.0, 1440.0, 875.0));
    assert_eq!(resolved.restore, resolved.frame);

    let min = Size {
        w: 1600.0,
        h: 400.0,
    };
    let resolved = resolve(&placements, &only, min, NO_MAX).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(0.0, 25.0, 1600.0, 875.0),
        "the minimum size"
    );
}

/// A frame is kept relative to its display: a new arrangement of the
/// displays keeps the window's place on its display. A window parked
/// partly off an edge comes back inside the visible frame, to the nearest
/// edges, its size kept: on its display at the same size as at another
/// resolution.
#[test]
fn relative_to_the_display() {
    let screens = [laptop(), dell()];
    let placements = placed(&screens, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    let saved = placements
        .for_set(&DisplaySetKey::of(&screens))
        .expect("saved");
    assert_eq!(
        saved.frame,
        rect(100.0, 125.0, 1180.0, 788.0),
        "stored relative"
    );

    // The DELL now sits left of the laptop.
    let moved = [
        ScreenFacts {
            bounds: rect(-2560.0, 0.0, 2560.0, 1440.0),
            visible: rect(-2560.0, 25.0, 2560.0, 1415.0),
            ..dell()
        },
        laptop(),
    ];
    let resolved = resolve(&placements, &moved, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!((resolved.screen, resolved.matched), (0, Matched::Uuid));
    assert_eq!(resolved.frame, rect(-2460.0, 125.0, 1180.0, 788.0));

    // Parked partly off the right edge and the bottom: inside, against
    // both.
    let parked = placed(&screens, 1, rect(3712.0, 925.0, 1180.0, 788.0));
    let resolved = resolve(&parked, &screens, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(
            1512.0 + 2560.0 - 1180.0,
            25.0 + 1415.0 - 788.0,
            1180.0,
            788.0
        )
    );
    // At another resolution too.
    let coarser = [
        laptop(),
        ScreenFacts {
            bounds: rect(1512.0, 0.0, 1920.0, 1080.0),
            visible: rect(1512.0, 25.0, 1920.0, 1055.0),
            ..dell()
        },
    ];
    let resolved = resolve(&parked, &coarser, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1512.0 + 740.0, 25.0 + 267.0, 1180.0, 788.0)
    );
    let off = placed(
        &screens,
        1,
        rect(1512.0 + 2550.0, 25.0 - 10.0, 1180.0, 788.0),
    );
    let resolved = resolve(&off, &screens, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1512.0 + 2560.0 - 1180.0, 25.0, 1180.0, 788.0)
    );
    // Off the left side and below the bottom: inside, against the left
    // edge and the bottom.
    let low = placed(
        &screens,
        1,
        rect(1512.0 - 1170.0, 25.0 + 1415.0, 1180.0, 788.0),
    );
    let resolved = resolve(&low, &screens, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1512.0, 25.0 + 1415.0 - 788.0, 1180.0, 788.0)
    );
    // A minimum size larger than the frame saved: grown, in place.
    let small = placed(&screens, 1, rect(1612.0, 125.0, 800.0, 600.0));
    let min = Size {
        w: 1000.0,
        h: 700.0,
    };
    let resolved = resolve(&small, &screens, min, NO_MAX).expect("a placement");
    assert_eq!(resolved.frame, rect(1612.0, 125.0, 1000.0, 700.0));
}

/// The side of its display a Dock is on.
#[derive(Clone, Copy)]
enum Side {
    Left,
    Right,
    Bottom,
}

/// The visible frame of a display whose whole frame is `bounds`, with a
/// Dock `across` points at `side` and a menu bar `bar` points tall.
const fn visible_of(bounds: Rect, side: Side, across: f64, bar: f64) -> Rect {
    let (x, y) = (bounds.x, bounds.y + bar);
    let (w, h) = (bounds.w, bounds.h - bar);
    match side {
        Side::Left => rect(x + across, y, w - across, h),
        Side::Right => rect(x, y, w - across, h),
        Side::Bottom => rect(x, y, w, h - across),
    }
}

/// The laptop and the DELL, with a Dock `across` points at the DELL's
/// `side` and a menu bar `bar` points tall.
fn docked_at(side: Side, across: f64, bar: f64) -> [ScreenFacts; 2] {
    let dell = dell();
    [
        laptop(),
        ScreenFacts {
            visible: visible_of(dell.bounds, side, across, bar),
            ..dell
        },
    ]
}

/// Where a window saved at `frame` on the second of `saved` opens on `now`.
fn reopened(saved: &[ScreenFacts], frame: Rect, now: &[ScreenFacts]) -> Rect {
    let placements = placed(saved, 1, frame);
    let resolved = resolve(&placements, now, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!((resolved.screen, resolved.matched), (1, Matched::Uuid));
    resolved.frame
}

/// The Dock takes a point more or less from launch to launch, as an app's
/// icon joins it: a window against its side opens where it was, and one as
/// tall as it may be above it opens a point shorter. Under a taller menu
/// bar the title bar is just below it, the window shorter by as much; a
/// window lower down opens where it was.
#[test]
fn a_dock_that_grew_a_point_keeps_the_window_inside() {
    let tall = rect(1512.0, 25.0, 1280.0, 1335.0);
    assert_eq!(
        reopened(
            &docked_at(Side::Bottom, 80.0, 25.0),
            tall,
            &docked_at(Side::Bottom, 81.0, 25.0)
        ),
        rect(tall.x, tall.y, tall.w, tall.h - 1.0),
        "a point of the Dock's at the bottom left the window under it"
    );
    let beside = rect(1583.0, 25.0, 1200.0, 800.0);
    assert_eq!(
        reopened(
            &docked_at(Side::Left, 71.0, 25.0),
            beside,
            &docked_at(Side::Left, 70.0, 25.0)
        ),
        beside,
        "a point of the Dock's at the side moved the window"
    );
    assert_eq!(
        reopened(
            &docked_at(Side::Bottom, 80.0, 25.0),
            tall,
            &docked_at(Side::Bottom, 80.0, 38.0)
        ),
        rect(tall.x, 38.0, tall.w, tall.h - 13.0),
        "the title bar is not just below the menu bar"
    );
    let lower = rect(1612.0, 300.0, 1180.0, 788.0);
    assert_eq!(
        reopened(
            &docked_at(Side::Bottom, 80.0, 25.0),
            lower,
            &docked_at(Side::Bottom, 80.0, 38.0)
        ),
        lower,
        "a taller menu bar moved a window below it"
    );
}

/// The Dock went from the bottom to the left side: a window that filled
/// the width narrows to the part the Dock leaves, and one parked partly off
/// the right edge and the bottom comes back inside.
#[test]
fn a_dock_at_another_side_keeps_the_window_inside() {
    let cases = [
        (
            rect(1512.0, 25.0, 2560.0, 1335.0),
            rect(1512.0 + 80.0, 25.0, 2560.0 - 80.0, 1335.0),
        ),
        (
            rect(3712.0, 925.0, 1180.0, 788.0),
            rect(
                1512.0 + 2560.0 - 1180.0,
                25.0 + 1415.0 - 788.0,
                1180.0,
                788.0,
            ),
        ),
    ];
    for (frame, want) in cases {
        assert_eq!(
            reopened(
                &docked_at(Side::Bottom, 80.0, 25.0),
                frame,
                &docked_at(Side::Left, 80.0, 25.0)
            ),
            want,
            "the Dock at another side left the window outside"
        );
    }
}

/// A window parked off the left or the right edge comes back inside,
/// beside a Dock now at that side.
#[test]
fn a_side_dock_keeps_a_parked_window_beside_it() {
    let bottom = docked_at(Side::Bottom, 80.0, 25.0);
    let off_left = rect(1512.0 + 40.0 - 1180.0, 125.0, 1180.0, 788.0);
    let off_right = rect(1512.0 + 2560.0 - 40.0, 125.0, 1180.0, 788.0);
    assert_eq!(
        reopened(&bottom, off_left, &docked_at(Side::Left, 80.0, 25.0)),
        rect(1512.0 + 80.0, 125.0, 1180.0, 788.0),
        "parked off the left: not beside a Dock at the left"
    );
    assert_eq!(
        reopened(&bottom, off_right, &docked_at(Side::Left, 80.0, 25.0)),
        rect(1512.0 + 2560.0 - 1180.0, 125.0, 1180.0, 788.0),
        "parked off the right: not against the right edge"
    );
    assert_eq!(
        reopened(&bottom, off_right, &docked_at(Side::Right, 80.0, 25.0)),
        rect(1512.0 + 2560.0 - 80.0 - 1180.0, 125.0, 1180.0, 788.0),
        "parked off the right: not beside a Dock at the right"
    );
}

/// At another resolution a window comes back inside the visible frame, a
/// Dock at either side left out.
#[test]
fn another_resolution_keeps_the_window_beside_a_side_dock() {
    let saved = docked_at(Side::Bottom, 80.0, 25.0);
    let coarser = |side| {
        let bounds = rect(1512.0, 0.0, 1920.0, 1080.0);
        [
            laptop(),
            ScreenFacts {
                bounds,
                visible: visible_of(bounds, side, 80.0, 25.0),
                ..dell()
            },
        ]
    };
    let at_left = rect(1512.0, 125.0, 1180.0, 788.0);
    assert_eq!(
        reopened(&saved, at_left, &coarser(Side::Left)),
        rect(1512.0 + 80.0, 125.0, 1180.0, 788.0),
        "under a Dock at the left"
    );
    let at_right = rect(1512.0 + 2560.0 - 1180.0, 125.0, 1180.0, 788.0);
    assert_eq!(
        reopened(&saved, at_right, &coarser(Side::Right)),
        rect(1512.0 + 1920.0 - 80.0 - 1180.0, 125.0, 1180.0, 788.0),
        "under a Dock at the right"
    );
}

/// A window that opens narrower or shorter than its saved frame (not
/// resizable, at its own size, or under a lower maximum) keeps its own
/// frame inside the visible frame, on its display as on another.
#[test]
fn a_narrower_window_opens_inside() {
    let screens = [laptop(), dell()];
    let fixed = Size { w: 600.0, h: 400.0 };
    let parked = placed(
        &screens,
        1,
        rect(1512.0 + 50.0 - 900.0, 125.0, 900.0, 600.0),
    );
    let resolved = resolve(&parked, &screens, fixed, fixed).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1512.0, 125.0, 600.0, 400.0),
        "not inside its display"
    );
    let only = [ScreenFacts {
        main: true,
        ..screen("MAIN", (1, 2, 3), "Main", rect(0.0, 25.0, 1440.0, 875.0))
    }];
    let resolved = resolve(&parked, &only, NO_MIN, fixed).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(0.0, 125.0, 600.0, 400.0),
        "larger than the maximum on another display"
    );
}

/// Undocked (the laptop alone) the window opens on the laptop; moved there,
/// that placement is kept for the laptop alone; docked again, the window
/// returns to the external display at its frame there.
#[test]
fn display_set_placement() {
    let docked = [laptop(), dell()];
    let at_desk = rect(1712.0, 225.0, 1180.0, 788.0);
    let mut placements = placed(&docked, 1, at_desk);

    let undocked = [laptop()];
    let resolved = resolve(&placements, &undocked, NO_MIN, NO_MAX).expect("the newest placement");
    assert_eq!((resolved.screen, resolved.matched), (0, Matched::Main));
    let on_the_go = rect(40.0, 70.0, 900.0, 600.0);
    placements.record(
        DisplaySetKey::of(&undocked),
        SavedPlacement::capture(&undocked[0], on_the_go, on_the_go, WindowState::Zoomed),
    );

    let resolved = resolve(&placements, &docked, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!((resolved.screen, resolved.matched), (1, Matched::Uuid));
    assert_eq!(resolved.frame, at_desk);
    assert_eq!(resolved.state, WindowState::Normal);
    let resolved = resolve(&placements, &undocked, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(
        (resolved.frame, resolved.state),
        (on_the_go, WindowState::Zoomed)
    );
    // The arrangement's order is not part of the set.
    assert_eq!(
        DisplaySetKey::of(&docked),
        DisplaySetKey::of(&[dell(), laptop()])
    );
}

/// At most eight display sets are kept: recording a ninth drops the one
/// whose placement is oldest, and a set recorded again is the newest.
#[test]
fn eight_display_sets_the_newest_kept() {
    let mut placements = Placements::default();
    let most = u32::try_from(Placements::MAX_SETS).expect("a small number");
    assert_eq!(most, 8);
    let sets: Vec<Vec<ScreenFacts>> = (0..=most)
        .map(|n| {
            vec![
                laptop(),
                screen(&format!("D{n}"), (9, n, 0), "D", dell().visible),
            ]
        })
        .collect();
    let frame = rect(1600.0, 100.0, 800.0, 600.0);
    for set in &sets[..Placements::MAX_SETS] {
        placements.record(
            DisplaySetKey::of(set),
            SavedPlacement::capture(&set[1], frame, frame, WindowState::Normal),
        );
    }
    // The first set again, then one more: the second set goes.
    let newest = &sets[Placements::MAX_SETS];
    for set in [&sets[0], newest] {
        placements.record(
            DisplaySetKey::of(set),
            SavedPlacement::capture(&set[1], frame, frame, WindowState::Normal),
        );
    }
    let gone: Vec<usize> = (0..sets.len())
        .filter(|&n| !placements.sets.contains_key(&DisplaySetKey::of(&sets[n])))
        .collect();
    assert_eq!(gone, [1]);
    assert_eq!(placements.last, Some(DisplaySetKey::of(newest)));
}

/// A frame that cannot be a window's (huge, or not a number in an edited
/// file) is clamped like a fallback, never restored as it is.
#[test]
fn a_frame_too_large_is_clamped() {
    let screens = [laptop(), dell()];
    let mut placements = placed(&screens, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    let key = DisplaySetKey::of(&screens);
    placements.sets.get_mut(&key).expect("saved").frame = rect(1e30, 5.0, 1e30, 600.0);
    let resolved = resolve(&placements, &screens, NO_MIN, NO_MAX).expect("a placement");
    assert_eq!(resolved.frame, rect(1512.0, 25.0, 2560.0, 600.0));
}

/// A `last` that names a set the load skipped falls back to the newest
/// placement; a `used` an edited file left at its largest renumbers the
/// sets instead of overflowing; a placement whose numbers could not be read
/// back is not recorded, and a scale that is not a number is saved as 1.
#[test]
fn placements_from_an_edited_file() {
    let docked = [laptop(), dell()];
    let undocked = [laptop()];
    let mut placements = placed(&docked, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    let on_the_go = rect(40.0, 70.0, 900.0, 600.0);
    placements.record(
        DisplaySetKey::of(&undocked),
        SavedPlacement::capture(&undocked[0], on_the_go, on_the_go, WindowState::Normal),
    );
    placements.last = Some(DisplaySetKey::from("gone".to_owned()));
    let elsewhere = [dell()];
    let resolved = resolve(&placements, &elsewhere, NO_MIN, NO_MAX).expect("the newest");
    assert_eq!(resolved.matched, Matched::Main);
    assert_eq!(resolved.frame, rect(1512.0 + 40.0, 70.0, 900.0, 600.0));

    let docked_key = DisplaySetKey::of(&docked);
    placements.sets.get_mut(&docked_key).expect("saved").used = u64::MAX;
    let frame = rect(1612.0, 125.0, 1180.0, 788.0);
    placements.record(
        DisplaySetKey::of(&elsewhere),
        SavedPlacement::capture(&elsewhere[0], frame, frame, WindowState::Normal),
    );
    let used: Vec<(String, u64)> = placements
        .sets
        .iter()
        .map(|(key, p)| (key.as_str().to_owned(), p.used))
        .collect();
    let mut by_use = used.clone();
    by_use.sort_by_key(|(_, used)| *used);
    assert_eq!(
        by_use
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        [
            DisplaySetKey::of(&undocked).as_str(),
            docked_key.as_str(),
            DisplaySetKey::of(&elsewhere).as_str()
        ],
        "{used:?}"
    );
    assert_eq!(by_use.last().map(|(_, used)| *used), Some(3));

    let before = placements.clone();
    let nan = rect(f64::NAN, 0.0, 800.0, 600.0);
    placements.record(
        DisplaySetKey::of(&undocked),
        SavedPlacement::capture(&undocked[0], nan, on_the_go, WindowState::Normal),
    );
    assert_eq!(placements, before, "not recorded");
    let odd = ScreenFacts {
        scale: f64::NAN,
        ..laptop()
    };
    let captured = SavedPlacement::capture(&odd, on_the_go, on_the_go, WindowState::Normal);
    assert!((captured.display.scale - 1.0).abs() < f64::EPSILON);

    let broken = [ScreenFacts {
        visible: rect(f64::NAN, 38.0, 1512.0, 944.0),
        ..laptop()
    }];
    let placements = placed(&broken, 0, on_the_go);
    assert_eq!(
        resolve(&placements, &broken, NO_MIN, NO_MAX),
        None,
        "a NaN screen"
    );
}

/// A display set saved by a build that kept frames from the visible
/// frame's top-left (`visible`, no `size`) is skipped: its frames are not
/// read as frames from the display's own.
#[test]
fn a_set_saved_from_the_visible_frame_is_skipped() {
    let mut data = a_session();
    let key = data["windows"]["main"]["placements"]["last"].clone();
    let key = key.as_str().expect("a key").to_owned();
    let display = &mut data["windows"]["main"]["placements"]["sets"][&key]["display"];
    display["visible"] = display["size"].take();
    display.as_object_mut().expect("a display").remove("size");
    let file: SessionFile = serde_json::from_value(data).expect("loads");
    let main = file.window("main").expect("main");
    assert!(main.placements.sets.is_empty(), "an old set was read");
}

/// The session file as a store's file holds it.
fn session_json(data: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "kui_persist": 1,
        "name": "session",
        "version": 1,
        "written_unix": 1_765_310_000,
        "data": data,
    }))
    .expect("JSON")
}

fn saved_data(dir: &Path) -> Value {
    let bytes = fs::read(dir.join("session.json")).expect("the session file");
    serde_json::from_slice::<Value>(&bytes).expect("JSON")["data"].clone()
}

fn options() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_hours(1),
        ceiling: Duration::from_hours(1),
        ..StoreOptions::default()
    }
}

fn a_session() -> Value {
    let screens = [laptop(), dell()];
    let placements = placed(&screens, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    json!({
        "windows": {
            "main": {
                "placements": placements,
                "epoch": 0,
                "remember": { "ledger.split": 0.28, "ledger.tab": 2 },
            },
            "inspector": {
                "placements": { "sets": {} },
                "epoch": 3,
                "remember": { "inspector.open": true },
            },
        },
        "order": ["main", "inspector"],
    })
}

/// A file with a second role loads under a build that opens one window,
/// and saving the first role's change keeps the second as it was.
#[test]
fn session_keyed_by_role() {
    let dir = TempDir::new("roles");
    fs::create_dir_all(dir.path()).expect("the folder");
    fs::write(dir.path().join("session.json"), session_json(&a_session())).expect("plant");
    let session = open(dir.path(), options()).expect("open");
    assert_eq!(session.opened, Opened::Loaded);
    session.store.update(|file| {
        file.window_mut("main")
            .remember
            .insert("ledger.split".to_owned(), json!(0.5));
    });
    assert_eq!(session.store.flush(Duration::from_secs(10)), Flushed::Saved);
    let saved = saved_data(dir.path());
    assert_eq!(
        saved["windows"]["inspector"],
        a_session()["windows"]["inspector"]
    );
    assert_eq!(
        saved["windows"]["main"]["remember"]["ledger.split"],
        json!(0.5)
    );
    assert_eq!(saved["order"], json!(["main", "inspector"]));
}

/// A window, a display set, a role in the order or a remembered value that
/// does not parse is skipped, not the whole file; fields this build does
/// not know are kept, at every level, and written back.
#[test]
fn entries_load_one_by_one_and_unknown_fields_stay() {
    let mut data = a_session();
    let key = data["windows"]["main"]["placements"]["last"].clone();
    let key = key.as_str().expect("a key").to_owned();
    let main = &mut data["windows"]["main"];
    main["remember"]["bad.text"] = json!("words");
    main["remember"]["bad.row"] = json!({ "row": -1, "within": 0.5 });
    main["remember"]["ledger.list"] = json!({ "row": 1200, "within": 3.5 });
    main["placements"]["sets"]["broken"] = json!({ "frame": "wide" });
    main["placements"]["sets"][&key]["display"]["hdr"] = json!(true);
    main["placements"]["sets"][&key]["tiled"] = json!("left");
    main["placements"]["pinned"] = json!(1);
    main["tabs"] = json!(["a"]);
    data["windows"]["broken"] = json!(7);
    data["order"] = json!(["main", 5, "inspector"]);
    data["spaces"] = json!({ "main": 2 });

    let file: SessionFile = serde_json::from_value(data.clone()).expect("loads");
    let main = file.window("main").expect("main");
    let remembered: Vec<&str> = main.remember.keys().map(String::as_str).collect();
    assert_eq!(remembered, ["ledger.list", "ledger.split", "ledger.tab"]);
    assert_eq!(main.placements.sets.len(), 1);
    assert!(file.window("broken").is_none());
    assert_eq!(file.order, ["main", "inspector"]);

    let written = serde_json::to_value(&file).expect("serializes");
    let kept = [
        "/spaces",
        "/windows/main/tabs",
        "/windows/main/placements/pinned",
        &format!("/windows/main/placements/sets/{key}/tiled"),
        &format!("/windows/main/placements/sets/{key}/display/hdr"),
    ];
    for path in &kept {
        assert_eq!(written.pointer(path), data.pointer(path), "{path}");
    }

    // The window moves on the same display: its set's placement is
    // recorded again, and keeps what this build does not know.
    let mut file = file;
    let screens = [laptop(), dell()];
    let moved = rect(1700.0, 200.0, 1180.0, 788.0);
    let main = file.window_mut("main");
    main.placements.record(
        DisplaySetKey::of(&screens),
        SavedPlacement::capture(&screens[1], moved, moved, WindowState::Normal),
    );
    let written = serde_json::to_value(&file).expect("serializes");
    for path in &kept {
        assert_eq!(written.pointer(path), data.pointer(path), "{path}");
    }
    assert_eq!(file.order, ["main", "inspector"], "a known role added once");
    file.window_mut("palette");
    file.window_mut("palette");
    assert_eq!(file.order, ["main", "inspector", "palette"]);

    // A state this build does not know keeps the set, as a normal window.
    let mut data = a_session();
    data["windows"]["main"]["placements"]["sets"][&key]["state"] = json!("tiled_left");
    let file: SessionFile = serde_json::from_value(data).expect("loads");
    let main = file.window("main").expect("main");
    let placement = main.placements.sets.values().next().expect("kept");
    assert_eq!(placement.state, WindowState::Normal);
}

/// A launch that finds the last launch's marker sets that session aside
/// (and its backup) and starts from the defaults; the marker it makes is
/// removed when its restore finishes, and the next launch loads.
#[test]
fn a_launch_that_died_while_restoring_starts_from_defaults() {
    let dir = TempDir::new("marker");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    fs::write(file("session.json"), session_json(&a_session())).expect("plant");
    fs::write(file("session.json.bak"), session_json(&a_session())).expect("plant");
    fs::write(file(MARKER), b"").expect("the last launch's marker");

    let opens = kui_persist::opens_on_this_thread();
    let mut session = open(dir.path(), options()).expect("open");
    assert_eq!(
        kui_persist::opens_on_this_thread() - opens,
        1,
        "the store was opened again to set the session aside"
    );
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    // What the one open loaded, set aside since: the value is the default.
    assert_eq!(session.opened, Opened::Loaded);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert!(file("session.json.bad").exists() && file("session.json.bak.bad").exists());
    assert!(!file("session.json").exists() && !file("session.json.bak").exists());
    assert!(session.marker.is_none(), "made by the open");
    session.arm();
    let marker = session.marker.expect("this launch's marker");
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"defaults\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(file(MARKER))
            .expect("marker")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    session.store.update(|f| f.window_mut("main").epoch = 4);
    assert_eq!(session.store.flush(Duration::from_secs(10)), Flushed::Saved);
    marker.finish().expect("remove the marker");
    assert!(!file(MARKER).exists());
    drop(session.store);

    let mut session = open(dir.path(), options()).expect("open again");
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert_eq!(session.opened, Opened::Loaded);
    assert_eq!(
        session.store.read(|f| f.window("main").map(|w| w.epoch)),
        Some(4)
    );
    assert!(!file(MARKER).exists(), "made by the open");
    session.arm();
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"restoring\n");
    session.marker.expect("a marker").finish().expect("finish");
}

/// Two launches that die while restoring, one after the other: the session
/// the first set aside stays set aside, since the second started from the
/// defaults and its own state goes to `.discarded`, not over it.
#[test]
fn two_launches_that_died_keep_the_session_set_aside() {
    let dir = TempDir::new("twice");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    let original = session_json(&a_session());
    fs::write(file("session.json"), &original).expect("plant");
    fs::write(file(MARKER), b"restoring\n").expect("the last launch's marker");

    let mut session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    session.arm();
    session.store.update(|f| f.window_mut("main").epoch = 9);
    assert_eq!(session.store.flush(Duration::from_secs(10)), Flushed::Saved);
    // This launch dies too: its marker stays.
    drop(session);
    assert!(file(MARKER).exists());

    let mut session = open(dir.path(), options()).expect("open after two");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert_eq!(fs::read(file("session.json.bad")).expect("kept"), original);
    assert!(!file("session.json").exists());
    let discarded: Value = serde_json::from_slice(
        &fs::read(file("session.json.discarded")).expect("moved, not deleted"),
    )
    .expect("JSON");
    assert_eq!(discarded["data"]["windows"]["main"]["epoch"], 9);
    session.arm();
    session.marker.expect("a marker").finish().expect("finish");
}

/// A session that cannot be set aside is loaded and not used; a backup
/// alone is set aside too.
#[test]
fn a_session_that_cannot_be_set_aside_is_not_used() {
    let dir = TempDir::new("stuck");
    fs::create_dir_all(dir.path().join("session.json.bad/in")).expect("a folder in the way");
    let file = |name: &str| dir.path().join(name);
    fs::write(file("session.json"), session_json(&a_session())).expect("plant");
    fs::write(file(MARKER), b"").expect("the last launch's marker");
    let mut session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert!(file("session.json").exists(), "the rename was refused");
    assert_eq!(fs::read(file(MARKER)).expect("kept"), b"", "kept as found");
    session.arm();
    // The file still holds the session that died: not one to discard.
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"restoring\n");
    session.marker.expect("a marker").finish().expect("finish");
    drop(session.store);

    let dir = TempDir::new("backup");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    fs::write(file("session.json.bak"), session_json(&a_session())).expect("plant");
    fs::write(file(MARKER), b"").expect("the last launch's marker");
    let mut session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert!(file("session.json.bak.bad").exists() && !file("session.json.bak").exists());
    session.arm();
    session.marker.expect("a marker").finish().expect("finish");
}

/// A launch whose session could not be set aside keeps the marker as it
/// found it: if it dies, before it arms or after (its default unsaved or
/// saved), the next launch is told the last one died and tries again, so
/// the session that died is never restored, and never moved to
/// `.discarded` (the marker says the file holds a loaded session).
#[test]
fn a_session_that_cannot_be_set_aside_keeps_the_marker() {
    let dir = TempDir::new("stuck-marker");
    fs::create_dir_all(dir.path().join("session.json.bad/in")).expect("a folder in the way");
    let file = |name: &str| dir.path().join(name);
    let original = session_json(&a_session());
    fs::write(file("session.json"), &original).expect("plant");
    fs::write(file(MARKER), b"restoring\n").expect("the last launch's marker");

    let session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert_eq!(
        fs::read(file(MARKER)).ok().as_deref(),
        Some(&b"restoring\n"[..]),
        "removed though its session was not put away"
    );
    // Dies before it arms.
    drop(session);

    let mut session = open(dir.path(), options()).expect("open after one");
    assert_eq!(
        session.last_launch,
        LastLaunch::DiedRestoring,
        "the session that died was restored"
    );
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    session.arm();
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"restoring\n");
    // Dies after it arms (its store saves the default on the way out).
    drop(session);

    let mut session = open(dir.path(), options()).expect("open after two");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    let kept = ["session.json", "session.json.bak", "session.json.bak.bad"]
        .iter()
        .any(|name| fs::read(file(name)).is_ok_and(|bytes| bytes == original));
    assert!(kept, "the session that died is gone");
    assert!(!file("session.json.discarded").exists());
    session.arm();
    session.marker.expect("a marker").finish().expect("finish");
}

/// A second instance (another process holds the folder) opens the session
/// read-only and leaves the folder as it found it: the marker, the file
/// and its backup stay, and it makes no marker of its own.
#[test]
fn a_second_instance_leaves_the_marker() {
    let dir = TempDir::new("second");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    fs::write(file("session.json"), session_json(&a_session())).expect("plant");
    fs::write(file(MARKER), b"").expect("the first instance's marker");
    let other = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file(".kui-persist.lock"))
        .expect("the lock file");
    other.try_lock().expect("take the lock as another instance");

    let mut session = open(dir.path(), options()).expect("open");
    assert_eq!(
        session.store.access(),
        Access::ReadOnly(ReadOnly::OtherInstance)
    );
    assert_eq!(session.last_launch, LastLaunch::Restored);
    session.arm();
    assert!(session.marker.is_none());
    assert_eq!(
        fs::read(file(MARKER)).expect("marker"),
        b"",
        "left as it was"
    );
    assert_eq!(session.opened, Opened::Loaded);
    assert!(file(MARKER).exists() && file("session.json").exists());
    assert!(!file("session.json.bad").exists());
}

/// A store that saves without the folder's lock (a volume with no file
/// locks) makes this launch's marker but does not act on one it finds,
/// which may be another instance's: the session loads and stays in place,
/// and the marker it makes says the session was loaded. A folder in the
/// lock file's place stands in for such a volume: the lock file cannot be
/// opened, so the lock fails for a reason other than another instance
/// holding it, as kui-persist's own `lock_error_opens_writer` sets it up.
#[test]
fn an_unlocked_store_makes_its_marker_and_acts_on_none() {
    let dir = TempDir::new("unlocked");
    let file = |name: &str| dir.path().join(name);
    fs::create_dir_all(file(".kui-persist.lock")).expect("a folder where the lock goes");
    let original = session_json(&a_session());
    fs::write(file("session.json"), &original).expect("plant");
    fs::write(file(MARKER), b"").expect("a marker this launch did not make");

    let mut session = open(dir.path(), options()).expect("open");
    assert!(
        matches!(session.store.access(), Access::Unlocked(_)),
        "{:?}",
        session.store.access()
    );
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert_eq!(session.opened, Opened::Loaded);
    assert_ne!(session.store.read(Clone::clone), SessionFile::default());
    assert_eq!(fs::read(file("session.json")).expect("in place"), original);
    assert!(!file("session.json.bad").exists());
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"", "not acted on");
    session.arm();
    let marker = session.marker.expect("this launch's marker");
    assert_eq!(fs::read(file(MARKER)).expect("marker"), b"restoring\n");
    marker.finish().expect("finish");
    assert!(!file(MARKER).exists());
}

/// The open reads the last marker but makes none: a launch that dies
/// between the open and [`crate::Session::arm`] (in the app's own launch
/// code) leaves no marker, and the next launch restores. `arm` makes the
/// marker once.
#[test]
fn the_open_does_not_arm_the_marker() {
    let dir = TempDir::new("unarmed");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    fs::write(file("session.json"), session_json(&a_session())).expect("plant");

    let session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert!(session.marker.is_none() && !file(MARKER).exists());
    // This launch dies before it arms.
    drop(session);

    let mut session = open(dir.path(), options()).expect("open again");
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert_eq!(session.opened, Opened::Loaded);
    assert!(file("session.json").exists() && !file("session.json.bad").exists());
    session.arm();
    let marker = session.marker.take().expect("this launch's marker");
    fs::remove_file(file(MARKER)).expect("gone");
    session.arm();
    assert!(
        session.marker.is_none() && !file(MARKER).exists(),
        "armed twice"
    );
    marker.finish().expect("finish");
}

/// A launch that finds a marker removes it once acted on: if it then
/// dies before it arms (it restored nothing), the next launch is not told
/// the last one died, and the session set aside before stays.
#[test]
fn a_launch_that_dies_before_it_arms_is_not_blamed() {
    let dir = TempDir::new("died-unarmed");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = |name: &str| dir.path().join(name);
    let original = session_json(&a_session());
    fs::write(file("session.json"), &original).expect("plant");
    fs::write(file(MARKER), b"restoring\n").expect("the last launch's marker");

    let session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert!(!file(MARKER).exists(), "the marker acted on stays");
    // Dies before it arms.
    drop(session);

    let mut session = open(dir.path(), options()).expect("open after");
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert_eq!(fs::read(file("session.json.bad")).expect("kept"), original);
    session.arm();
    session.marker.expect("a marker").finish().expect("finish");
}

/// A remembered value's entry name is its key for sub-index 0 and
/// `key/<sub>` otherwise; a name spelled any other way (`a/0`, a leading
/// zero, a second `/`, no key) is skipped, and the last claim a value has
/// none of reads as 0.
#[test]
fn remembered_values_read_by_name() {
    let window: WindowSession = serde_json::from_value(json!({
        "remember": {
            "a": 0.28, "a/1": 120, "a/0": 5, "a/01": 6, "b/x": 1, "c/2/3": 1, "/1": 1,
            "ok": true, "list": { "row": 1200, "within": 3.5 },
            "far": { "row": 1, "within": 1e300 },
        },
        "remember_seen": { "a": 4, "list": "late", "b/x": 2, "gone": 3 },
        "runs": 9,
    }))
    .expect("loads");
    let read: Vec<_> = window.remembered().collect();
    assert_eq!(
        read,
        [
            ("a", 0, Remembered::Num(0.28), 4),
            ("a", 1, Remembered::Int(120), 0),
            (
                "list",
                0,
                Remembered::Row {
                    row: 1200,
                    within: 3.5
                },
                0
            ),
            ("ok", 0, Remembered::Bool(true), 0),
        ]
    );
    assert_eq!(window.runs, 9);
    assert_eq!(
        window.remember_seen.keys().collect::<Vec<_>>(),
        ["a", "b/x"],
        "a last claim with no value stayed"
    );
}

/// The remembered values' last claims and the run count are optional
/// fields added to the file without a version change: a file without them
/// loads with every last claim 0 and no runs (never an error), and a file
/// with them keeps them, and any field this build does not know, through a
/// save.
#[test]
fn a_file_without_the_run_fields_loads_and_one_with_them_keeps_them() {
    let without: WindowSession =
        serde_json::from_value(json!({ "remember": { "a": 1 }, "epoch": 2 })).expect("loads");
    assert_eq!(
        without.remembered().collect::<Vec<_>>(),
        [("a", 0, Remembered::Int(1), 0)]
    );
    assert_eq!(without.runs, 0);
    assert!(without.remember_seen.is_empty());
    let with: WindowSession = serde_json::from_value(json!({
        "remember": { "a": 1 },
        "remember_seen": { "a": 3 },
        "runs": 3,
        "later": "kept",
    }))
    .expect("loads");
    assert_eq!(
        with.remembered().collect::<Vec<_>>(),
        [("a", 0, Remembered::Int(1), 3)]
    );
    assert_eq!(with.runs, 3);
    let saved = serde_json::to_value(&with).expect("writes");
    assert_eq!(saved["remember_seen"], json!({ "a": 3 }));
    assert_eq!(saved["runs"], json!(3));
    assert_eq!(saved["later"], json!("kept"));
}

/// A value set is written under its entry name with its last claim, and
/// reads back as the kind it was written as: a whole number as an `Int`, a
/// number as a `Num` (`2.0` stays one); `None` forgets it.
#[test]
fn remembered_values_write_by_name_and_read_back() {
    let mut window = WindowSession::default();
    window.set_remembered("cols", 2, Some(Remembered::Num(2.0)), 7);
    window.set_remembered("cols", 0, Some(Remembered::Int(120)), 7);
    window.set_remembered(
        "list",
        0,
        Some(Remembered::Row {
            row: 3,
            within: 1.5,
        }),
        6,
    );
    window.set_remembered("open", 0, Some(Remembered::Bool(false)), 6);
    window.set_remembered("gone", 0, Some(Remembered::Int(1)), 6);
    window.set_remembered("gone", 0, None, 0);
    window.set_remembered("nan", 0, Some(Remembered::Num(f64::NAN)), 6);
    window.set_remembered("open", 0, Some(Remembered::Num(f64::INFINITY)), 9);
    window.runs = 7;
    let text = serde_json::to_string(&window).expect("writes");
    let back: WindowSession = serde_json::from_str(&text).expect("reads");
    assert_eq!(back, window);
    let read: Vec<_> = back.remembered().collect();
    assert_eq!(
        read,
        [
            ("cols", 0, Remembered::Int(120), 7),
            ("cols", 2, Remembered::Num(2.0), 7),
            (
                "list",
                0,
                Remembered::Row {
                    row: 3,
                    within: 1.5
                },
                6
            ),
            ("open", 0, Remembered::Bool(false), 6),
        ]
    );
    let json: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(json["remember"]["cols/2"], json!(2.0));
    assert_eq!(json["remember_seen"]["cols/2"], json!(7));
    window.forget_remembered();
    assert!(window.remembered().next().is_none());
    assert!(window.remember_seen.is_empty());
}

/// Keys longer than the stack formatting buffer still insert, update, read
/// back and remove cleanly; a `Row` updated in place keeps the exact JSON
/// shape and replaces non-row objects cleanly; non-finite `Row` updates leave
/// the held row and its `seen` run untouched.
#[test]
fn long_keys_and_in_place_row_updates_preserve_exact_json() {
    let mut window = WindowSession::default();
    let long_key = "segment.".repeat(40); // 320 bytes > 250-byte stack limit
    window.set_remembered(&long_key, 42, Some(Remembered::Int(10)), 1);
    window.set_remembered(&long_key, 42, Some(Remembered::Int(20)), 2);
    window.set_remembered(&long_key, u16::MAX, Some(Remembered::Bool(true)), 3);

    window.set_remembered(
        "list",
        5,
        Some(Remembered::Row {
            row: 12,
            within: 3.5,
        }),
        4,
    );
    window.set_remembered(
        "list",
        5,
        Some(Remembered::Row {
            row: 99,
            within: 0.25,
        }),
        5,
    );
    window.set_remembered(
        "list",
        5,
        Some(Remembered::Row {
            row: 1234,
            within: f32::NAN,
        }),
        99,
    );

    // An existing non-row two-field object is replaced cleanly when set to Row.
    window
        .remember
        .insert("other/1".to_owned(), json!({ "a": 1, "b": 2 }));
    window.set_remembered(
        "other",
        1,
        Some(Remembered::Row {
            row: 7,
            within: 1.0,
        }),
        6,
    );

    let json = serde_json::to_value(&window).expect("JSON");
    assert_eq!(json["remember"][format!("{long_key}/42")], json!(20));
    assert_eq!(json["remember_seen"][format!("{long_key}/42")], json!(2));
    assert_eq!(
        json["remember"][format!("{long_key}/{}", u16::MAX)],
        json!(true)
    );
    assert_eq!(
        json["remember"]["list/5"],
        json!({ "row": 99, "within": 0.25 })
    );
    assert_eq!(json["remember_seen"]["list/5"], json!(5));
    assert_eq!(
        json["remember"]["other/1"],
        json!({ "row": 7, "within": 1.0 })
    );

    let read: Vec<_> = window.remembered().collect();
    assert!(read.contains(&(long_key.as_str(), 42, Remembered::Int(20), 2)));
    assert!(read.contains(&(long_key.as_str(), u16::MAX, Remembered::Bool(true), 3)));
    assert!(read.contains(&(
        "list",
        5,
        Remembered::Row {
            row: 99,
            within: 0.25
        },
        5
    )));

    window.set_remembered(&long_key, 42, None, 0);
    assert!(!window.remember.contains_key(&format!("{long_key}/42")));
    assert!(!window.remember_seen.contains_key(&format!("{long_key}/42")));
}

/// `window_mut` adds a role to `order` when `windows` already holds it from
/// a file that omitted `order`, without clobbering the window's entries.
#[test]
fn window_mut_restores_missing_order_entry_without_clobbering() {
    let mut file: SessionFile = serde_json::from_value(json!({
        "windows": {
            "main": { "epoch": 4, "remember": { "split": 0.5 } }
        }
    }))
    .expect("loads");
    assert!(file.order.is_empty());
    let w = file.window_mut("main");
    assert_eq!(w.epoch, 4);
    assert_eq!(
        w.remembered().collect::<Vec<_>>(),
        [("split", 0, Remembered::Num(0.5), 0)]
    );
    assert_eq!(file.order, ["main"]);
    let _ = file.window_mut("main");
    assert_eq!(file.order, ["main"]);
}
