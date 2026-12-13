//! The session's steps without a window (design 1.12 §3.7, tests 56, 58
//! and 67): a fake [`PlacementHost`] stands in for AppKit. Launches that
//! end, or die, are child processes of this test binary.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use kui_host::window::placement::{Frame, HostScreen, PlacementEvent, PlacementRecord};
use kui_session::{
    DisplaySetKey, Matched, Placements, Rect, SavedPlacement, ScreenFacts, Size, WindowState,
};

use super::{
    AtExit, LastLaunch, PlacementHost, SessionOptions, SessionRun, WindowPlacement, marker_at_exit,
    placement_attributes,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(test: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kui-app-session-{test}-{}-{n}", std::process::id()));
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

/// A screen: `id`, its UUID, its visible frame.
fn screen(id: u32, uuid: &str, visible: Frame, main: bool) -> HostScreen {
    HostScreen {
        id,
        uuid: Some(uuid.to_owned()),
        vendor: 0,
        model: 0,
        serial: 0,
        name: format!("Display {id}"),
        scale: 2.0,
        visible,
        main,
    }
}

const A: Frame = Frame::new(0.0, 25.0, 1512.0, 920.0);
const B: Frame = Frame::new(1512.0, 0.0, 1920.0, 1055.0);
const INSET: f64 = 28.0;

/// AppKit as the steps see it, set by the test.
struct FakeHost {
    screens: RefCell<Vec<HostScreen>>,
    frame: Cell<Option<Frame>>,
    display: Cell<Option<u32>>,
    zoomed: Cell<bool>,
    full_screen: Cell<bool>,
    records: RefCell<Vec<PlacementRecord>>,
    zooms: Cell<u32>,
    /// What a zoom does to the window, as AppKit's: the frame it takes.
    zoom_to: Cell<Option<Frame>>,
    entries: Cell<u32>,
}

impl FakeHost {
    /// One display, A, and a window at `frame` on it.
    fn on_a(frame: Frame) -> Self {
        Self {
            screens: RefCell::new(vec![screen(1, "A", A, true)]),
            frame: Cell::new(Some(frame)),
            display: Cell::new(Some(1)),
            zoomed: Cell::new(false),
            full_screen: Cell::new(false),
            records: RefCell::new(Vec::new()),
            zooms: Cell::new(0),
            zoom_to: Cell::new(None),
            entries: Cell::new(0),
        }
    }

    fn post(&self, event: PlacementEvent) {
        self.records.borrow_mut().push(PlacementRecord {
            event,
            frame: self.frame.get(),
        });
    }
}

impl PlacementHost for FakeHost {
    fn screens(&self) -> Vec<HostScreen> {
        self.screens.borrow().clone()
    }

    fn inset(&self, _: bool) -> Option<f64> {
        Some(INSET)
    }

    fn frame(&self) -> Option<Frame> {
        self.frame.get()
    }

    fn display(&self) -> Option<u32> {
        self.display.get()
    }

    fn zoomed(&self) -> bool {
        self.zoomed.get()
    }

    fn full_screen(&self) -> bool {
        self.full_screen.get()
    }

    fn zoom(&self) {
        self.zooms.set(self.zooms.get() + 1);
        if let Some(frame) = self.zoom_to.get() {
            self.frame.set(Some(frame));
            self.zoomed.set(true);
        }
    }

    fn enter_full_screen(&self) {
        self.entries.set(self.entries.get() + 1);
    }

    fn take(&self, into: &mut Vec<PlacementRecord>) {
        into.append(&mut self.records.borrow_mut());
    }
}

fn open(dir: &Path) -> (SessionRun, LastLaunch) {
    let (run, last) = SessionRun::open_in(dir, &SessionOptions::default(), true);
    (run.expect("the session opens"), last)
}

/// A window made with no placement to restore, its first frame shown.
fn showing(run: &mut SessionRun, host: &FakeHost) -> WindowPlacement {
    assert_eq!(run.resolve(host, None, None), None, "nothing to restore");
    let mut part = run.after_create(host, None).expect("a saving session");
    run.first_frame(host, Some(&mut part));
    part
}

/// The window moved to `frame`: one turn.
fn moved(run: &mut SessionRun, host: &FakeHost, part: &mut WindowPlacement, frame: Frame) {
    host.frame.set(Some(frame));
    part.frame_changed();
    let _ = run.settle(host, part);
}

/// The role's placement for the display set `screens`, in global points.
fn saved(run: &SessionRun, screens: &[HostScreen]) -> Option<(String, Rect, WindowState)> {
    let facts: Vec<ScreenFacts> = screens.iter().map(facts).collect();
    let key = DisplaySetKey::of(&facts);
    run.read(|file| {
        let placement = file.window("main")?.placements.sets.get(&key)?.clone();
        let uuid = placement.display.uuid.clone().unwrap_or_default();
        Some((uuid, placement.frame, placement.state))
    })
}

fn facts(screen: &HostScreen) -> ScreenFacts {
    ScreenFacts {
        uuid: screen.uuid.clone(),
        vendor: screen.vendor,
        model: screen.model,
        serial: screen.serial,
        name: screen.name.clone(),
        scale: screen.scale,
        visible: rect(screen.visible),
        main: screen.main,
    }
}

const fn rect(frame: Frame) -> Rect {
    Rect {
        x: frame.x,
        y: frame.y,
        w: frame.w,
        h: frame.h,
    }
}

/// Test 56, the exit table: the marker is removed unless the launch died
/// while restoring.
#[test]
fn the_marker_at_exit_is_kept_only_for_a_launch_that_died_restoring() {
    // (armed, restored, opened, clean, died)
    let cases = [
        (
            (false, false, false, false, true),
            AtExit::Finish,
            "nothing armed",
        ),
        ((true, true, true, false, true), AtExit::Finish, "restored"),
        (
            (true, false, false, false, false),
            AtExit::Keep,
            "an open error",
        ),
        ((true, false, true, false, true), AtExit::Keep, "a death"),
        ((true, false, true, false, false), AtExit::Keep, "a detach"),
        (
            (true, false, true, true, false),
            AtExit::Finish,
            "a clean quit",
        ),
    ];
    for ((armed, restored, opened, clean, died), want, case) in cases {
        assert_eq!(
            marker_at_exit(armed, restored, opened, clean, died),
            want,
            "{case}"
        );
    }
}

/// Test 58: on its matched display, a frame partly off the display's
/// edge reaches the window's attributes as saved; on a display that is
/// gone it is moved onto the main one; a window that is not resizable
/// takes its position only.
#[test]
fn matched_display_not_clamped() {
    let facts_a = [facts(&screen(1, "A", A, true))];
    let key = DisplaySetKey::of(&facts_a);
    // Half off the right edge of A, in global points.
    let off = Frame::new(1300.0, 125.0, 900.0, 628.0);
    let mut placements = Placements::default();
    placements.record(
        key,
        SavedPlacement::capture(&facts_a[0], rect(off), rect(off), WindowState::Normal),
    );
    let min = Size { w: 0.0, h: INSET };
    let resolved = kui_session::resolve(&placements, &facts_a, min).expect("a placement");
    assert_eq!(resolved.matched, Matched::Uuid);
    let opening = placement_attributes(&resolved, INSET, true, None, None);
    assert_eq!(opening.outer, off, "the builder moved a matched frame");
    assert_eq!(opening.position, (1300.0, 153.0));
    assert_eq!(opening.size, Some((900.0, 600.0)));

    // The same placement with only another display connected: clamped
    // onto it, whole.
    let facts_b = [facts(&screen(2, "B", B, true))];
    let resolved = kui_session::resolve(&placements, &facts_b, min).expect("a placement");
    assert_eq!(resolved.matched, Matched::Main);
    let opening = placement_attributes(&resolved, INSET, true, None, None);
    assert!(
        opening.outer.x >= B.x && opening.outer.x + opening.outer.w <= B.x + B.w,
        "not clamped onto the display left: {:?}",
        opening.outer
    );

    // Not resizable: its position only, opened normal.
    let mut zoomed = resolved;
    zoomed.state = WindowState::Zoomed;
    let opening = placement_attributes(&zoomed, INSET, false, None, None);
    assert_eq!(opening.size, None);
    assert!(!opening.zoom && !opening.full_screen);
    assert_eq!(
        opening.position,
        (zoomed.restore.x, zoomed.restore.y + INSET)
    );
}

/// The content size keeps inside the options' limits, its top-left kept.
#[test]
fn the_opening_size_keeps_inside_the_limits() {
    let facts_a = [facts(&screen(1, "A", A, true))];
    let frame = Frame::new(100.0, 100.0, 1000.0, 728.0);
    let mut placements = Placements::default();
    placements.record(
        DisplaySetKey::of(&facts_a),
        SavedPlacement::capture(&facts_a[0], rect(frame), rect(frame), WindowState::Normal),
    );
    let resolved = kui_session::resolve(&placements, &facts_a, Size { w: 0.0, h: INSET })
        .expect("a placement");
    let max = kui_types::Size::new(800.0, 500.0);
    let opening = placement_attributes(&resolved, INSET, true, None, Some(max));
    assert_eq!(opening.size, Some((800.0, 500.0)));
    assert_eq!(opening.position, (100.0, 128.0));
}

/// A window moved off a display that is gone, before the display set's
/// notification: the screens are read again before the placement is
/// keyed, so the old set's placement stays as it was.
#[test]
fn a_move_off_a_vanished_display_keeps_the_old_sets_placement() {
    let dir = TempDir::new("vanished");
    let on_b = Frame::new(1700.0, 100.0, 900.0, 628.0);
    let host = FakeHost::on_a(on_b);
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true), screen(2, "B", B, false)];
    host.display.set(Some(2));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(1720.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    let both = host.screens.borrow().clone();
    let before = saved(&run, &both).expect("the placement on A and B");
    assert_eq!(before.0, "B");

    // B is gone: AppKit moves the window onto A; the display set's
    // notification comes later.
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true)];
    host.display.set(Some(1));
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(300.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    assert_eq!(
        saved(&run, &both),
        Some(before),
        "the old display set's placement was overwritten"
    );
    let alone = saved(&run, &host.screens.borrow()).expect("the placement on A alone");
    assert_eq!(alone.0, "A");
    assert_eq!(
        alone.1,
        Rect {
            x: 300.0,
            y: 75.0,
            w: 900.0,
            h: 628.0
        }
    );
}

