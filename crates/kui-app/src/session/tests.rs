//! The session's steps without a window (design 1.12 §3.7, tests 56 to 58
//! and 67): a fake [`PlacementHost`] stands in for AppKit. Launches that
//! end, or die, are child processes of this test binary.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use kui_core::phase::{Config, Phases};
use kui_host::window::placement::{Frame, HostScreen, HostWindow, PlacementEvent};
use kui_session::{
    DisplaySetKey, Matched, Placements, Rect, SavedPlacement, ScreenFacts, Size, WindowState,
};
use kui_types::{RememberKey, Remembered};
use serde_json::Value;

use super::{
    AtExit, LastLaunch, PlacementHost, SessionOptions, SessionRun, WindowPlacement, marker_at_exit,
    placement_attributes,
};
use crate::test_time::{NO_HURRY, recv};

/// A step of a run's marker that a test holds ([`hold`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// A pull starts, before it reads the slot.
    Pull,
    /// A pull took the marker from the slot: it is about to remove it.
    Removing,
    /// A pull copied the window's remembered changes out of its hand-off:
    /// it is about to write them to the file.
    Apply,
    /// A pull's removal of the marker failed: it is about to put it back.
    PutBack,
    /// `at_exit` has read the slot.
    ExitRead,
}

type Hold = Arc<dyn Fn(Step) + Send + Sync>;

/// The holds, by the run's role: each test that holds a step uses a role
/// of its own, so the save thread's pulls for other tests' runs pass.
static HOLDS: Mutex<Vec<(String, Hold)>> = Mutex::new(Vec::new());

/// Runs `at` at each [`Step`] of the run whose role is `role`, until
/// [`unhold`].
#[cfg(unix)]
fn hold(role: &str, at: impl Fn(Step) + Send + Sync + 'static) {
    let mut holds = HOLDS.lock().unwrap_or_else(PoisonError::into_inner);
    holds.push((role.to_owned(), Arc::new(at)));
}

#[cfg(unix)]
fn unhold(role: &str) {
    let mut holds = HOLDS.lock().unwrap_or_else(PoisonError::into_inner);
    holds.retain(|(held, _)| held != role);
}

/// Called at each [`Step`] (test builds only): runs the hold for `role`,
/// if a test set one.
pub(super) fn step(role: &str, step: Step) {
    let at = HOLDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|(held, _)| held == role)
        .map(|(_, at)| Arc::clone(at));
    if let Some(at) = at {
        at(step);
    }
}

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

/// A screen: `id`, its UUID, its visible frame, which has a menu bar 25
/// points tall above it.
fn screen(id: u32, uuid: &str, visible: Frame, main: bool) -> HostScreen {
    HostScreen {
        id,
        uuid: Some(uuid.to_owned()),
        vendor: 0,
        model: 0,
        serial: 0,
        name: format!("Display {id}"),
        scale: 2.0,
        frame: Frame::new(visible.x, visible.y - 25.0, visible.w, visible.h + 25.0),
        visible,
        main,
    }
}

const A: Frame = Frame::new(0.0, 25.0, 1512.0, 920.0);
const B: Frame = Frame::new(1512.0, 0.0, 1920.0, 1055.0);
const INSET: f64 = 28.0;
const NO_MAX: Size = Size {
    w: f64::INFINITY,
    h: f64::INFINITY,
};

/// AppKit as the steps see it, set by the test.
struct FakeHost {
    screens: RefCell<Vec<HostScreen>>,
    frame: Cell<Option<Frame>>,
    display: Cell<Option<u32>>,
    zoomed: Cell<bool>,
    full_screen: Cell<bool>,
    events: RefCell<Vec<PlacementEvent>>,
    zooms: Cell<u32>,
    /// What a zoom does to the window, as AppKit's: the frame it takes.
    zoom_to: Cell<Option<Frame>>,
    /// The full-screen toggles that reach AppKit.
    toggles: Cell<u32>,
    /// The frames set, in order.
    sets: RefCell<Vec<Frame>>,
    /// AppKit keeps no frame set: the window stays where it is.
    refuse_set: Cell<bool>,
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
            events: RefCell::new(Vec::new()),
            zooms: Cell::new(0),
            zoom_to: Cell::new(None),
            toggles: Cell::new(0),
            sets: RefCell::new(Vec::new()),
            refuse_set: Cell::new(false),
        }
    }

    fn post(&self, event: PlacementEvent) {
        self.events.borrow_mut().push(event);
    }
}

/// Two displays, A and B on its right, and a window at `frame` on B.
fn on_b(frame: Frame) -> FakeHost {
    let host = FakeHost::on_a(frame);
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true), screen(2, "B", B, false)];
    host.display.set(Some(2));
    host
}

impl PlacementHost for FakeHost {
    fn screens(&self) -> Vec<HostScreen> {
        self.screens.borrow().clone()
    }

    fn inset(&self, _: bool) -> Option<f64> {
        Some(INSET)
    }

    fn window(&self) -> Option<HostWindow> {
        let screens = self.screens.borrow();
        let on = screens.iter().find(|s| Some(s.id) == self.display.get());
        Some(HostWindow {
            frame: self.frame.get()?,
            zoomed: self.zoomed.get(),
            screen: on.map(|screen| screen.frame),
            display: on.map(|screen| screen.id),
        })
    }

    fn full_screen(&self) -> bool {
        self.full_screen.get()
    }

    /// As AppKit: the window takes the frame, on the screen its top-left
    /// is on, unless the test refuses it.
    fn set_frame(&self, frame: Frame) {
        self.sets.borrow_mut().push(frame);
        if self.refuse_set.get() {
            return;
        }
        self.frame.set(Some(frame));
        let screens = self.screens.borrow();
        let on = screens.iter().find(|screen| {
            let s = screen.frame;
            (s.x..s.x + s.w).contains(&frame.x) && (s.y..s.y + s.h).contains(&frame.y)
        });
        if let Some(on) = on {
            self.display.set(Some(on.id));
        }
    }

    fn zoom(&self) {
        self.zooms.set(self.zooms.get() + 1);
        if let Some(frame) = self.zoom_to.get() {
            self.frame.set(Some(frame));
            self.zoomed.set(true);
        }
    }

    /// As winit: a request for the state it holds is dropped, else its
    /// state changes and AppKit is sent a toggle, whatever it then does.
    fn set_full_screen(&self, on: bool) {
        if on != self.full_screen.replace(on) {
            self.toggles.set(self.toggles.get() + 1);
        }
    }

    fn take(&self, into: &mut Vec<PlacementEvent>) {
        into.append(&mut self.events.borrow_mut());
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

/// The role's placement for the display set `screens`.
fn placement(run: &SessionRun, screens: &[HostScreen]) -> Option<SavedPlacement> {
    let facts: Vec<ScreenFacts> = screens.iter().map(facts).collect();
    let key = DisplaySetKey::of(&facts);
    run.read(|file| file.window("main")?.placements.sets.get(&key).cloned())
}

/// Its display's UUID, its frame (relative to the display) and its state.
fn saved(run: &SessionRun, screens: &[HostScreen]) -> Option<(String, Rect, WindowState)> {
    let placement = placement(run, screens)?;
    let uuid = placement.display.uuid.unwrap_or_default();
    Some((uuid, placement.frame, placement.state))
}

fn facts(screen: &HostScreen) -> ScreenFacts {
    ScreenFacts {
        uuid: screen.uuid.clone(),
        vendor: screen.vendor,
        model: screen.model,
        serial: screen.serial,
        name: screen.name.clone(),
        scale: screen.scale,
        bounds: rect(screen.frame),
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
    // (armed, restored, clean)
    let cases = [
        ((false, false, false), AtExit::Finish, "nothing armed"),
        (
            (true, true, false),
            AtExit::Finish,
            "restored, then a death",
        ),
        (
            (true, false, false),
            AtExit::Keep,
            "an open error, a death or a detach",
        ),
        ((true, false, true), AtExit::Finish, "a clean quit"),
    ];
    for ((armed, restored, clean), want, case) in cases {
        assert_eq!(marker_at_exit(armed, restored, clean), want, "{case}");
    }
}

/// Test 58: on its matched display, a frame partly off the display's
/// edge reaches the window's attributes moved inside the visible frame,
/// against the edge, its size kept; on a display that is gone it is moved
/// onto the main one; a window that is not resizable takes its position
/// only.
#[test]
fn matched_display_clamped() {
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
    let resolved = kui_session::resolve(&placements, &facts_a, min, NO_MAX).expect("a placement");
    assert_eq!(resolved.matched, Matched::Uuid);
    let opening = placement_attributes(&resolved, INSET, true, None, None);
    assert_eq!(
        opening.outer,
        Frame::new(1512.0 - 900.0, 125.0, 900.0, 628.0),
        "a matched frame is not inside the visible frame"
    );
    assert_eq!(opening.position, (1512.0 - 900.0, 153.0));
    assert_eq!(opening.size, Some((900.0, 600.0)));

    // The same placement with only another display connected: clamped
    // onto it, whole.
    let facts_b = [facts(&screen(2, "B", B, true))];
    let resolved = kui_session::resolve(&placements, &facts_b, min, NO_MAX).expect("a placement");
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
    let resolved = kui_session::resolve(&placements, &facts_a, Size { w: 0.0, h: INSET }, NO_MAX)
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
    let host = on_b(Frame::new(1700.0, 100.0, 900.0, 628.0));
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
            y: 100.0,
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
    run.at_exit(true);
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
        host.toggles.get(),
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

/// A saved full screen whose entry fails is asked once more after a
/// wait; after a second failure the window stays a window and the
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
    host.full_screen.set(false);
    let retry = run.settle(&host, &mut part).expect("a retry owed");
    assert_eq!(host.toggles.get(), 1);
    std::thread::sleep(retry.saturating_duration_since(std::time::Instant::now()));
    let _ = run.settle(&host, &mut part);
    assert_eq!(host.toggles.get(), 2, "asked again once");
    run.flush();
    assert!(marker.exists(), "finished before the retry's end");
    host.post(PlacementEvent::WillEnterFullScreen);
    host.full_screen.set(false);
    assert_eq!(run.settle(&host, &mut part), None, "no third try");
    run.flush();
    assert!(!marker.exists(), "kept after the retry failed");
    assert_eq!(host.toggles.get(), 2);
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
        run.at_exit(true);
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
            y: 100.0,
            w: 900.0,
            h: 628.0
        }),
        "the restore frame is the zoomed one"
    );
}

