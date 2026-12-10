//! The crate's tests: placement matching and fitting, the file's entry by
//! entry load, and the launch marker, each test in a folder of its own.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use kui_persist::{Access, Flushed, Opened, ReadOnly, StoreOptions};
use serde_json::{Value, json};

use crate::{
    DisplaySetKey, LastLaunch, MARKER, Matched, Placements, Rect, SavedPlacement, ScreenFacts,
    SessionFile, Size, WindowState, open, resolve,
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

/// A display: its UUID (none when empty), vendor, model, serial and name,
/// and its visible frame.
fn screen(uuid: &str, ids: (u32, u32, u32), name: &str, visible: Rect) -> ScreenFacts {
    ScreenFacts {
        uuid: (!uuid.is_empty()).then(|| uuid.to_owned()),
        vendor: ids.0,
        model: ids.1,
        serial: ids.2,
        name: name.to_owned(),
        scale: 2.0,
        visible,
        main: false,
    }
}

fn laptop() -> ScreenFacts {
    ScreenFacts {
        main: true,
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
        let resolved = resolve(placements, screens, NO_MIN).expect("a placement");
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

    let resolved = resolve(&placements, &only, NO_MIN).expect("a placement");
    assert_eq!(resolved.matched, Matched::Main);
    assert_eq!(resolved.frame, rect(0.0, 25.0, 1440.0, 875.0));
    assert_eq!(resolved.restore, resolved.frame);

    let min = Size {
        w: 1600.0,
        h: 400.0,
    };
    let resolved = resolve(&placements, &only, min).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(0.0, 25.0, 1600.0, 875.0),
        "the minimum size"
    );
}

/// A frame is kept relative to its display's visible frame: a moved Dock or
/// a new arrangement of the displays keeps the window's place on its
/// display; on a display matched and unchanged, a window parked partly off
/// an edge stays there, its title bar reachable.
#[test]
fn relative_to_visible_frame() {
    let screens = [laptop(), dell()];
    let placements = placed(&screens, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    let saved = placements
        .for_set(&DisplaySetKey::of(&screens))
        .expect("saved");
    assert_eq!(
        saved.frame,
        rect(100.0, 100.0, 1180.0, 788.0),
        "stored relative"
    );

    // The DELL now sits left of the laptop, and the laptop's Dock moved.
    let moved = [
        ScreenFacts {
            visible: rect(-2560.0, 25.0, 2560.0, 1415.0),
            ..dell()
        },
        ScreenFacts {
            visible: rect(64.0, 38.0, 1448.0, 944.0),
            ..laptop()
        },
    ];
    let resolved = resolve(&placements, &moved, NO_MIN).expect("a placement");
    assert_eq!((resolved.screen, resolved.matched), (0, Matched::Uuid));
    assert_eq!(resolved.frame, rect(-2460.0, 125.0, 1180.0, 788.0));

    // Its Dock moved to the left: the visible frame changed, so the frame
    // is clamped, and keeps its place relative to it.
    let docked = [
        laptop(),
        ScreenFacts {
            visible: rect(1592.0, 25.0, 2480.0, 1415.0),
            ..dell()
        },
    ];
    let resolved = resolve(&placements, &docked, NO_MIN).expect("a placement");
    assert_eq!(resolved.frame, rect(1692.0, 125.0, 1180.0, 788.0));

    // Parked partly off the right edge and above the bottom: kept, but
    // with its title bar on the display.
    let parked = placed(
        &screens,
        1,
        rect(1512.0 + 2200.0, 25.0 + 900.0, 1180.0, 788.0),
    );
    let resolved = resolve(&parked, &screens, NO_MIN).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1512.0 + 2200.0, 25.0 + 900.0, 1180.0, 788.0)
    );
    // With the Dock moved, it comes back fully inside.
    let resolved = resolve(&parked, &docked, NO_MIN).expect("a placement");
    assert_eq!(
        resolved.frame,
        rect(1592.0 + 1300.0, 25.0 + 627.0, 1180.0, 788.0)
    );
    let off = placed(
        &screens,
        1,
        rect(1512.0 + 2550.0, 25.0 - 10.0, 1180.0, 788.0),
    );
    let resolved = resolve(&off, &screens, NO_MIN).expect("a placement");
    assert_eq!(resolved.frame, rect(1512.0 + 2520.0, 25.0, 1180.0, 788.0));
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
    let resolved = resolve(&placements, &undocked, NO_MIN).expect("the newest placement");
    assert_eq!((resolved.screen, resolved.matched), (0, Matched::Main));
    let on_the_go = rect(40.0, 70.0, 900.0, 600.0);
    placements.record(
        DisplaySetKey::of(&undocked),
        SavedPlacement::capture(&undocked[0], on_the_go, on_the_go, WindowState::Zoomed),
    );

    let resolved = resolve(&placements, &docked, NO_MIN).expect("a placement");
    assert_eq!((resolved.screen, resolved.matched), (1, Matched::Uuid));
    assert_eq!(resolved.frame, at_desk);
    assert_eq!(resolved.state, WindowState::Normal);
    let resolved = resolve(&placements, &undocked, NO_MIN).expect("a placement");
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

/// At most four display sets are kept: recording a fifth drops the one
/// whose placement is oldest, and a set recorded again is the newest.
#[test]
fn four_display_sets_the_newest_kept() {
    let mut placements = Placements::default();
    let sets: Vec<Vec<ScreenFacts>> = (0..5)
        .map(|n| {
            vec![
                laptop(),
                screen(&format!("D{n}"), (9, n, 0), "D", dell().visible),
            ]
        })
        .collect();
    let frame = rect(1600.0, 100.0, 800.0, 600.0);
    for set in &sets[..4] {
        placements.record(
            DisplaySetKey::of(set),
            SavedPlacement::capture(&set[1], frame, frame, WindowState::Normal),
        );
    }
    // The first set again, then a fifth: the second set goes.
    for set in [&sets[0], &sets[4]] {
        placements.record(
            DisplaySetKey::of(set),
            SavedPlacement::capture(&set[1], frame, frame, WindowState::Normal),
        );
    }
    let kept: Vec<bool> = sets
        .iter()
        .map(|set| placements.sets.contains_key(&DisplaySetKey::of(set)))
        .collect();
    assert_eq!(kept, [true, false, true, true, true]);
    assert_eq!(placements.last, Some(DisplaySetKey::of(&sets[4])));
}

/// A frame that cannot be a window's (huge, or not a number in an edited
/// file) is clamped like a fallback, never restored as it is.
#[test]
fn a_frame_too_large_is_clamped() {
    let screens = [laptop(), dell()];
    let mut placements = placed(&screens, 1, rect(1612.0, 125.0, 1180.0, 788.0));
    let key = DisplaySetKey::of(&screens);
    placements.sets.get_mut(&key).expect("saved").frame = rect(1e30, 5.0, 1e30, 600.0);
    let resolved = resolve(&placements, &screens, NO_MIN).expect("a placement");
    assert_eq!(resolved.frame, rect(1512.0, 30.0, 2560.0, 600.0));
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
    for path in [
        "/spaces",
        "/windows/main/tabs",
        "/windows/main/placements/pinned",
        &format!("/windows/main/placements/sets/{key}/tiled"),
        &format!("/windows/main/placements/sets/{key}/display/hdr"),
    ] {
        assert_eq!(written.pointer(path), data.pointer(path), "{path}");
    }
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

    let session = open(dir.path(), options()).expect("open");
    assert_eq!(session.last_launch, LastLaunch::DiedRestoring);
    assert!(
        matches!(session.opened, Opened::Defaulted(_)),
        "{:?}",
        session.opened
    );
    assert_eq!(session.store.read(Clone::clone), SessionFile::default());
    assert!(file("session.json.bad").exists() && file("session.json.bak.bad").exists());
    let marker = session.marker.expect("this launch's marker");
    assert!(file(MARKER).exists());

    session.store.update(|f| f.window_mut("main").epoch = 4);
    assert_eq!(session.store.flush(Duration::from_secs(10)), Flushed::Saved);
    marker.finish().expect("remove the marker");
    assert!(!file(MARKER).exists());
    drop(session.store);

    let session = open(dir.path(), options()).expect("open again");
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert_eq!(session.opened, Opened::Loaded);
    assert_eq!(
        session.store.read(|f| f.window("main").map(|w| w.epoch)),
        Some(4)
    );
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

    let session = open(dir.path(), options()).expect("open");
    assert_eq!(
        session.store.access(),
        Access::ReadOnly(ReadOnly::OtherInstance)
    );
    assert_eq!(session.last_launch, LastLaunch::Restored);
    assert!(session.marker.is_none());
    assert_eq!(session.opened, Opened::Loaded);
    assert!(file(MARKER).exists() && file("session.json").exists());
    assert!(!file("session.json.bad").exists());
}