/// A capture equal to the last writes nothing; one that differs writes
/// the slot and saves.
#[test]
fn an_equal_capture_writes_nothing() {
    let dir = TempDir::new("equal");
    let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(140.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    let file = dir.path().join("session.json");
    let first = fs::metadata(&file)
        .and_then(|m| m.modified())
        .expect("saved");
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(140.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    assert_eq!(
        fs::metadata(&file)
            .and_then(|m| m.modified())
            .expect("saved"),
        first,
        "an equal capture saved"
    );
}

/// Saves a full-screen placement in `dir`: a window that entered full
/// screen on A, then the run ended.
fn save_full_screen(dir: &Path) {
    let normal = Frame::new(100.0, 100.0, 900.0, 628.0);
    let host = FakeHost::on_a(normal);
    let (mut run, _) = open(dir);
    let mut part = showing(&mut run, &host);
    host.post(PlacementEvent::WillEnterFullScreen);
    host.full_screen.set(true);
    host.frame.set(Some(Frame::new(0.0, 0.0, 1512.0, 982.0)));
    host.post(PlacementEvent::DidEnterFullScreen);
    part.frame_changed();
    let _ = run.settle(&host, &mut part);
    run.at_exit(true, true, false);
    run.flush();
    let state = saved(&run, &host.screens.borrow()).map(|saved| saved.2);
    assert_eq!(state, Some(WindowState::FullScreen));
}

/// Test 56, the first frame: a saved full screen is asked for at the
/// first frame, and the marker is finished only once it is entered.
#[test]
fn a_saved_full_screen_finishes_the_marker_once_entered() {
    let dir = TempDir::new("full-screen");
    save_full_screen(dir.path());
    let marker = dir.path().join(kui_session::MARKER);

    let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
    let (mut run, last) = open(dir.path());
    assert_eq!(last, LastLaunch::Restored);
    let opening = run.resolve(&host, None, None).expect("a placement");
    assert!(opening.full_screen && !opening.zoom);
    assert!(marker.exists(), "armed before the placement is applied");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    run.first_frame(&host, Some(&mut part));
    assert_eq!(
        host.entries.get(),
        1,
        "full screen asked at the first frame"
    );
    run.flush();
    assert!(
        marker.exists(),
        "finished before the full screen was entered"
    );

    host.post(PlacementEvent::WillEnterFullScreen);
    host.full_screen.set(true);
    assert_eq!(run.settle(&host, &mut part), None);
    run.flush();
    assert!(marker.exists(), "finished while entering");
    host.post(PlacementEvent::DidEnterFullScreen);
    let _ = run.settle(&host, &mut part);
    run.flush();
    assert!(!marker.exists(), "not finished once entered");
}

/// A saved full screen whose entry fails is asked once more after half
/// a second; after a second failure the window stays a window and the
/// marker is finished.
#[test]
fn a_failed_full_screen_entry_is_retried_once() {
    let dir = TempDir::new("full-screen-fails");
    save_full_screen(dir.path());
    let marker = dir.path().join(kui_session::MARKER);

    let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    run.first_frame(&host, Some(&mut part));
    // The entry starts and fails: winit reads no full screen.
    host.post(PlacementEvent::WillEnterFullScreen);
    let retry = run.settle(&host, &mut part).expect("a retry owed");
    assert_eq!(host.entries.get(), 1);
    std::thread::sleep(retry.saturating_duration_since(std::time::Instant::now()));
    let _ = run.settle(&host, &mut part);
    assert_eq!(host.entries.get(), 2, "asked again once");
    run.flush();
    assert!(marker.exists(), "finished before the retry's end");
    host.post(PlacementEvent::WillEnterFullScreen);
    assert_eq!(run.settle(&host, &mut part), None, "no third try");
    run.flush();
    assert!(!marker.exists(), "kept after the retry failed");
    assert_eq!(host.entries.get(), 2);
}

/// A saved zoom is made once the window is made, before it shows, after
/// the frame AppKit gave seeds the restore frame: the frame it unzooms to
/// is the one saved, not the zoomed one.
#[test]
fn a_saved_zoom_is_made_while_hidden() {
    let dir = TempDir::new("zoom");
    let normal = Frame::new(100.0, 100.0, 900.0, 628.0);
    let zoomed = Frame::new(0.0, 25.0, 1512.0, 920.0);
    {
        let host = FakeHost::on_a(normal);
        let (mut run, _) = open(dir.path());
        let mut part = showing(&mut run, &host);
        host.zoomed.set(true);
        moved(&mut run, &host, &mut part, zoomed);
        run.at_exit(true, true, false);
        run.flush();
        let state = saved(&run, &host.screens.borrow()).map(|saved| saved.2);
        assert_eq!(state, Some(WindowState::Zoomed));
    }
    let host = FakeHost::on_a(normal);
    host.zoom_to.set(Some(zoomed));
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    assert!(opening.zoom);
    assert_eq!(opening.outer, normal, "opens at its restore frame");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(host.zooms.get(), 1, "zoomed while hidden");
    // AppKit did not keep it as the window showed.
    host.zoomed.set(false);
    host.frame.set(Some(normal));
    run.shown(&host, &part);
    assert_eq!(
        host.zooms.get(),
        2,
        "a zoom AppKit did not keep is made again"
    );
    run.first_frame(&host, Some(&mut part));
    moved(&mut run, &host, &mut part, zoomed);
    run.flush();
    let restored = saved(&run, &host.screens.borrow()).expect("saved");
    assert_eq!(restored.2, WindowState::Zoomed);
    let key = DisplaySetKey::of(&[facts(&screen(1, "A", A, true))]);
    let restore = run.read(|file| {
        file.window("main")
            .and_then(|window| window.placements.sets.get(&key))
            .map(|placement| placement.restore)
    });
    assert_eq!(
        restore,
        Some(Rect {
            x: 100.0,
            y: 75.0,
            w: 900.0,
            h: 628.0
        }),
        "the restore frame is the zoomed one"
    );
}

/// A live resize writes nothing until it ends; then its last frame is
/// written once.
#[test]
fn a_live_resize_writes_at_its_end() {
    let dir = TempDir::new("live");
    let start = Frame::new(100.0, 100.0, 900.0, 628.0);
    let host = FakeHost::on_a(start);
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(120.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    let before = saved(&run, &host.screens.borrow()).expect("saved");

    host.post(PlacementEvent::WillStartLiveResize);
    for w in [920.0, 960.0, 1000.0] {
        moved(
            &mut run,
            &host,
            &mut part,
            Frame::new(120.0, 100.0, w, 628.0),
        );
    }
    run.flush();
    assert_eq!(
        saved(&run, &host.screens.borrow()),
        Some(before),
        "written during the live resize"
    );
    host.post(PlacementEvent::DidEndLiveResize);
    let _ = run.settle(&host, &mut part);
    run.flush();
    let after = saved(&run, &host.screens.borrow()).expect("saved");
    assert_eq!(
        after.1,
        Rect {
            x: 120.0,
            y: 75.0,
            w: 1000.0,
            h: 628.0
        },
        "the resize's end was not written"
    );
}

/// The child launches of [`restore_crash_guard`].
const CHILD_DIR: &str = "KUI_APP_SESSION_CHILD";
const CHILD_STEP: &str = "KUI_APP_SESSION_STEP";

const F1: Frame = Frame::new(200.0, 150.0, 900.0, 628.0);
const F3: Frame = Frame::new(420.0, 180.0, 900.0, 628.0);

/// One launch of [`restore_crash_guard`], in a child process: does
/// nothing outside one.
#[test]
fn restore_crash_guard_child() {
    let (Some(dir), Some(step)) = (std::env::var_os(CHILD_DIR), std::env::var_os(CHILD_STEP))
    else {
        return;
    };
    let dir = PathBuf::from(dir);
    let marker = dir.join(kui_session::MARKER);
    let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
    let (mut run, last) = open(&dir);
    match step.to_str() {
        // Saves F1 and exits.
        Some("1") => {
            assert_eq!(last, LastLaunch::Restored);
            let mut part = showing(&mut run, &host);
            moved(&mut run, &host, &mut part, F1);
        }
        // Applies F1, then dies before its first frame.
        Some("2") => {
            assert_eq!(last, LastLaunch::Restored);
            let opening = run.resolve(&host, None, None).expect("F1");
            assert_eq!(opening.outer, F1);
            assert!(marker.exists(), "no marker while restoring");
            let _part = run.after_create(&host, Some(&opening));
            std::process::abort();
        }
        // Starts on the defaults, saves F3.
        Some("3") => {
            assert_eq!(last, LastLaunch::DiedRestoring, "the last launch died");
            let mut part = showing(&mut run, &host);
            moved(&mut run, &host, &mut part, F3);
        }
        // Restores F3.
        Some("4") => {
            assert_eq!(last, LastLaunch::Restored);
            let opening = run.resolve(&host, None, None).expect("F3");
            assert_eq!(opening.outer, F3);
            let mut part = run.after_create(&host, Some(&opening)).expect("saving");
            run.first_frame(&host, Some(&mut part));
        }
        other => panic!("no step {other:?}"),
    }
    run.at_exit(true, true, false);
    run.flush();
}

/// Test 56: a launch that dies while restoring leaves its marker, the
/// next starts on the defaults with the session set aside, and the one
/// after restores what that one saved.
#[test]
fn restore_crash_guard() {
    let dir = TempDir::new("crash-guard");
    let exe = std::env::current_exe().expect("the test binary");
    let launch = |step: &str| {
        Command::new(&exe)
            .args([
                "--exact",
                "session::tests::restore_crash_guard_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_DIR, dir.path())
            .env(CHILD_STEP, step)
            .env_remove("KUI_SESSION")
            .output()
            .expect("run a launch")
    };
    let marker = dir.path().join(kui_session::MARKER);
    let bad = dir.path().join("session.json.bad");
    let output = launch("1");
    assert!(output.status.success(), "launch 1: {output:?}");
    assert!(!marker.exists() && !bad.exists());

    let output = launch("2");
    assert!(!output.status.success(), "launch 2 did not die: {output:?}");
    assert_eq!(
        fs::read(&marker).expect("launch 2's marker"),
        b"restoring\n",
        "the dead launch's marker"
    );

    let output = launch("3");
    assert!(output.status.success(), "launch 3: {output:?}");
    assert!(
        bad.exists(),
        "the session launch 2 died on was not set aside"
    );
    assert!(!marker.exists(), "launch 3 kept a marker");

    let output = launch("4");
    assert!(output.status.success(), "launch 4: {output:?}");
    assert!(!marker.exists(), "launch 4 kept a marker");
}

/// The child of [`session_off_touches_nothing`]: the launch's read with
/// `KUI_SESSION=off`. Does nothing outside a child.
#[test]
fn session_off_child() {
    let Some(data) = std::env::var_os("KUI_APP_SESSION_OFF_DATA") else {
        return;
    };
    let (run, last) = SessionRun::launch(
        Some(&SessionOptions::default()),
        Some(Path::new(&data)),
        true,
    );
    println!("off: {} {last:?}", run.is_none());
}

/// Every file in `dir`: its name, bytes and modification time.
fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .expect("the folder")
        .map(|entry| {
            let path = entry.expect("an entry").path();
            let bytes = fs::read(&path).expect("read");
            let modified = fs::metadata(&path)
                .and_then(|m| m.modified())
                .expect("a time");
            (path.display().to_string(), bytes, modified)
        })
        .collect();
    files.sort();
    files
}

/// Test 67: with `KUI_SESSION=off`, a launch reads nothing and writes
/// nothing, a marker and a session there included.
#[test]
fn session_off_touches_nothing() {
    let data = TempDir::new("off");
    let kui = data.path().join("kui");
    fs::create_dir_all(&kui).expect("the folder");
    fs::write(kui.join("session.json"), b"{\"version\": 1}").expect("a session");
    fs::write(kui.join(kui_session::MARKER), b"restoring\n").expect("a marker");
    let before = snapshot(&kui);
    std::thread::sleep(Duration::from_millis(20));
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "--exact",
            "session::tests::session_off_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("KUI_APP_SESSION_OFF_DATA", data.path())
        .env("KUI_SESSION", "off")
        .output()
        .expect("run the child");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        snapshot(&kui),
        before,
        "KUI_SESSION=off touched the session"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("off: true Off"),
        "{output:?}"
    );
}