/// The window placed on B, quit there: the saved placement, and a host
/// whose window AppKit made on A instead, at `elsewhere`.
fn made_elsewhere(dir: &Path, on: Frame, elsewhere: Frame) -> (FakeHost, SavedOn) {
    let host = on_b(on);
    let (mut run, _) = open(dir);
    let mut part = showing(&mut run, &host);
    moved(&mut run, &host, &mut part, on);
    run.at_exit(true);
    run.flush();
    let before = saved(&run, &host.screens.borrow()).expect("saved on B");
    drop(run);
    host.frame.set(Some(elsewhere));
    host.display.set(Some(1));
    (host, before)
}

type SavedOn = (String, Rect, WindowState);

/// The launch's captures with no act of the person's: the first frame,
/// the screens read again (the Dock or the menu bar settling), the close's
/// capture; then a flush.
fn launch_and_close(run: &mut SessionRun, host: &FakeHost, part: &mut WindowPlacement) {
    run.first_frame(host, Some(part));
    host.post(PlacementEvent::ScreensChanged);
    let _ = run.settle(host, part);
    run.before_hide(host, part);
    run.flush();
}

/// AppKit made the window elsewhere than asked (winit's position at
/// creation is fitted on screen): the frame asked for is set while the
/// window is hidden and seeded, and a launch and a quit leave the saved
/// placement as it was.
#[test]
fn a_window_made_elsewhere_is_set_where_resolved() {
    let dir = TempDir::new("set-at-open");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, Frame::new(100.0, 238.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    assert_eq!(opening.outer, on);
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(*host.sets.borrow(), [on], "the frame asked for, set once");
    assert_eq!(host.frame.get(), Some(on));
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(part.captured().map(|c| c.0), Some(on), "seeded elsewhere");
    assert_eq!(saved(&run, &host.screens.borrow()), Some(before));
    run.at_exit(true);
    drop(run);

    // Made where asked: nothing is set.
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let _ = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(host.sets.borrow().len(), 1, "a frame set again");
}

/// AppKit did not keep the frame set at open: the launch's captures do
/// not save the frame it put the window at, so the next launch asks for
/// the saved one again; the person's move is saved.
#[test]
fn a_frame_appkit_did_not_keep_is_not_saved_until_the_window_changes() {
    let dir = TempDir::new("set-refused");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let elsewhere = Frame::new(100.0, 238.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, elsewhere);
    host.refuse_set.set(true);
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(*host.sets.borrow(), [on]);
    assert_eq!(host.frame.get(), Some(elsewhere), "AppKit kept its own");
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(
        saved(&run, &host.screens.borrow()),
        Some(before),
        "the frame AppKit put the window at was saved"
    );
    let next = Frame::new(300.0, 200.0, 900.0, 628.0);
    moved(&mut run, &host, &mut part, next);
    run.flush();
    assert_eq!(
        saved(&run, &host.screens.borrow()),
        Some(("A".to_owned(), rect(next), WindowState::Normal)),
        "the person's move was not saved"
    );
}

/// AppKit kept the frame set at open, then moved the window as it showed:
/// that frame is not saved either.
#[test]
fn a_window_appkit_moves_as_it_shows_is_not_saved() {
    let dir = TempDir::new("moved-at-show");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, Frame::new(100.0, 238.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(host.frame.get(), Some(on), "set while hidden");
    host.frame.set(Some(Frame::new(1612.0, 25.0, 900.0, 628.0)));
    part.frame_changed();
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(saved(&run, &host.screens.borrow()), Some(before));
}

/// A window that is not resizable keeps its own size: only the position
/// asked for is set.
#[test]
fn a_fixed_size_window_made_elsewhere_is_moved_only() {
    let dir = TempDir::new("set-fixed");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let (host, _) = made_elsewhere(dir.path(), on, Frame::new(100.0, 238.0, 600.0, 428.0));
    let (run, _) = SessionRun::open_in(dir.path(), &SessionOptions::default(), false);
    let mut run = run.expect("the session opens");
    let fixed = kui_types::Size::new(600.0, 400.0);
    let opening = run
        .resolve(&host, Some(fixed), Some(fixed))
        .expect("a placement");
    let _ = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(
        *host.sets.borrow(),
        [Frame::new(opening.outer.x, opening.outer.y, 600.0, 428.0)]
    );
}

/// A resizable window AppKit made at the place asked but another size:
/// the frame asked for is set.
#[test]
fn a_resizable_window_given_another_size_is_set() {
    let dir = TempDir::new("set-size");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, Frame::new(1612.0, 100.0, 800.0, 560.0));
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(*host.sets.borrow(), [on], "the size asked for, set once");
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(saved(&run, &host.screens.borrow()), Some(before));
}

/// A held frame is released by the person's moves: away, then back to
/// exactly the held frame, each is saved.
#[test]
fn a_held_window_moved_away_and_back_is_saved_each_time() {
    let dir = TempDir::new("held-back");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let elsewhere = Frame::new(100.0, 238.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, elsewhere);
    host.refuse_set.set(true);
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(saved(&run, &host.screens.borrow()), Some(before), "held");
    for (frame, what) in [
        (Frame::new(300.0, 200.0, 900.0, 628.0), "the move away"),
        (elsewhere, "the move back to the held frame"),
    ] {
        moved(&mut run, &host, &mut part, frame);
        run.flush();
        assert_eq!(
            saved(&run, &host.screens.borrow()),
            Some(("A".to_owned(), rect(frame), WindowState::Normal)),
            "{what} was not saved"
        );
    }
}

/// A zoom releases a held frame: the zoomed window is saved.
#[test]
fn a_zoom_releases_a_held_window() {
    let dir = TempDir::new("held-zoom");
    let on = Frame::new(1612.0, 100.0, 900.0, 628.0);
    let (host, before) = made_elsewhere(dir.path(), on, Frame::new(100.0, 238.0, 900.0, 628.0));
    host.refuse_set.set(true);
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    launch_and_close(&mut run, &host, &mut part);
    assert_eq!(saved(&run, &host.screens.borrow()), Some(before), "held");
    host.zoomed.set(true);
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(0.0, 25.0, 1512.0, 920.0),
    );
    run.flush();
    let state = saved(&run, &host.screens.borrow()).map(|saved| saved.2);
    assert_eq!(state, Some(WindowState::Zoomed), "the zoom was not saved");
}

/// A saved zoom whose restore frame AppKit did not keep at open: the
/// restore frame saved stays the one asked for, not the frame AppKit made
/// the window at.
#[test]
fn a_zoomed_window_appkit_did_not_keep_keeps_its_restore_frame() {
    let dir = TempDir::new("zoom-refused");
    let normal = Frame::new(100.0, 100.0, 900.0, 628.0);
    let zoomed = Frame::new(0.0, 25.0, 1512.0, 920.0);
    {
        let host = FakeHost::on_a(normal);
        let (mut run, _) = open(dir.path());
        let mut part = showing(&mut run, &host);
        host.zoomed.set(true);
        moved(&mut run, &host, &mut part, zoomed);
        run.at_exit(true);
        run.flush();
    }
    let host = FakeHost::on_a(Frame::new(300.0, 200.0, 900.0, 628.0));
    host.zoom_to.set(Some(zoomed));
    host.refuse_set.set(true);
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    assert!(opening.zoom);
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    assert_eq!(*host.sets.borrow(), [normal], "the restore frame asked for");
    assert_eq!(host.zooms.get(), 1, "zoomed while hidden");
    launch_and_close(&mut run, &host, &mut part);
    let key = DisplaySetKey::of(&[facts(&screen(1, "A", A, true))]);
    let restore = run.read(|file| {
        file.window("main")
            .and_then(|window| window.placements.sets.get(&key))
            .map(|placement| (placement.state, placement.restore))
    });
    assert_eq!(
        restore,
        Some((WindowState::Zoomed, rect(normal))),
        "the frame AppKit made the window at was saved as its restore frame"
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
            y: 100.0,
            w: 1000.0,
            h: 628.0
        },
        "the resize's end was not written"
    );
}

