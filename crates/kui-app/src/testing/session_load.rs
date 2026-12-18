//! The session's loads, for `cargo perfcheck`'s `app/session_*` rows.
//!
//! A facade app keeps its session by default (its `persist` feature), so
//! these are measured with the session on (`benches/session_alloc.rs`):
//!
//! - [`WriteLoad`]: a window that claimed [`VALUES`] remembered values
//!   writes one a frame through a lease, and the frame runs: the write,
//!   the step end's hand-over under the hand-off's lock, and the session
//!   store's change mark. [`WriteLoad::off`] is its control: the same
//!   window with its session off, which a runner's window hands nothing.
//! - [`TurnLoad`]: the session's end of a main-loop turn (the runner's
//!   `about_to_wait`) with nothing changed: what every turn of a window
//!   with a session pays, idle wakes included.
//! - [`PullLoad`]: the save thread's pull with one value changed of
//!   [`VALUES`], called on the caller's thread with no store around it:
//!   what a save does under the store's lock before it serializes.
//!
//! A first claim of a value after the run's first change costs one
//! hand-over and one change mark at its step's end, the path
//! [`WriteLoad`] runs each frame; a run claims each value once, so no
//! load repeats it.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use kui_core::phase::Body;
use kui_host::window::placement::{Frame, HostScreen, HostWindow, PlacementEvent};
use kui_persist::Pull;
use kui_session::SessionFile;
use kui_types::{RememberKey, Remembered, Slot};

use super::{Env, Harness};
use crate::WindowOptions;
use crate::session::{PlacementHost, SessionOptions, SessionRun, WindowPlacement, pull_apart};

/// The values each load's window claims.
pub const VALUES: usize = 32;

/// The key the windows' values are claimed under, one sub-index each.
const KEY: RememberKey = RememberKey::new("bench.values");

/// A root that shows nothing: the loads measure the session's share, not
/// a view's.
struct Blank;

impl Body for Blank {}

/// A data folder of the load's own under the system's temporary folder,
/// removed when the load drops.
struct Folder(PathBuf);