/// A saved full screen that AppKit never acts on (no notification at all):
/// asked twice, then the marker is finished, and the window is saved as
/// the ordinary one it is.
#[test]
fn a_full_screen_entry_that_never_starts_leaves_a_normal_window() {
    let dir = TempDir::new("full-screen-ignored");
    save_full_screen(dir.path());
    let normal = Frame::new(100.0, 100.0, 900.0, 628.0);
    let host = FakeHost::on_a(normal);
    let (mut run, _) = open(dir.path());
    let opening = run.resolve(&host, None, None).expect("a placement");
    let mut part = run.after_create(&host, Some(&opening)).expect("saving");
    run.first_frame(&host, Some(&mut part));
    while let Some(wake) = run.settle(&host, &mut part) {
        std::thread::sleep(wake.saturating_duration_since(std::time::Instant::now()));
    }
    assert_eq!(host.toggles.get(), 2, "asked once more");
    // winit may hold full screen for an entry that was ignored.
    host.full_screen.set(true);
    moved(&mut run, &host, &mut part, F1);
    run.flush();
    assert!(!dir.path().join(kui_session::MARKER).exists());
    let state = saved(&run, &host.screens.borrow()).map(|saved| saved.2);
    assert_eq!(state, Some(WindowState::Normal), "saved as full screen");
}

/// A window in full screen when the run ends opens again behind the same
/// restore frame, though in full screen a display's visible frame is that
/// Space's: taller, and on one with no camera housing it starts at the
/// display's top. Like any restored frame it is fitted into the display's
/// visible frame and no more: one half off the right edge comes back
/// against that edge, at its own height and size.
#[test]
fn a_restore_frame_from_full_screen_is_only_clamped() {
    let half_off = Frame::new(1300.0, 125.0, 900.0, 628.0);
    let against_the_edge = Frame::new(1512.0 - 900.0, 125.0, 900.0, 628.0);
    for in_space in [
        Frame::new(0.0, 25.0, 1512.0, 980.0),
        Frame::new(0.0, 0.0, 1512.0, 945.0),
    ] {
        let dir = TempDir::new("full-screen-visible");
        let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
        let (mut run, _) = open(dir.path());
        let mut part = showing(&mut run, &host);
        moved(&mut run, &host, &mut part, half_off);

        host.post(PlacementEvent::WillEnterFullScreen);
        host.full_screen.set(true);
        moved(&mut run, &host, &mut part, A);
        host.screens.borrow_mut()[0].visible = in_space;
        host.post(PlacementEvent::ScreensChanged);
        let _ = run.settle(&host, &mut part);
        host.post(PlacementEvent::DidEnterFullScreen);
        let _ = run.settle(&host, &mut part);
        run.before_hide(&host, &mut part);
        run.at_exit(true);
        run.flush();
        drop(run);

        let host = FakeHost::on_a(half_off);
        let (mut run, _) = open(dir.path());
        let opening = run.resolve(&host, None, None).expect("a placement");
        assert!(opening.full_screen);
        assert_eq!(opening.outer, against_the_edge, "moved, from {in_space:?}");
    }
}

/// A display unplugged while the window is in full screen on it: on the
/// display left, the restore frame is at the place it had on the one that
/// is gone.
#[test]
fn a_restore_frame_follows_the_window_to_another_display() {
    let dir = TempDir::new("undocked");
    let host = on_b(Frame::new(1700.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    let normal = Frame::new(1720.0, 100.0, 900.0, 628.0);
    moved(&mut run, &host, &mut part, normal);
    host.post(PlacementEvent::WillEnterFullScreen);
    host.full_screen.set(true);
    moved(&mut run, &host, &mut part, B);
    host.post(PlacementEvent::DidEnterFullScreen);
    let _ = run.settle(&host, &mut part);

    let b = host.screens.borrow()[1].frame;
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true)];
    host.display.set(Some(1));
    host.post(PlacementEvent::ScreensChanged);
    moved(&mut run, &host, &mut part, A);
    run.flush();
    let alone = placement(&run, &host.screens.borrow()).expect("the placement on A alone");
    assert_eq!(alone.state, WindowState::FullScreen);
    assert_eq!(
        (alone.restore.x, alone.restore.y),
        (normal.x - b.x, normal.y - b.y),
        "not where it was on the display that is gone"
    );
}

/// Displays rearranged while the window is in full screen on one of them:
/// its restore frame is where it was on it.
#[test]
fn a_display_moved_in_full_screen_keeps_the_restore_frame() {
    let dir = TempDir::new("moved-full-screen");
    let host = on_b(Frame::new(1700.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    let normal = Frame::new(1720.0, 100.0, 900.0, 628.0);
    moved(&mut run, &host, &mut part, normal);
    host.post(PlacementEvent::WillEnterFullScreen);
    host.full_screen.set(true);
    moved(&mut run, &host, &mut part, B);
    host.post(PlacementEvent::DidEnterFullScreen);
    let _ = run.settle(&host, &mut part);

    // B goes to A's left.
    let b = host.screens.borrow()[1].frame;
    let left = Frame::new(-1920.0, B.y, B.w, B.h);
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true), screen(2, "B", left, false)];
    host.post(PlacementEvent::ScreensChanged);
    moved(&mut run, &host, &mut part, left);
    run.flush();
    let on = placement(&run, &host.screens.borrow()).expect("the placement");
    assert_eq!(on.state, WindowState::FullScreen);
    assert_eq!(
        (on.restore.x, on.restore.y),
        (normal.x - b.x, normal.y - b.y),
        "the restore frame moved on its display"
    );
}

/// A zoomed window goes back to the frame AppKit holds, wherever its
/// display's visible frame has moved since (the Dock at another edge), and
/// also when the window opened on no screen.
#[test]
fn a_zoomed_windows_restore_frame_stands() {
    let normal = Frame::new(300.0, 125.0, 900.0, 628.0);
    for on_a_screen in [true, false] {
        let dir = TempDir::new("zoomed");
        let host = FakeHost::on_a(normal);
        if !on_a_screen {
            host.display.set(None);
        }
        let (mut run, _) = open(dir.path());
        let mut part = showing(&mut run, &host);
        host.display.set(Some(1));
        host.zoomed.set(true);
        moved(&mut run, &host, &mut part, A);

        let beside_the_dock = Frame::new(80.0, 25.0, 1432.0, 957.0);
        host.screens.borrow_mut()[0].visible = beside_the_dock;
        host.post(PlacementEvent::ScreensChanged);
        moved(&mut run, &host, &mut part, beside_the_dock);
        run.flush();
        let on = placement(&run, &host.screens.borrow()).expect("the placement");
        assert_eq!(on.state, WindowState::Zoomed);
        assert_eq!(
            (on.restore.x, on.restore.y, on.restore.w),
            (normal.x, normal.y, normal.w),
            "not the frame it goes back to (on a screen: {on_a_screen})"
        );
    }
}

/// A display connected while the window stands still is recorded: a run
/// that dies before the window next moves opens where it was with the new
/// set, not where an older run left it.
#[test]
fn a_new_display_set_is_recorded_without_a_move() {
    let dir = TempDir::new("connected");
    let host = FakeHost::on_a(F1);
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    let both = vec![screen(1, "A", A, true), screen(2, "B", B, false)];
    host.screens.borrow_mut().clone_from(&both);
    host.post(PlacementEvent::ScreensChanged);
    let _ = run.settle(&host, &mut part);
    run.flush();
    let on = saved(&run, &both).expect("the new set's placement");
    assert_eq!(on.0, "A");
}

/// Displays rearranged: AppKit may move the window in one turn and tell of
/// the change in the next. The frame is never saved against the display's
/// old place.
#[test]
fn a_move_before_the_rearrangement_is_told_keeps_its_place() {
    let dir = TempDir::new("rearranged");
    let host = on_b(Frame::new(1700.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    let nudged = Frame::new(1720.0, 100.0, 900.0, 628.0);
    moved(&mut run, &host, &mut part, nudged);
    // B goes from A's right to its left, and the window with it, 30 points
    // further from its edge.
    let left = Frame::new(-1920.0, B.y, B.w, B.h);
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true), screen(2, "B", left, false)];
    let with_it = Frame::new(nudged.x - B.x + left.x + 30.0, 100.0, 900.0, 628.0);
    moved(&mut run, &host, &mut part, with_it);
    run.flush();
    let on = saved(&run, &host.screens.borrow()).expect("saved");
    assert_eq!(
        (on.0.as_str(), on.1.x),
        ("B", nudged.x - B.x + 30.0),
        "not its place on the display as it is now"
    );
}

/// Two displays of one size: the first goes and the second takes its
/// place, and AppKit moves the window onto it before the change is told.
/// The window's display number tells the second from the first: the old
/// set keeps the window's place on the first, the new one gets it on the
/// second.
#[test]
fn a_display_that_takes_anothers_place_is_told_apart() {
    let dir = TempDir::new("same-place");
    let host = FakeHost::on_a(Frame::new(200.0, 100.0, 900.0, 628.0));
    let twin = Frame::new(A.x + A.w, A.y, A.w, A.h);
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true), screen(2, "B", twin, false)];
    let both = host.screens.borrow().clone();
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(220.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    *host.screens.borrow_mut() = vec![screen(2, "B", A, true)];
    host.display.set(Some(2));
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(240.0, 100.0, 900.0, 628.0),
    );
    run.flush();
    let old = saved(&run, &both).expect("the old set's placement");
    assert_eq!(
        (old.0.as_str(), old.1.x),
        ("A", 220.0 - A.x),
        "its place on B written as its place on A"
    );
    let new = saved(&run, &host.screens.borrow()).expect("the new set's placement");
    assert_eq!((new.0.as_str(), new.1.x), ("B", 240.0 - A.x));
}

/// A placement the save thread has not taken yet is not lost when the
/// display set changes: both sets keep their last.
#[test]
fn a_change_of_displays_keeps_the_placement_before_it() {
    let dir = TempDir::new("both-sets");
    let host = on_b(Frame::new(1700.0, 100.0, 900.0, 628.0));
    let both = host.screens.borrow().clone();
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    // The first frame's save is done: the next pull is this test's.
    run.flush();
    moved(
        &mut run,
        &host,
        &mut part,
        Frame::new(1720.0, 100.0, 900.0, 628.0),
    );
    *host.screens.borrow_mut() = vec![screen(1, "A", A, true)];
    host.display.set(Some(1));
    moved(&mut run, &host, &mut part, F1);
    run.flush();
    let on = saved(&run, &both).expect("the old set's placement");
    assert_eq!((on.0.as_str(), on.1.x), ("B", 1720.0 - B.x));
    assert!(saved(&run, &host.screens.borrow()).is_some());
}

/// A window that is not resizable opens at its own size, given as both
/// limits: saved wider and parked off the left edge, it opens inside,
/// against that edge.
#[test]
fn a_fixed_size_window_opens_inside_the_display() {
    let dir = TempDir::new("fixed-size");
    let parked = Frame::new(50.0 - 900.0, 100.0, 900.0, 628.0);
    let host = FakeHost::on_a(parked);
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(&mut run, &host, &mut part, parked);
    run.at_exit(true);
    run.flush();
    drop(run);

    let (run, _) = SessionRun::open_in(dir.path(), &SessionOptions::default(), false);
    let mut run = run.expect("the session opens");
    let fixed = kui_types::Size::new(600.0, 400.0);
    let opening = run
        .resolve(&host, Some(fixed), Some(fixed))
        .expect("a placement");
    assert_eq!(opening.size, None, "not resizable: its own size");
    assert_eq!(
        opening.outer,
        Frame::new(0.0, 100.0, 600.0, 400.0 + INSET),
        "not inside the display"
    );
    assert_eq!(opening.position, (0.0, 100.0 + INSET));
}

/// The close takes one last capture: a move whose turn has not ended, and
/// a live resize that has not.
#[test]
fn the_close_saves_the_frame_the_window_has() {
    let dir = TempDir::new("before-hide");
    let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    host.frame.set(Some(F1));
    part.frame_changed();
    run.before_hide(&host, &mut part);
    run.flush();
    let on = saved(&run, &host.screens.borrow()).expect("saved");
    assert_eq!((on.1.x, on.1.y), (F1.x, F1.y));

    host.post(PlacementEvent::WillStartLiveResize);
    let wider = Frame::new(F1.x, F1.y, 1000.0, 628.0);
    moved(&mut run, &host, &mut part, wider);
    run.before_hide(&host, &mut part);
    run.flush();
    let on = saved(&run, &host.screens.borrow()).expect("saved");
    assert_eq!(on.1.w, 1000.0, "the resize was lost");
}

/// A second instance (another holds the folder's lock) opens at its
/// default placement and its views on their defaults, makes no marker and
/// no window part, and writes nothing.
#[test]
fn a_second_instance_restores_and_writes_nothing() {
    // Saved in another folder: a process keeps a folder's lock once it has
    // written there.
    let first = TempDir::new("first");
    {
        let host = FakeHost::on_a(Frame::new(100.0, 100.0, 900.0, 628.0));
        let (mut run, _) = open(first.path());
        let mut part = showing(&mut run, &host);
        moved(&mut run, &host, &mut part, F1);
        run.edit(|file| {
            let window = file.window_mut("main");
            window.set_remembered("ledger.tab", 0, Some(Remembered::Int(2)), 1);
        });
        run.at_exit(true);
        run.flush();
    }
    let dir = TempDir::new("second");
    fs::create_dir_all(dir.path()).expect("the folder");
    let file = dir.path().join("session.json");
    fs::copy(first.path().join("session.json"), &file).expect("copied");
    let other = fs::File::create(dir.path().join(".kui-persist.lock")).expect("the folder's lock");
    other.try_lock().expect("the lock is free");
    let before = fs::read(&file).expect("saved");
    let host = FakeHost::on_a(F3);
    let (mut run, _) = open(dir.path());
    assert!(!run.saves());
    assert_eq!(run.resolve(&host, None, None), None, "restored a placement");
    assert!(run.after_create(&host, None).is_none(), "it would capture");
    assert!(
        run.restored_values().values.is_empty(),
        "restored remembered values"
    );
    assert!(
        run.remember_share().is_none(),
        "it would save remembered values"
    );
    run.first_frame(&host, None);
    run.at_exit(true);
    run.flush();
    assert!(!dir.path().join(kui_session::MARKER).exists());
    assert_eq!(fs::read(&file).expect("saved"), before);
}

/// A run that ends badly before its first frame keeps its marker, and the
/// next launch reads that it died restoring.
#[test]
fn an_unclean_exit_before_the_first_frame_keeps_the_marker() {
    let dir = TempDir::new("unclean");
    let host = FakeHost::on_a(F1);
    {
        let (mut run, _) = open(dir.path());
        assert_eq!(run.resolve(&host, None, None), None);
        let _part = run.after_create(&host, None).expect("saving");
        run.at_exit(false);
        run.flush();
    }
    assert!(dir.path().join(kui_session::MARKER).exists(), "removed");
    let (_run, last) = open(dir.path());
    assert_eq!(last, LastLaunch::DiedRestoring);
}

/// A marker that could not be removed at the first frame stays, and is
/// removed by a later save or at the exit, so the next launch does not read
/// that this one died. It is looked at while the folder is still read only:
/// once writable again, the save thread's retry may remove it at any time.
#[cfg(unix)]
#[test]
fn a_marker_that_stayed_is_removed_at_the_exit() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("marker-stayed");
    let marker = dir.path().join(kui_session::MARKER);
    let allow = |mode| {
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).expect("the mode");
    };
    let host = FakeHost::on_a(F1);
    let (mut run, _) = open(dir.path());
    assert_eq!(run.resolve(&host, None, None), None);
    let mut part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    // Nothing can be removed from the folder.
    allow(0o500);
    run.first_frame(&host, Some(&mut part));
    run.flush();
    assert!(marker.exists(), "the folder was still writable");
    allow(0o700);
    run.at_exit(true);
    run.flush();
    assert!(!marker.exists(), "the marker was given up");
}

/// A pull whose removal of the marker failed puts it back after `at_exit`
/// read the slot and found none: the exit's flush still removes it, so the
/// next launch does not read that this one died. The pull is held at its
/// put-back until `at_exit` has read the slot.
#[cfg(unix)]
#[test]
fn a_marker_put_back_after_the_exit_read_is_removed_at_the_exit() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    const ROLE: &str = "marker-put-back";
    let dir = TempDir::new("marker-put-back");
    let marker = dir.path().join(kui_session::MARKER);
    let allow = |mode| {
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).expect("the mode");
    };
    let (held, holding) = mpsc::channel();
    let (read, reading) = mpsc::channel();
    let reading = Mutex::new(reading);
    hold(ROLE, move |step| match step {
        Step::PutBack => {
            held.send(()).expect("the test waits");
            recv(
                &reading.lock().unwrap_or_else(PoisonError::into_inner),
                NO_HURRY,
            )
            .expect("at_exit read the slot");
        }
        Step::ExitRead => read.send(()).expect("the pull waits"),
        Step::Pull | Step::Removing | Step::Apply => {}
    });
    let options = SessionOptions {
        role: ROLE.to_owned(),
        ..SessionOptions::default()
    };
    let (run, _) = SessionRun::open_in(dir.path(), &options, true);
    let mut run = run.expect("the session opens");
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let mut part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    // Saved, so the first frame's change is the one the held pull saves.
    run.flush();
    // Nothing can be removed from the folder.
    allow(0o500);
    run.first_frame(&host, Some(&mut part));
    let failed = recv(&holding, NO_HURRY);
    allow(0o700);
    failed.expect("a pull took the marker and failed to remove it");
    run.at_exit(true);
    run.flush();
    let stayed = marker.exists();
    unhold(ROLE);
    assert!(!stayed, "the marker put back after the exit's read stayed");
}