impl Folder {
    fn new(load: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kui-session-load-{load}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A window whose setup claims [`VALUES`] values, made by `make`; the
/// slots in claim order.
fn claiming(
    make: impl FnOnce(&mut dyn FnMut(&mut crate::SetupCx<'_>) -> Blank) -> Harness,
) -> (Harness, Vec<Slot>) {
    let mut slots = Vec::with_capacity(VALUES);
    let harness = make(&mut |setup| {
        for sub in (0_u16..).take(VALUES) {
            slots.push(setup.remember_slot(KEY, sub));
        }
        Blank
    });
    assert_eq!(slots.len(), VALUES, "the setup claimed every value");
    (harness, slots)
}

/// A window that writes one of its [`VALUES`] remembered values a frame.
pub struct WriteLoad {
    harness: Harness,
    slots: Vec<Slot>,
    next: u32,
    /// The session's data folder (sessions on).
    _folder: Option<Folder>,
}

impl WriteLoad {
    /// The window with its session on, kept on disk in a folder of its
    /// own, as a runner keeps it (`Harness::with_session`), its first
    /// change saved.
    ///
    /// # Panics
    ///
    /// When the session cannot be read or saved.
    #[must_use]
    pub fn on() -> Self {
        let folder = Folder::new("write");
        let options = WindowOptions {
            session: Some(SessionOptions::default()),
            ..WindowOptions::default()
        };
        let (harness, slots) = claiming(|root| {
            Harness::with_session(Env::PANEL, options, &folder.0, |setup| root(setup))
        });
        let mut load = Self {
            harness,
            slots,
            next: 0,
            _folder: Some(folder),
        };
        load.frame();
        load.flush();
        assert!(load.saves() > 0, "the window's first change was saved");
        load
    }

    /// The same window with its session off, as a runner makes it: it
    /// hands its values to no one.
    ///
    /// # Panics
    ///
    /// When the window marks a change for a session.
    #[must_use]
    pub fn off() -> Self {
        let (harness, slots) = claiming(|root| {
            Harness::with_session_off(Env::PANEL, WindowOptions::default(), |setup| root(setup))
        });
        let mut load = Self {
            harness,
            slots,
            next: 0,
            _folder: None,
        };
        load.frame();
        assert_eq!(
            load.marks(),
            0,
            "a window with its session off marks no change"
        );
        load
    }

    /// One frame: the next value changes (through a lease, as a handler
    /// writes it), and the window runs one refresh.
    pub fn frame(&mut self) {
        let k = self.next;
        self.next = self.next.wrapping_add(1);
        let slot = self.slots[k as usize % VALUES];
        self.harness
            .edit(|lease| lease.remember(slot, Remembered::Int(i64::from(k))));
        self.harness.step();
    }

    /// Save the session now (sessions on), so the frames after start on a
    /// saved store and no save is due inside them: between samples, never
    /// inside one.
    ///
    /// # Panics
    ///
    /// When the session is not saved.
    pub fn flush(&mut self) {
        if let Some(flushed) = self.harness.session_flush() {
            assert!(
                matches!(
                    flushed,
                    kui_persist::Flushed::Saved | kui_persist::Flushed::Clean
                ),
                "the session was not saved: {flushed:?}"
            );
        }
    }

    /// The saves the session has started so far (its store's pulls): 0
    /// with the session off.
    #[must_use]
    pub fn saves(&self) -> u64 {
        self.harness.session_saves()
    }

    /// The change marks the window gave its session: one a frame with the
    /// session on, none with it off.
    #[must_use]
    pub fn marks(&self) -> u32 {
        self.harness.session_marks()
    }
}

/// AppKit as the session's turn reads it: one display, the window on it,
/// and no notification since the last turn. The notifications wait in a
/// queue the turn empties, as the placement observer's do.
struct StillHost {
    screen: HostScreen,
    window: Frame,
    events: RefCell<Vec<PlacementEvent>>,
}

/// The display's visible frame: a laptop panel under a 25-point menu bar.
const VISIBLE: Frame = Frame::new(0.0, 25.0, 1512.0, 920.0);

impl StillHost {
    fn new() -> Self {
        Self {
            screen: HostScreen {
                id: 1,
                uuid: Some("bench-display".to_owned()),
                vendor: 0,
                model: 0,
                serial: 0,
                name: "Display 1".to_owned(),
                scale: 2.0,
                frame: Frame::new(VISIBLE.x, VISIBLE.y - 25.0, VISIBLE.w, VISIBLE.h + 25.0),
                visible: VISIBLE,
                main: true,
            },
            window: Frame::new(200.0, 140.0, 900.0, 600.0),
            events: RefCell::new(Vec::new()),
        }
    }
}

impl PlacementHost for StillHost {
    fn screens(&self) -> Vec<HostScreen> {
        vec![self.screen.clone()]
    }

    fn inset(&self, _: bool) -> Option<f64> {
        Some(28.0)
    }

    fn window(&self) -> Option<HostWindow> {
        Some(HostWindow {
            frame: self.window,
            zoomed: false,
            screen: Some(self.screen.frame),
            display: Some(self.screen.id),
        })
    }

    fn full_screen(&self) -> bool {
        false
    }

    fn set_frame(&self, _: Frame) {}

    fn zoom(&self) {}

    fn set_full_screen(&self, _: bool) {}

    fn take(&self, into: &mut Vec<PlacementEvent>) {
        into.append(&mut self.events.borrow_mut());
    }
}

/// A shown window's session, at the end of a main-loop turn that changed
/// nothing.
pub struct TurnLoad {
    run: SessionRun,
    host: StillHost,
    part: WindowPlacement,
    _folder: Folder,
}

impl TurnLoad {
    /// A session in a folder of its own, its window made with nothing to
    /// restore and its first frame shown (captures on, the launch's marker
    /// removed and saved), then one turn that captures the frame it has.
    ///
    /// # Panics
    ///
    /// When the session cannot be read or saved.
    #[must_use]
    pub fn new() -> Self {
        let folder = Folder::new("turn");
        let (run, _) = SessionRun::open_in(&folder.0.join("kui"), &SessionOptions::default(), true);
        let mut run = run.expect("the session is read");
        let host = StillHost::new();
        assert!(
            run.resolve(&host, None, None).is_none(),
            "nothing to restore"
        );
        let mut part = run.after_create(&host, None).expect("a session that saves");
        run.first_frame(&host, Some(&mut part));
        part.frame_changed();
        assert!(
            run.settle(&host, &mut part).is_none(),
            "no full screen to follow"
        );
        let flushed = run.flush_within(std::time::Duration::from_mins(2));
        assert!(
            matches!(
                flushed,
                kui_persist::Flushed::Saved | kui_persist::Flushed::Clean
            ),
            "the first frame's session was not saved: {flushed:?}"
        );
        Self {
            run,
            host,
            part,
            _folder: folder,
        }
    }

    /// One turn's end with nothing changed: when to wake for a full-screen
    /// retry (never, here).
    pub fn turn(&mut self) -> Option<Instant> {
        self.run.settle(&self.host, &mut self.part)
    }

    /// The saves the session has started so far: a turn that changed
    /// nothing starts none.
    #[must_use]
    pub fn saves(&self) -> u64 {
        self.run.pulls()
    }
}

impl Default for TurnLoad {
    fn default() -> Self {
        Self::new()
    }
}

/// The save thread's pull, apart from its store, over a window that
/// writes one of its [`VALUES`] values before each.
pub struct PullLoad {
    harness: Harness,
    slots: Vec<Slot>,
    next: u32,
    pull: Pull<SessionFile>,
    file: SessionFile,
}

impl PullLoad {
    /// The window (its values handed to the harness's hand-off, which the
    /// pull drains) and a session file holding every value it claimed:
    /// each written once, and pulled. (A value claimed and never written
    /// is handed over with none, and the file holds none for it.)
    ///
    /// # Panics
    ///
    /// When the file does not hold every value the window claimed.
    #[must_use]
    pub fn new() -> Self {
        let (harness, slots) = claiming(|root| {
            Harness::with_options(Env::PANEL, WindowOptions::default(), |setup| root(setup))
        });
        let pull = pull_apart(harness.hand_off(), &SessionOptions::default());
        let mut load = Self {
            harness,
            slots,
            next: 0,
            pull,
            file: SessionFile::default(),
        };
        for _ in 0..VALUES {
            load.prepare();
            load.pull();
        }
        let held = load
            .file
            .window("main")
            .map_or(0, |window| window.remember.len());
        assert_eq!(
            held, VALUES,
            "the pulls saved every value the window claimed"
        );
        load
    }

    /// The next value changes and the window runs a refresh, which hands
    /// it over: what the next pull finds.
    pub fn prepare(&mut self) {
        let k = self.next;
        self.next = self.next.wrapping_add(1);
        let slot = self.slots[k as usize % VALUES];
        self.harness
            .edit(|lease| lease.remember(slot, Remembered::Int(i64::from(k))));
        self.harness.step();
    }

    /// One pull: the hand-off drained under its lock, and its changes
    /// written to the session file. The file, as a save then serializes
    /// it.
    pub fn pull(&mut self) -> &SessionFile {
        (self.pull)(&mut self.file);
        &self.file
    }
}

impl Default for PullLoad {
    fn default() -> Self {
        Self::new()
    }
}