/// Values remembered under another epoch are dropped at launch, not taken
/// for this one's; this epoch's are kept, one written before the first
/// capture too.
#[test]
fn another_epoch_drops_the_remembered_values() {
    let dir = TempDir::new("epoch");
    let host = FakeHost::on_a(F1);
    let remember = |run: &SessionRun, name: &str| {
        run.edit(|file| {
            let remember = &mut file.window_mut("main").remember;
            remember.insert(name.to_owned(), 0.28.into());
        });
    };
    for (epoch, to, want) in [(1, F3, 1), (1, F1, 2), (2, F3, 1)] {
        let options = SessionOptions {
            epoch,
            ..SessionOptions::default()
        };
        let (run, _) = SessionRun::open_in(dir.path(), &options, true);
        let mut run = run.expect("the session opens");
        let _ = run.resolve(&host, None, None);
        let mut part = run.after_create(&host, None).expect("saving");
        remember(&run, "early");
        run.first_frame(&host, Some(&mut part));
        moved(&mut run, &host, &mut part, to);
        run.flush();
        let kept = run.read(|file| file.window("main").map(|window| window.remember.len()));
        assert_eq!(kept, Some(want), "at epoch {epoch}");
        remember(&run, "late");
        run.at_exit(true);
        run.flush();
    }
}

/// What a step of a recording left saved: the display's UUID, the frame
/// and the restore frame in global points, and the state.
type Saved = (String, Frame, Frame, WindowState);

/// A recording of what the main thread saw (`tests/data`): its header
/// (the screens and the window's first frame), then its lines in order.
struct Recording {
    header: Value,
    lines: Vec<Value>,
}

impl Recording {
    fn parse(text: &str) -> Self {
        let mut lines = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"));
        Self {
            header: lines.next().expect("a header"),
            lines: lines.collect(),
        }
    }

    fn screens(&self) -> Vec<HostScreen> {
        Self::screens_of(&self.header)
    }

    fn screens_of(line: &Value) -> Vec<HostScreen> {
        let screens = line["screens"].as_array().expect("screens");
        let one = |s: &Value| {
            let id = display_of(&s["id"]);
            let visible = frame_of(&s["visible"]);
            HostScreen {
                frame: frame_of(&s["frame"]),
                ..screen(id, &id.to_string(), visible, s["main"] == true)
            }
        };
        screens.iter().map(one).collect()
    }

    /// Runs the session over the recording as the runner does: winit's
    /// moves, resizes and scale changes mark the frame, and at each turn's
    /// end the session takes the turn's notifications and reads the window
    /// as it was then. A run can die at any turn, so a capture that says
    /// the window is normal must hold its normal frame at each one. What
    /// each step left saved.
    fn replay(&self, dir: &Path) -> Vec<(String, Saved)> {
        let host = FakeHost::on_a(frame_of(&self.header["frame"]));
        *host.screens.borrow_mut() = self.screens();
        let (mut run, _) = open(dir);
        let mut part = showing(&mut run, &host);
        let mut left = Vec::new();
        let mut step = None;
        for line in &self.lines {
            if let Some(next) = line["step"].as_str() {
                if let Some(done) = step.replace(next.to_owned()) {
                    left.push((done, self.saved_now(&run)));
                }
            } else if let Some(note) = line["note"].as_str() {
                host.post(event_of(note));
            } else if line["screens"].is_array() {
                *host.screens.borrow_mut() = Self::screens_of(line);
            } else if let Some(event) = line["event"].as_str() {
                if matches!(event, "Moved" | "Resized" | "ScaleFactorChanged") {
                    part.frame_changed();
                }
            } else {
                host.display.set(Some(display_of(&line["turn"])));
                host.frame.set(Some(frame_of(&line["frame"])));
                host.zoomed.set(line["zoomed"] == true);
                host.full_screen.set(line["full_screen"] == true);
                let _ = run.settle(&host, &mut part);
                if let Some((frame, restore, WindowState::Normal)) = part.captured() {
                    assert_eq!(
                        frame, restore,
                        "a transition's frame saved, {step:?}: {line}"
                    );
                }
            }
        }
        left.push((step.expect("a step"), self.saved_now(&run)));
        left
    }

    fn saved_now(&self, run: &SessionRun) -> Saved {
        run.flush();
        let screens = self.screens();
        let sets = run.read(|file| file.window("main").map(|w| w.placements.sets.len()));
        assert_eq!(sets, Some(1), "no display came or went");
        let placement = placement(run, &screens).expect("a placement");
        let uuid = placement.display.uuid.expect("a UUID");
        let on = screens
            .iter()
            .find(|screen| screen.uuid.as_ref() == Some(&uuid))
            .expect("a connected display");
        let global = |r: Rect| Frame::new(r.x + on.frame.x, r.y + on.frame.y, r.w, r.h);
        let (frame, restore) = (global(placement.frame), global(placement.restore));
        (uuid, frame, restore, placement.state)
    }

    /// The restore frame after each step if every move and resize that
    /// reads as neither zoomed nor held were kept: the rule this recording
    /// must show to be wrong.
    fn kept_at_each_event(&self) -> Vec<(String, Frame)> {
        let mut restore = frame_of(&self.header["frame"]);
        let mut left: Vec<(String, Frame)> = Vec::new();
        for line in &self.lines {
            if let Some(step) = line["step"].as_str() {
                left.push((step.to_owned(), restore));
            } else if matches!(line["event"].as_str(), Some("Moved" | "Resized"))
                && line["zoomed"] == false
            {
                restore = frame_of(&line["frame"]);
                if let Some(last) = left.last_mut() {
                    last.1 = restore;
                }
            }
        }
        left
    }
}

fn display_of(id: &Value) -> u32 {
    u32::try_from(id.as_u64().expect("a display id")).expect("a display id")
}

fn frame_of(frame: &Value) -> Frame {
    let at = |i: usize| frame[i].as_f64().expect("a number");
    Frame::new(at(0), at(1), at(2), at(3))
}

fn event_of(name: &str) -> PlacementEvent {
    match name {
        "WillStartLiveResize" => PlacementEvent::WillStartLiveResize,
        "DidEndLiveResize" => PlacementEvent::DidEndLiveResize,
        "WillEnterFullScreen" => PlacementEvent::WillEnterFullScreen,
        "DidEnterFullScreen" => PlacementEvent::DidEnterFullScreen,
        "DidExitFullScreen" => PlacementEvent::DidExitFullScreen,
        "ScreensChanged" => PlacementEvent::ScreensChanged,
        _ => panic!("an unknown notification: {name}"),
    }
}

/// Test 57: the orders AppKit and winit really send, recorded on macOS,
/// for zooms (by the button, a double click and winit), full screen (by
/// winit and the button), a drag, a live resize, and a drag of a zoomed
/// window: after each step the restore frame is the last normal frame,
/// never one a transition passed through.
#[test]
fn restore_frame_ignores_transitions() {
    use WindowState::{FullScreen, Normal, Zoomed};
    let recording = Recording::parse(include_str!("../../tests/data/placement-recorded.jsonl"));
    let opened = Frame::new(306.0, 98.0, 900.0, 632.0);
    let zoomed = Frame::new(0.0, 33.0, 1512.0, 889.0);
    let full = Frame::new(0.0, 33.0, 1512.0, 949.0);
    let dragged = Frame::new(425.0, 177.0, 900.0, 632.0);
    let resized = Frame::new(328.0, 177.0, 997.0, 632.0);
    // A zoomed window dragged is normal, at the size it had.
    let unzoomed = |x, y| Frame::new(x, y, 1512.0, 889.0);
    let normal = |frame| (frame, frame, Normal);
    let wanted = [
        ("key", normal(opened)),
        ("zoom-button", (zoomed, opened, Zoomed)),
        ("unzoom-button", normal(opened)),
        ("dblclick-title", (zoomed, opened, Zoomed)),
        ("dblclick-title-again", normal(opened)),
        ("zoom-winit", (zoomed, opened, Zoomed)),
        ("unzoom-winit", normal(opened)),
        ("full-screen-winit", (full, opened, FullScreen)),
        ("exit-full-screen-winit", normal(opened)),
        ("full-screen-button", (full, opened, FullScreen)),
        ("exit-full-screen-after-button", normal(opened)),
        ("drag", normal(dragged)),
        ("resize-left-edge", normal(resized)),
        ("zoom-then-drag", (zoomed, resized, Zoomed)),
        ("zoom-then-drag-press", normal(unzoomed(155.0, 93.0))),
        ("tile-left-by-drag", normal(unzoomed(-755.0, 462.0))),
        ("drag-out-of-tile", normal(unzoomed(-556.0, 611.0))),
        ("move-winit", normal(unzoomed(-516.0, 611.0))),
        ("end", normal(unzoomed(-516.0, 611.0))),
    ];
    let dir = TempDir::new("recorded");
    let left = recording.replay(dir.path());
    assert_eq!(left.len(), wanted.len(), "the recording's steps");
    for ((step, left), (name, (frame, restore, state))) in left.into_iter().zip(wanted) {
        assert_eq!(step, name);
        assert_eq!(left, ("1".to_owned(), frame, restore, state), "{step}");
    }

    // The recording can tell: a rule that keeps each frame as it comes is
    // wrong at every transition made by AppKit's own loop and at each
    // entry of full screen.
    let naive = recording.kept_at_each_event();
    let wrong: Vec<&str> = naive
        .iter()
        .zip(wanted)
        .filter(|((_, kept), (_, (_, restore, _)))| kept != restore)
        .map(|((step, _), _)| step.as_str())
        .collect();
    assert_eq!(
        wrong,
        [
            "zoom-button",
            "dblclick-title",
            "full-screen-winit",
            "full-screen-button",
        ],
        "the steps the recording tells the rules apart at"
    );
}

/// Test 57 with two displays, recorded too: the placement is keyed on the
/// display the window ended on, from the turn the drag crossed over; full
/// screen on it keeps the restore frame there; the built-in display's
/// visible frame changing height (888, 889 and 949 points) makes no new
/// display set; a window tiled on the left half reads as not zoomed, so it
/// is saved as a normal window of that frame.
#[test]
fn a_drag_to_another_display_is_saved_on_it() {
    use WindowState::{FullScreen, Normal};
    let recording = Recording::parse(include_str!("../../tests/data/placement-displays.jsonl"));
    let dir = TempDir::new("displays");
    let opened = Frame::new(200.0, 98.0, 900.0, 632.0);
    let there = Frame::new(2022.0, -1006.0, 900.0, 632.0);
    let full = Frame::new(1512.0, -1080.0, 1920.0, 1080.0);
    let tiled = Frame::new(0.0, 33.0, 756.0, 889.0);
    // AppKit gives the window its size back, one point taller.
    let untiled = Frame::new(120.0, 182.0, 900.0, 633.0);
    let normal = |uuid, frame| (uuid, frame, frame, Normal);
    let wanted = [
        ("key", normal("1", opened)),
        ("drag-to-other-display", normal("2", there)),
        (
            "full-screen-on-other-display",
            ("2", full, there, FullScreen),
        ),
        ("exit-full-screen-on-other-display", normal("2", there)),
        ("drag-back", normal("1", opened)),
        ("tile-left-by-drag", normal("1", tiled)),
        ("drag-out-of-tile", normal("1", untiled)),
        ("end", normal("1", untiled)),
    ];
    let left = recording.replay(dir.path());
    assert_eq!(left.len(), wanted.len(), "the recording's steps");
    for ((step, left), (name, (uuid, frame, restore, state))) in left.into_iter().zip(wanted) {
        assert_eq!(step, name);
        assert_eq!(left, (uuid.to_owned(), frame, restore, state), "{step}");
    }
}

/// Launch after launch, a window opens at one frame, though the Dock is
/// read one point smaller as the app starts than once its icon is in it
/// (recorded: a visible height of 888 points, then 889): with the Dock at
/// the bottom, a window tiled over the whole height (a point shorter, from
/// the first launch on), one parked partly off the edges (inside, from the
/// first launch on), one on the other display and one at half points; with
/// the Dock at the left, one against it and one parked.
#[test]
fn launches_do_not_walk_the_window() {
    let recording = Recording::parse(include_str!("../../tests/data/placement-displays.jsonl"));
    let recorded = recording.screens();
    let dock = |visible: Frame| {
        let mut screens = recorded.clone();
        screens[0].visible = visible;
        screens
    };
    let parked = Frame::new(-450.0, 461.0, 900.0, 632.0);
    let cases = [
        (
            "the Dock at the bottom",
            recorded.clone(),
            dock(Frame::new(0.0, 33.0, 1512.0, 889.0)),
            vec![
                (
                    1,
                    Frame::new(0.0, 33.0, 756.0, 889.0),
                    Frame::new(0.0, 33.0, 756.0, 888.0),
                ),
                (
                    1,
                    parked,
                    Frame::new(0.0, 33.0 + 888.0 - 632.0, 900.0, 632.0),
                ),
                (
                    2,
                    Frame::new(2022.0, -1006.0, 900.0, 632.0),
                    Frame::new(2022.0, -1006.0, 900.0, 632.0),
                ),
                (
                    1,
                    Frame::new(120.5, 182.5, 900.5, 632.5),
                    Frame::new(120.5, 182.5, 900.5, 632.5),
                ),
            ],
        ),
        (
            "the Dock at the left",
            dock(Frame::new(70.0, 33.0, 1442.0, 949.0)),
            dock(Frame::new(71.0, 33.0, 1441.0, 949.0)),
            vec![
                (
                    1,
                    Frame::new(71.0, 33.0, 720.0, 949.0),
                    Frame::new(71.0, 33.0, 720.0, 949.0),
                ),
                (
                    1,
                    parked,
                    Frame::new(70.0, 33.0 + 949.0 - 632.0, 900.0, 632.0),
                ),
            ],
        ),
    ];
    for (case, opens, settled, frames) in cases {
        for (display, frame, opened) in frames {
            let dir = TempDir::new("walk");
            let host = FakeHost::on_a(frame);
            host.display.set(Some(display));
            host.screens.borrow_mut().clone_from(&settled);
            let (mut run, _) = open(dir.path());
            let mut part = showing(&mut run, &host);
            moved(&mut run, &host, &mut part, frame);
            run.at_exit(true);
            run.flush();
            drop(run);
            for launch in 1..=5 {
                host.screens.borrow_mut().clone_from(&opens);
                let (mut run, _) = open(dir.path());
                let opening = run.resolve(&host, None, None).expect("a placement");
                // AppKit puts the title bar above the content asked for.
                let ((x, y), (w, h)) = (opening.position, opening.size.expect("a size"));
                host.frame.set(Some(Frame::new(x, y - INSET, w, h + INSET)));
                let mut part = run.after_create(&host, Some(&opening)).expect("saving");
                run.first_frame(&host, Some(&mut part));
                host.screens.borrow_mut().clone_from(&settled);
                host.post(PlacementEvent::ScreensChanged);
                let _ = run.settle(&host, &mut part);
                assert_eq!(host.frame.get(), Some(opened), "launch {launch}, {case}");
                run.at_exit(true);
                run.flush();
            }
        }
    }
}

/// The Dock's point bounds the shrink: a window tiled over the whole
/// height, launched while the visible height reads 888, 889, 888, 889 and
/// 888 points by turns, changes its height at most once and never grows
/// past the frame saved: it opens at the smallest visible height it has
/// met, and keeps it.
#[test]
fn a_dock_point_shrinks_a_tiled_window_once() {
    let recording = Recording::parse(include_str!("../../tests/data/placement-displays.jsonl"));
    let recorded = recording.screens();
    let dock = |height: f64| {
        let mut screens = recorded.clone();
        screens[0].visible = Frame::new(0.0, 33.0, 1512.0, height);
        screens
    };
    let tiled = Frame::new(0.0, 33.0, 756.0, 889.0);
    let dir = TempDir::new("dock-point");
    let host = FakeHost::on_a(tiled);
    host.screens.borrow_mut().clone_from(&dock(889.0));
    let (mut run, _) = open(dir.path());
    let mut part = showing(&mut run, &host);
    moved(&mut run, &host, &mut part, tiled);
    run.at_exit(true);
    run.flush();
    drop(run);
    let mut heights = vec![tiled.h];
    for visible in [888.0, 889.0, 888.0, 889.0, 888.0] {
        host.screens.borrow_mut().clone_from(&dock(visible));
        let (mut run, _) = open(dir.path());
        let opening = run.resolve(&host, None, None).expect("a placement");
        // AppKit puts the title bar above the content asked for.
        let ((x, y), (w, h)) = (opening.position, opening.size.expect("a size"));
        host.frame.set(Some(Frame::new(x, y - INSET, w, h + INSET)));
        let mut part = run.after_create(&host, Some(&opening)).expect("saving");
        run.first_frame(&host, Some(&mut part));
        run.before_hide(&host, &mut part);
        run.at_exit(true);
        run.flush();
        heights.push(host.frame.get().expect("a frame").h);
    }
    let changes = heights
        .windows(2)
        .filter(|pair| (pair[0] - pair[1]).abs() > f64::EPSILON)
        .count();
    assert!(
        changes <= 1,
        "the height changed more than once: {heights:?}"
    );
    assert!(
        heights.iter().all(|&h| h <= tiled.h),
        "the height grew past the frame saved: {heights:?}"
    );
    assert_eq!(
        heights.last(),
        Some(&888.0),
        "not the smallest visible height met: {heights:?}"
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
    run.at_exit(true);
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

/// Lets a held pull go when dropped, however the test ends: the save
/// thread is the process's, shared with every other test.
pub(crate) struct LetGo(std::sync::mpsc::Sender<()>);

impl Drop for LetGo {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// A run, in `dir`, at the end of its exit's `at_exit`, whose marker a pull
/// put back after `at_exit` read the slot, with every pull after that
/// put-back held at its start until the [`LetGo`] drops: a flush cannot
/// reach a pull, and times out. The first pull is held at its put-back
/// until `at_exit` has read the slot; when this returns, the next pull has
/// started, so the put-back is done. The marker's path comes back too.
#[cfg(unix)]
pub(crate) fn a_run_whose_flush_misses_a_put_back(
    dir: &Path,
    role: &str,
) -> (SessionRun, PathBuf, LetGo) {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    let marker = dir.join(kui_session::MARKER);
    let allow = |mode| {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).expect("the mode");
    };
    let (held, holding) = mpsc::channel();
    let (read, reading) = mpsc::channel();
    let (next, next_started) = mpsc::channel();
    let (let_go, letting_go) = mpsc::channel();
    let let_go = LetGo(let_go);
    let reading = Mutex::new(reading);
    let letting_go = Mutex::new(letting_go);
    let put_back = AtomicBool::new(false);
    hold(role, move |step| match step {
        Step::PutBack => {
            put_back.store(true, Ordering::Release);
            held.send(()).expect("the test waits");
            recv(
                &reading.lock().unwrap_or_else(PoisonError::into_inner),
                NO_HURRY,
            )
            .expect("at_exit read the slot");
        }
        Step::ExitRead => read.send(()).expect("the pull waits"),
        Step::Pull if put_back.load(Ordering::Acquire) => {
            let _ = next.send(());
            let _ = recv(
                &letting_go.lock().unwrap_or_else(PoisonError::into_inner),
                NO_HURRY,
            );
        }
        Step::Pull | Step::Removing | Step::Apply => {}
    });
    let options = SessionOptions {
        role: role.to_owned(),
        ..SessionOptions::default()
    };
    let (run, _) = SessionRun::open_in(dir, &options, true);
    let mut run = run.expect("the session opens");
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let mut part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    run.flush();
    // Nothing can be removed from the folder.
    allow(0o500);
    run.first_frame(&host, Some(&mut part));
    let failed = recv(&holding, NO_HURRY);
    allow(0o700);
    failed.expect("a pull took the marker and failed to remove it");
    run.at_exit(true);
    // The change at_exit made asks for one more save; its pull is held.
    let flushed = run.flush_within(Duration::from_millis(300));
    assert_eq!(
        flushed,
        kui_persist::Flushed::TimedOut,
        "the flush reached the pull"
    );
    recv(&next_started, NO_HURRY).expect("no pull came after the put-back");
    (run, marker, let_go)
}

/// A launch that dies while restoring (an unclean exit before the first
/// frame) keeps its marker: the step after the flush does not remove it,
/// so the next launch starts from the defaults.
#[test]
fn a_marker_kept_at_an_unclean_exit_stays_after_the_flush() {
    let dir = TempDir::new("marker-kept");
    let marker = dir.path().join(kui_session::MARKER);
    let (mut run, _) = open(dir.path());
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let _part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    run.at_exit(false);
    run.flush_within(Duration::from_mins(2));
    run.after_exit_flush();
    assert!(
        marker.exists(),
        "the marker of a launch that died restoring went"
    );
}

/// A clean exit whose own removal of the marker fails (here before the
/// first frame) leaves it to the step after the flush, which removes it:
/// the next launch does not read a clean exit as a death while restoring.
#[cfg(unix)]
#[test]
fn a_marker_the_exit_failed_to_remove_is_removed_after_the_flush() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("marker-exit-retry");
    let marker = dir.path().join(kui_session::MARKER);
    let allow = |mode| {
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).expect("the mode");
    };
    let (mut run, _) = open(dir.path());
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let _part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    run.flush_within(Duration::from_mins(2));
    // Nothing can be removed from the folder while the exit tries.
    allow(0o500);
    run.at_exit(true);
    allow(0o700);
    let after_exit = marker.exists();
    run.flush_within(Duration::from_mins(2));
    run.after_exit_flush();
    assert!(after_exit, "the exit's removal failed");
    assert!(
        !marker.exists(),
        "the marker the exit failed to remove stayed"
    );
}

/// A clean exit whose own removal of the marker fails puts it back marked
/// to be finished: when the run's flush saves (here a remembered value
/// changed the store), that save's pull removes it, before the step after
/// the flush.
#[cfg(unix)]
#[test]
fn a_marker_the_exit_failed_to_remove_goes_with_the_flushs_pull() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("marker-exit-pull");
    let marker = dir.path().join(kui_session::MARKER);
    let allow = |mode| {
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).expect("the mode");
    };
    let (mut run, _) = open(dir.path());
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let _part = run.after_create(&host, None).expect("saving");
    run.flush_within(Duration::from_mins(2));
    allow(0o500);
    run.at_exit(true);
    allow(0o700);
    let after_exit = marker.exists();
    run.edit(|file| {
        let window = file.window_mut("main");
        window.remember.insert("ledger.tab".to_owned(), 2.into());
    });
    run.flush_within(Duration::from_mins(2));
    let after_flush = marker.exists();
    run.after_exit_flush();
    assert!(after_exit, "the exit's removal failed");
    assert!(!after_flush, "the flush's pull did not remove the marker");
}

/// Once a pull has removed the launch's marker, the step after the flush
/// leaves the path alone: a marker made there since is another instance's
/// (on a volume without file locks, or in a folder whose lock another
/// instance took), and stays, so that instance's death while restoring is
/// still read.
#[test]
fn another_instances_marker_made_after_the_pull_stays_after_the_exit() {
    let dir = TempDir::new("marker-another-instance");
    let marker = dir.path().join(kui_session::MARKER);
    let (mut run, _) = open(dir.path());
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let mut part = run.after_create(&host, None).expect("saving");
    run.flush_within(Duration::from_mins(2));
    run.first_frame(&host, Some(&mut part));
    run.flush_within(Duration::from_mins(2));
    assert!(
        !marker.exists(),
        "the first frame's pull removed the marker"
    );
    fs::write(&marker, b"another instance").expect("another instance's marker");
    run.at_exit(true);
    run.flush_within(Duration::from_mins(2));
    run.after_exit_flush();
    assert!(marker.exists(), "another instance's marker was removed");
}

/// A pull still removing the marker as the run ends (held there across
/// the exit: the flush ended first, its bound passed while the save thread
/// could not run): the step after the flush removes the file itself, so a
/// clean exit leaves no marker though that pull's removal has not run.
#[cfg(unix)]
#[test]
fn a_marker_a_pull_still_removes_at_the_exit_is_removed_after_the_flush() {
    use std::sync::mpsc;

    const ROLE: &str = "marker-still-removing";
    let dir = TempDir::new("marker-still-removing");
    let marker = dir.path().join(kui_session::MARKER);
    let (removing, taken) = mpsc::channel();
    let (let_go, letting_go) = mpsc::channel();
    let let_go = LetGo(let_go);
    let letting_go = Mutex::new(letting_go);
    hold(ROLE, move |step| {
        if step == Step::Removing {
            let _ = removing.send(());
            let _ = recv(
                &letting_go.lock().unwrap_or_else(PoisonError::into_inner),
                NO_HURRY,
            );
        }
    });
    let options = SessionOptions {
        role: ROLE.to_owned(),
        ..SessionOptions::default()
    };
    let (run, _) = SessionRun::open_in(dir.path(), &options, true);
    let mut run = run.expect("the session opens");
    let host = FakeHost::on_a(F1);
    assert_eq!(run.resolve(&host, None, None), None);
    let mut part = run.after_create(&host, None).expect("saving");
    assert!(marker.exists());
    // Saved, so the first frame's change is the one the held pull saves.
    run.flush_within(Duration::from_mins(2));
    run.first_frame(&host, Some(&mut part));
    let took = recv(&taken, NO_HURRY);
    run.at_exit(true);
    let flushed = run.flush_within(Duration::from_millis(300));
    run.after_exit_flush();
    let stayed = marker.exists();
    drop(let_go);
    unhold(ROLE);
    took.expect("a pull took the marker");
    assert_eq!(
        flushed,
        kui_persist::Flushed::TimedOut,
        "the flush reached past the held pull"
    );
    assert!(!stayed, "the marker a pull still held at the exit stayed");
}

/// A marker a pull put back after `at_exit` read the slot, when the run's
/// flush does not reach the next pull (here it times out: that pull is held
/// at its start), is removed by the step after the flush.
#[cfg(unix)]
#[test]
fn a_marker_the_exit_flush_did_not_reach_is_removed_after_it() {
    const ROLE: &str = "marker-after-flush";
    let dir = TempDir::new("marker-after-flush");
    let (run, marker, let_go) = a_run_whose_flush_misses_a_put_back(dir.path(), ROLE);
    run.after_exit_flush();
    let stayed = marker.exists();
    drop(let_go);
    unhold(ROLE);
    assert!(!stayed, "the marker the flush did not reach stayed");
}

/// Test 37 (`unknown_entries_kept`) and the remembered values' way through
/// the session: the window's table is given the last run's values and the
/// next run's number; what it writes reaches the file through the pull,
/// with this run as its last claim; a value no view claimed this run (a
/// tab never opened) is saved again as it was.
#[test]
fn remembered_values_round_trip_and_unclaimed_ones_stay() {
    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    let dir = TempDir::new("remember");
    let host = FakeHost::on_a(F1);
    {
        let (mut run, _) = open(dir.path());
        let _ = run.resolve(&host, None, None);
        run.edit(|file| {
            let window = file.window_mut("main");
            window.set_remembered("ledger.split", 0, Some(Remembered::Num(0.28)), 3);
            window.set_remembered("inspector.tab", 0, Some(Remembered::Int(2)), 2);
            window.runs = 3;
        });
        run.at_exit(true);
        run.flush_within(Duration::from_mins(2));
    }
    let (mut run, _) = open(dir.path());
    let _ = run.resolve(&host, None, None);
    let restored = run.restored_values();
    let mut phases = Phases::new(Config::default(), || {}, ());
    restored.restore(&mut phases.lease());
    let split = phases.lease().remember_slot(SPLIT, 0);
    assert_eq!(phases.lease().restored(split), Some(Remembered::Num(0.28)));
    phases.lease().remember(split, Remembered::Num(0.5));
    let share = run.remember_share().expect("a saving session");
    let copied = phases.take_remembered(
        &mut share
            .hand_off
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    assert!(copied);
    (share.changed)();
    run.flush_within(Duration::from_mins(2));
    let (values, runs) = run.read(|file| {
        let window = file.window("main").expect("the role");
        let values: Vec<_> = window
            .remembered()
            .map(|(key, sub, value, seen)| (key.to_owned(), sub, value, seen))
            .collect();
        (values, window.runs)
    });
    assert_eq!(
        values,
        [
            ("inspector.tab".to_owned(), 0, Remembered::Int(2), 2),
            ("ledger.split".to_owned(), 0, Remembered::Num(0.5), 4),
        ]
    );
    assert_eq!(runs, 4);
}

/// An app at a non-zero epoch whose first save holds remembered values
/// alone (no placement recorded yet) stamps its epoch with them: the next
/// launch, at the same epoch, restores them instead of dropping them as
/// another epoch's.
#[test]
fn a_value_only_first_save_keeps_the_apps_epoch() {
    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    let dir = TempDir::new("epoch-values");
    let host = FakeHost::on_a(F1);
    let options = SessionOptions {
        epoch: 3,
        ..SessionOptions::default()
    };
    {
        let (run, _) = SessionRun::open_in(dir.path(), &options, true);
        let mut run = run.expect("the session opens");
        let _ = run.resolve(&host, None, None);
        let mut phases = Phases::new(Config::default(), || {}, ());
        let split = phases.lease().remember_slot(SPLIT, 0);
        phases.lease().remember(split, Remembered::Num(0.28));
        let share = run.remember_share().expect("a saving session");
        assert!(
            phases.take_remembered(
                &mut share
                    .hand_off
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
            )
        );
        (share.changed)();
        run.flush_within(Duration::from_mins(2));
        let saved = run.read(|file| {
            file.window("main")
                .map(|window| (window.epoch, window.placements.last.is_none()))
        });
        assert_eq!(saved, Some((3, true)), "values alone, at the app's epoch");
        run.at_exit(true);
        run.flush_within(Duration::from_mins(2));
    }
    let (run, _) = SessionRun::open_in(dir.path(), &options, true);
    let mut run = run.expect("the session opens");
    let _ = run.resolve(&host, None, None);
    let mut phases = Phases::new(Config::default(), || {}, ());
    run.restored_values().restore(&mut phases.lease());
    let split = phases.lease().remember_slot(SPLIT, 0);
    assert_eq!(
        phases.lease().restored(split),
        Some(Remembered::Num(0.28)),
        "the next launch dropped the values as another epoch's"
    );
}

/// The pull holds the window's hand-off only to copy the changes out: it
/// writes them to the file with the lock let go, so a step end on the UI
/// thread never waits on the file's maps and strings.
#[cfg(unix)]
#[test]
fn the_pull_writes_the_remembered_values_with_the_hand_off_let_go() {
    const ROLE: &str = "remember-apply";
    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    let dir = TempDir::new("remember-apply");
    let host = FakeHost::on_a(F1);
    let options = SessionOptions {
        role: ROLE.to_owned(),
        ..SessionOptions::default()
    };
    let (run, _) = SessionRun::open_in(dir.path(), &options, true);
    let mut run = run.expect("the session opens");
    let _ = run.resolve(&host, None, None);
    let share = run.remember_share().expect("a saving session");
    let hand_off = Arc::clone(&share.hand_off);
    // Each apply: whether the hand-off's lock was free.
    let applies = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&applies);
    hold(ROLE, move |step| {
        if step == Step::Apply {
            let free = hand_off.try_lock().is_ok();
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(free);
        }
    });
    let mut phases = Phases::new(Config::default(), || {}, ());
    let split = phases.lease().remember_slot(SPLIT, 0);
    for value in [0.28, 0.3] {
        phases.lease().remember(split, Remembered::Num(value));
        assert!(
            phases.take_remembered(
                &mut share
                    .hand_off
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
            )
        );
        (share.changed)();
        run.flush_within(Duration::from_mins(2));
    }
    unhold(ROLE);
    let applies = applies
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(applies, [true, true], "an apply held the hand-off's lock");
    let saved = run.read(|file| {
        file.window(ROLE)
            .and_then(|window| window.remembered().next().map(|(_, _, value, _)| value))
    });
    assert_eq!(saved, Some(Remembered::Num(0.3)));
}

/// A launch that claims its remembered values and changes none hands
/// nothing over: the session's file is not written again (its time and
/// its bytes stay), and the run does not count.
#[test]
fn a_launch_that_changes_no_value_leaves_the_file_alone() {
    const SPLIT: RememberKey = RememberKey::new("ledger.split");
    let dir = TempDir::new("remember-unchanged");
    let host = FakeHost::on_a(F1);
    let file = dir.path().join("session.json");
    {
        let (mut run, _) = open(dir.path());
        let _ = run.resolve(&host, None, None);
        run.edit(|file| {
            let window = file.window_mut("main");
            window.set_remembered("ledger.split", 0, Some(Remembered::Num(0.28)), 3);
            window.runs = 3;
        });
        run.at_exit(true);
        run.flush_within(Duration::from_mins(2));
    }
    let before = (
        fs::metadata(&file)
            .and_then(|meta| meta.modified())
            .expect("saved"),
        fs::read(&file).expect("saved"),
    );
    let (mut run, _) = open(dir.path());
    let _ = run.resolve(&host, None, None);
    let mut phases = Phases::new(Config::default(), || {}, ());
    run.restored_values().restore(&mut phases.lease());
    let split = phases.lease().remember_slot(SPLIT, 0);
    assert_eq!(phases.lease().restored(split), Some(Remembered::Num(0.28)));
    // The view writes back the value it read: no change.
    phases.lease().remember(split, Remembered::Num(0.28));
    let share = run.remember_share().expect("a saving session");
    // As the window's step end does it.
    if phases.remembered_changed()
        && phases.take_remembered(
            &mut share
                .hand_off
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    {
        (share.changed)();
    }
    run.at_exit(true);
    run.flush_within(Duration::from_mins(2));
    let after = (
        fs::metadata(&file)
            .and_then(|meta| meta.modified())
            .expect("kept"),
        fs::read(&file).expect("kept"),
    );
    assert!(after == before, "the launch wrote the session's file again");
}

/// Test 69 (`eviction_and_epoch`), the session's half: a value the
/// window's table evicted is forgotten by the file.
#[test]
fn an_evicted_value_leaves_the_file() {
    let dir = TempDir::new("evicted");
    let host = FakeHost::on_a(F1);
    let names: Vec<String> = (0..256).map(|at| format!("view.{at}")).collect();
    {
        let (mut run, _) = open(dir.path());
        let _ = run.resolve(&host, None, None);
        run.edit(|file| {
            let window = file.window_mut("main");
            for (at, name) in names.iter().enumerate() {
                let seen = if at == 7 { 1 } else { 10 };
                window.set_remembered(name, 0, Some(Remembered::Int(1)), seen);
            }
            window.runs = 10;
        });
        run.at_exit(true);
        run.flush_within(Duration::from_mins(2));
    }
    let (mut run, _) = open(dir.path());
    let _ = run.resolve(&host, None, None);
    let mut phases = Phases::new(Config::default(), || {}, ());
    run.restored_values().restore(&mut phases.lease());
    let tab = phases
        .lease()
        .remember_slot(RememberKey::new("ledger.tab"), 0);
    phases.lease().remember(tab, Remembered::Int(3));
    let share = run.remember_share().expect("a saving session");
    assert!(
        phases.take_remembered(
            &mut share
                .hand_off
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        )
    );
    (share.changed)();
    run.flush_within(Duration::from_mins(2));
    let (has_seven, tab, count) = run.read(|file| {
        let window = file.window("main").expect("the role");
        (
            window.remember.contains_key("view.7") || window.remember_seen.contains_key("view.7"),
            window.remember.get("ledger.tab").cloned(),
            window.remember.len(),
        )
    });
    assert!(!has_seven, "the evicted value stayed");
    assert_eq!(tab, Some(Value::from(3)));
    assert_eq!(count, 256);
}

/// A last claim past the file's run count (a file edited by hand) reads as
/// the last run's: at the cap it ties with the values the last run
/// claimed, and the lowest place goes first, instead of staying the
/// freshest for that many launches.
#[test]
fn a_last_claim_past_the_run_count_reads_as_the_last_runs() {
    let dir = TempDir::new("seen-ahead");
    let host = FakeHost::on_a(F1);
    let names: Vec<String> = (0..256).map(|at| format!("view.{at:03}")).collect();
    {
        let (mut run, _) = open(dir.path());
        let _ = run.resolve(&host, None, None);
        run.edit(|file| {
            let window = file.window_mut("main");
            for (at, name) in names.iter().enumerate() {
                let seen = if at == 0 { 99 } else { 10 };
                window.set_remembered(name, 0, Some(Remembered::Int(1)), seen);
            }
            window.runs = 10;
        });
        run.at_exit(true);
        run.flush_within(Duration::from_mins(2));
    }
    let (mut run, _) = open(dir.path());
    let _ = run.resolve(&host, None, None);
    let mut phases = Phases::new(Config::default(), || {}, ());
    run.restored_values().restore(&mut phases.lease());
    let tab = phases
        .lease()
        .remember_slot(RememberKey::new("ledger.tab"), 0);
    assert_eq!(tab.index(), 0, "the claim did not take view.000's place");
}
