//! A window's session at the run's edges (design 1.12 §3.7, S1b): where
//! the window opens, what it records as it moves, and the guard against a
//! launch that dies while it restores.
//!
//! [`SessionOptions`] and [`LastLaunch`] are always here. With the
//! `session` feature, [`SessionRun`] reads kui-session's `session.json` in
//! KUI's own subfolder of the app's data folder (`<data>/kui`) once at
//! launch, opens the window at its saved placement, records its frame as
//! it moves, and finishes the launch's marker once the first frame has
//! presented. Without the feature no run makes one.
//!
//! The session runs only when the feature is on, the window's options ask
//! for it ([`crate::WindowOptions::session`]), the environment does not
//! turn it off (`KUI_SESSION=off`: measuring runs and window tests open at
//! their own placement), and the app's identity has a data folder.
//!
//! Every step runs on the main thread. AppKit is reached only through
//! [`PlacementHost`] (the window, its observer and the screens), so the
//! steps run in tests without a window.

/// A window's session: what [`crate::WindowOptions::session`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    /// The window's role, its key in the session: `"main"` for an app's
    /// one window.
    pub role: String,
    /// The app's version of what its remembered view values mean: values
    /// saved under another epoch are not restored.
    pub epoch: u32,
}

impl Default for SessionOptions {
    /// The app's one window, `"main"`, at epoch 0.
    fn default() -> Self {
        Self {
            role: "main".to_owned(),
            epoch: 0,
        }
    }
}

/// How the last launch's restore ended, as this run's session read it
/// ([`crate::LaunchCx::last_launch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LastLaunch {
    /// It finished, or there was nothing to restore. Also what a second
    /// instance of the app reads, which restores nothing itself.
    Restored,
    /// It died while restoring: this launch starts from the defaults, and
    /// the session it left is set aside (`session.json.bad`).
    DiedRestoring,
    /// No session this run: the feature is off, the options ask for none,
    /// `KUI_SESSION=off`, the app has no data folder, or the session could
    /// not be read.
    Off,
}

/// Whether the environment turns the session off: `KUI_SESSION=off`, and
/// only that value.
#[cfg(feature = "session")]
fn off_by_env() -> bool {
    std::env::var_os("KUI_SESSION").is_some_and(|value| value == "off")
}

/// What becomes of the launch's marker at exit ([`marker_at_exit`]).
#[cfg(feature = "session")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AtExit {
    /// The restore is over: the marker is removed.
    Finish,
    /// The launch died while restoring: the marker stays, and the next
    /// launch starts from the defaults.
    Keep,
}

/// What becomes of the marker at exit, by how the run went: `armed` (a
/// marker was made, just before the placement was applied), `restored`
/// (the first frame presented with the placement, and a saved full screen
/// was entered) and `clean` (the window opened, and its UI thread returned
/// within its bound and did not die).
///
/// Kept when the launch went wrong between the two: the window did not
/// open, or its UI thread died, panicked or was detached. Finished
/// otherwise, a quit before a covered window's first frame included.
#[cfg(feature = "session")]
pub(crate) const fn marker_at_exit(armed: bool, restored: bool, clean: bool) -> AtExit {
    if armed && !restored && !clean {
        AtExit::Keep
    } else {
        AtExit::Finish
    }
}

#[cfg(all(feature = "session", test))]
pub(crate) use run::placement_attributes;
#[cfg(all(feature = "session", feature = "testing"))]
pub(crate) use run::pull_apart;
#[cfg(all(feature = "session", any(test, feature = "testing")))]
pub(crate) use run::{PlacementHost, SessionRun, WindowPlacement};

#[cfg(feature = "session")]
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "the runner's steps run on macOS only; tests run them anywhere"
    )
)]
mod run {
    use std::path::Path;
    #[cfg(any(test, feature = "testing"))]
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use kui_core::phase::{RememberBatch, RememberChange, RememberHandOff};
    use kui_host::window::placement::{
        Frame, HostScreen, HostWindow, PlacementEvent, RestoreTracker,
    };
    use kui_persist::{Access, Durability, Pull, StoreOptions};
    use kui_session::{
        DisplaySetKey, LaunchMarker, Rect, Resolved, SavedPlacement, ScreenFacts, SessionFile,
        Size, WindowState,
    };

    use super::{AtExit, LastLaunch, SessionOptions, off_by_env};
    use crate::window::{RememberShare, Restored};

    /// What the steps read of the window and the screens, and ask of
    /// them: AppKit's on macOS ([`crate::runner`]'s), a fake in tests.
    pub(crate) trait PlacementHost {
        /// The connected screens.
        fn screens(&self) -> Vec<HostScreen>;
        /// A decorated window's title-bar height.
        fn inset(&self, resizable: bool) -> Option<f64>;
        /// The window's frame, zoom and screen now.
        fn window(&self) -> Option<HostWindow>;
        /// winit's full-screen state: set from a request on, entered or
        /// not, and from an entry's start; unset once left or failed.
        fn full_screen(&self) -> bool;
        /// Set the window's outer frame, in global points, y down (at
        /// open, while the window is hidden).
        fn set_frame(&self, frame: Frame);
        /// Zoom the window (winit's `set_maximized(true)`).
        fn zoom(&self);
        /// Ask winit for full screen, or for a window. winit drops a
        /// request for the state it holds ([`Self::full_screen`]); else it
        /// takes the state and sends AppKit the one toggle there is.
        fn set_full_screen(&self, on: bool);
        /// The placement notifications since the last take, in order.
        fn take(&self, into: &mut Vec<PlacementEvent>);
    }

    /// The session's options: view state that changes often, saved in
    /// order with no flush of the drive's cache (the exit's flush makes it
    /// durable), 200 ms after the last change, at most a second apart.
    const STORE: StoreOptions = StoreOptions {
        quiet: Duration::from_millis(200),
        ceiling: Duration::from_secs(1),
        durability: Durability::Barrier,
        pretty: true,
    };

    /// A full-screen entry that has not started this long after the
    /// request failed.
    const ENTRY_START: Duration = Duration::from_secs(1);
    /// A failed full-screen entry is asked once more after this. Longer
    /// than the move to another Space as an app launches from a full-screen
    /// one, in which every entry fails. That it takes a second is winit's
    /// own finding (0.30.13, its comment in
    /// `windowDidFailToEnterFullScreen:`), not AppKit's documentation, and
    /// was not measured here.
    const ENTRY_RETRY: Duration = Duration::from_millis(1_200);

    /// What the main thread hands the save thread, under its own lock: the
    /// newest placement, and the marker to finish. The pull takes it under
    /// the store's lock; the main thread never holds both.
    #[derive(Debug, Default)]
    struct Slot {
        /// Oldest first: the newest is written in place, the ones before
        /// it are other display sets' last, until the pull records them.
        placements: Vec<(DisplaySetKey, SavedPlacement)>,
        /// A placement the pull has not recorded.
        changed: bool,
        marker: Option<LaunchMarker>,
        /// Finish the marker at the next pull.
        finish: bool,
        /// A pull took the marker and is removing it. If the removal
        /// fails, it puts the marker back.
        removing: bool,
    }

    fn lock(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
        slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes the window's remembered changes in `batch` to its session in
    /// `file`, stamped with this run (`run`, read at the first write: the
    /// last run's plus one) and the app's `epoch`. Each value handed over
    /// was claimed this run; one handed with no value (claimed, never
    /// written) leaves the file holding none.
    fn save_remembered(
        file: &mut SessionFile,
        role: &str,
        epoch: u32,
        run: &OnceLock<u32>,
        batch: &mut RememberBatch,
    ) {
        let window = file.window_mut(role);
        let run = *run.get_or_init(|| window.runs.saturating_add(1));
        window.epoch = epoch;
        window.runs = window.runs.max(run);
        batch.apply(|change| match change {
            RememberChange::Drop { key, sub } => {
                window.set_remembered(key, sub, None, 0);
            }
            RememberChange::Set { key, sub, value } => {
                window.set_remembered(key, sub, value, run);
            }
        });
    }

    /// The window's remembered values the UI thread handed over, under
    /// their own lock (the UI thread never holds the store's).
    fn handed(remembered: &Mutex<RememberHandOff>) -> MutexGuard<'_, RememberHandOff> {
        remembered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pull: on the save thread, under the store's lock, before each
    /// save. Records the newest placements and the remembered values the
    /// window handed over, and finishes the marker once asked: a one-off
    /// file removal just after the first frame, outside the slot's lock.
    fn pull(
        slot: Arc<Mutex<Slot>>,
        remembered: Arc<Mutex<RememberHandOff>>,
        role: String,
        epoch: u32,
        #[cfg(any(test, feature = "testing"))] pulls: Arc<AtomicU64>,
    ) -> Pull<SessionFile> {
        // This run's number, read at the first hand-over: the last run's,
        // plus one. The values the window was handed came from that file.
        let run = OnceLock::new();
        // The changes copied out of the hand-off, applied once its lock is
        // let go (the UI thread takes it at a step end): made once, with
        // room for every entry, so the copy under the lock allocates
        // nothing. Only the pull takes its lock (one pull at a time, under
        // the store's), so it never waits.
        let batch = Mutex::new(RememberBatch::default());
        Box::new(move |file: &mut SessionFile| {
            #[cfg(any(test, feature = "testing"))]
            pulls.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            super::tests::step(&role, super::tests::Step::Pull);
            {
                let mut batch = batch.lock().unwrap_or_else(PoisonError::into_inner);
                // Changes a pull that panicked before its apply (kui-persist
                // catches it) left: written first. A panic inside the apply
                // loses the rest of the list it was on (a drain drops what it
                // has not given out as it unwinds); those values wait for
                // their next change.
                if !batch.is_empty() {
                    save_remembered(file, &role, epoch, &run, &mut batch);
                }
                {
                    let mut handed = handed(&remembered);
                    if !handed.is_empty() {
                        handed.drain_into(&mut batch);
                    }
                }
                if !batch.is_empty() {
                    #[cfg(test)]
                    super::tests::step(&role, super::tests::Step::Apply);
                    save_remembered(file, &role, epoch, &run, &mut batch);
                }
            }
            #[cfg(feature = "probe-placement")]
            let started = Instant::now();
            #[cfg(feature = "probe-placement")]
            let mut recorded = false;
            let marker = {
                let mut slot = lock(&slot);
                if std::mem::take(&mut slot.changed) {
                    let window = file.window_mut(&role);
                    window.epoch = epoch;
                    for (key, placement) in &slot.placements {
                        window.placements.record(key.clone(), placement.clone());
                    }
                    let older = slot.placements.len().saturating_sub(1);
                    slot.placements.drain(..older);
                    #[cfg(feature = "probe-placement")]
                    {
                        recorded = true;
                    }
                }
                if slot.finish {
                    let marker = slot.marker.take();
                    slot.removing = marker.is_some();
                    marker
                } else {
                    None
                }
            };
            #[cfg(feature = "probe-placement")]
            let (unlinking, unlinked, mut removed) =
                (Instant::now(), marker.is_some(), marker.is_some());
            if let Some(marker) = marker {
                #[cfg(test)]
                super::tests::step(&role, super::tests::Step::Removing);
                let failed = marker.finish().err();
                if let Some(error) = &failed {
                    tracing::warn!(%error, "the session's launch marker could not be removed");
                    probe!("pull marker-error={error}");
                    #[cfg(feature = "probe-placement")]
                    {
                        removed = false;
                    }
                    #[cfg(test)]
                    super::tests::step(&role, super::tests::Step::PutBack);
                }
                let mut slot = lock(&slot);
                slot.removing = false;
                if failed.is_some() {
                    // The next save tries again, or the exit's.
                    slot.marker = Some(marker);
                }
            }
            probe!(
                "pull ns={} recorded={recorded} marker_removed={removed} unlink_ns={} qos={}",
                started.elapsed().as_nanos(),
                if unlinked {
                    unlinking.elapsed().as_nanos()
                } else {
                    0
                },
                crate::probe::qos(),
            );
        })
    }

    /// The save thread's pull of a session that saves `options`'s role, on
    /// `remembered`, apart from any store: the pull load's
    /// (`testing::session_load`), which calls it on its own thread with no
    /// save around it. Its placement slot stays empty.
    #[cfg(feature = "testing")]
    pub(crate) fn pull_apart(
        remembered: Arc<Mutex<RememberHandOff>>,
        options: &SessionOptions,
    ) -> Pull<SessionFile> {
        pull(
            Arc::new(Mutex::new(Slot::default())),
            remembered,
            options.role.clone(),
            options.epoch,
            Arc::default(),
        )
    }

    /// Where a restored window opens: its content rectangle in points, y
    /// down ([`placement_attributes`]).
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(crate) struct Opening {
        /// The content's top-left (winit's `with_position`).
        pub(crate) position: (f64, f64),
        /// The content's size (winit's `with_inner_size`); `None` for a
        /// window that is not resizable, which opens at its options' size.
        pub(crate) size: Option<(f64, f64)>,
        /// The outer frame asked for, to compare with AppKit's.
        pub(crate) outer: Frame,
        /// Zoom once made (resizable windows only).
        pub(crate) zoom: bool,
        /// Enter full screen at the first frame (resizable windows only).
        pub(crate) full_screen: bool,
    }

    /// The window's opening for `resolved`, under a title bar `inset`
    /// points tall: the outer frame is the restore frame for a zoomed or
    /// full-screen window, else the frame; the content rectangle is below
    /// the title bar, its size clamped into `[min, max]` with its top-left
    /// kept. A window that is not resizable takes its position only, and
    /// opens normal. Nothing here moves the frame: `resolve` alone fits it
    /// to its display (test 58).
    pub(crate) fn placement_attributes(
        resolved: &Resolved,
        inset: f64,
        resizable: bool,
        min: Option<kui_types::Size>,
        max: Option<kui_types::Size>,
    ) -> Opening {
        let outer = match resolved.state {
            WindowState::Zoomed | WindowState::FullScreen => resolved.restore,
            _ => resolved.frame,
        };
        let outer = Frame::new(outer.x, outer.y, outer.w, outer.h);
        let content = outer.content_for_outer(inset);
        let size = resizable.then(|| {
            let (mut w, mut h) = (content.w, content.h);
            if let Some(max) = max {
                w = w.min(f64::from(max.width));
                h = h.min(f64::from(max.height));
            }
            if let Some(min) = min {
                w = w.max(f64::from(min.width));
                h = h.max(f64::from(min.height));
            }
            (w, h)
        });
        Opening {
            position: (content.x, content.y),
            size,
            outer,
            zoom: resizable && resolved.state == WindowState::Zoomed,
            full_screen: resizable && resolved.state == WindowState::FullScreen,
        }
    }

    /// kui-session's facts of a screen kui-host read.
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

    /// A placement as last captured: a capture equal to it writes nothing.
    /// The frames are global, on the screen whose whole frame is `screen` in
    /// the reading of the screens numbered `generation`.
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct Captured {
        generation: u64,
        screen: Frame,
        frame: Frame,
        restore: Frame,
        state: WindowState,
    }

    /// A full-screen entry the launch asked for (a saved full screen).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Entering {
        /// Asked at this instant; `retried` once already.
        Asked { at: Instant, retried: bool },
        /// Failed: asked again at this instant.
        Retry { at: Instant },
    }

    /// The window's part of the session: kept with the window.
    #[derive(Debug)]
    pub(crate) struct WindowPlacement {
        tracker: RestoreTracker,
        /// The notifications taken each turn (kept: no allocation once
        /// grown to a burst's size).
        events: Vec<PlacementEvent>,
        /// The whole frame of the screen the window was last on.
        screen: Option<Frame>,
        /// That screen's display number: after a rearrangement another
        /// display can have the frame. Compared within the run, never
        /// saved.
        display: Option<u32>,
        /// The whole frame of the screen the restore frame was settled on.
        settled_on: Option<Frame>,
        /// The placement may have changed since the last turn's end.
        dirty: bool,
        /// Captures write from the first frame on (after a saved full
        /// screen, once it is entered).
        capturing: bool,
        last: Option<Captured>,
        /// The reading of the screens and the screen the slot's newest
        /// placement was written for: the next for both is written in
        /// place.
        written: Option<(u64, Frame)>,
        /// A zoom was asked at open.
        zoom_asked: bool,
        /// A full screen is entered at the first frame.
        full_screen_asked: bool,
        entering: Option<Entering>,
        /// The frame asked for at open, for a restored window that opens
        /// normal: read again at the first frame.
        asked: Option<Frame>,
        /// A frame AppKit put the window at instead of the one asked for:
        /// no capture of it in the normal state is saved, so the saved
        /// placement stays until the window's frame or state changes. Any
        /// change releases it, also one AppKit makes later (the visible
        /// frame settling): that frame is then saved.
        held: Option<Frame>,
    }

    impl WindowPlacement {
        /// The last capture: the frame, the restore frame and the state.
        #[cfg(test)]
        pub(crate) fn captured(&self) -> Option<(Frame, Frame, WindowState)> {
            self.last.map(|last| (last.frame, last.restore, last.state))
        }

        /// The window's frame moved or resized (winit's `Moved`,
        /// `Resized`, a display or scale change): read at the turn's end.
        pub(crate) const fn frame_changed(&mut self) {
            self.dirty = true;
        }
    }

    /// The run's session: its store, the slot its pull reads, the screens
    /// as last read, and the marker's state. On `App`, main thread only.
    pub(crate) struct SessionRun {
        session: kui_session::Session,
        slot: Arc<Mutex<Slot>>,
        /// The window's remembered values, as its UI thread hands them
        /// over; the pull drains them.
        remembered: Arc<Mutex<RememberHandOff>>,
        role: String,
        epoch: u32,
        /// The store saves (not another instance's, read only).
        writes: bool,
        resizable: bool,
        /// The read's cost (`session/read`), logged with the first frame.
        read: Duration,
        /// The placement's cost (`session/apply_placement`): arm, screens,
        /// resolve, create, seed.
        applying: Option<Instant>,
        applied: Duration,
        screens: Vec<HostScreen>,
        facts: Vec<ScreenFacts>,
        key: DisplaySetKey,
        /// Counts the readings of the screens that differed: a placement
        /// keyed on an older one is written whole.
        generation: u64,
        /// The display set changed: read the screens before the next key.
        stale: bool,
        inset: f64,
        armed: bool,
        first_frame: bool,
        /// The launch's marker, as made: a second name for the file a pull
        /// may hold, so the step after the run's flush can remove it while a
        /// pull is still removing it
        /// ([`after_exit_flush`](Self::after_exit_flush)). Once a pull has
        /// removed it, it is not used: the path may be another instance's.
        exit_marker: Option<LaunchMarker>,
        /// The probe's sub-spans of the resolve, the after-create or the
        /// capture under way.
        #[cfg(feature = "probe-placement")]
        laps: crate::probe::Laps,
        /// The pulls the store ran, one at the start of each save
        /// ([`Self::pulls`]).
        #[cfg(any(test, feature = "testing"))]
        pulls: Arc<AtomicU64>,
    }

    impl std::fmt::Debug for SessionRun {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("SessionRun")
                .field("role", &self.role)
                .field("writes", &self.writes)
                .field("armed", &self.armed)
                .field("first_frame", &self.first_frame)
                .finish_non_exhaustive()
        }
    }

    impl SessionRun {
        /// In `run_scoped` before the app's scope: one synchronous read of
        /// `<data>/kui/session.json`, no retry. `None`, with
        /// [`LastLaunch::Off`], when the session does not run or cannot be
        /// read (logged; the window opens at its default placement).
        pub(crate) fn launch(
            options: Option<&SessionOptions>,
            data_dir: Option<&Path>,
            resizable: bool,
        ) -> (Option<Self>, LastLaunch) {
            let (Some(options), Some(data)) = (options, data_dir) else {
                return (None, LastLaunch::Off);
            };
            if off_by_env() {
                tracing::info!("KUI_SESSION=off: the window opens at its default placement");
                probe!("session off-by-env");
                return (None, LastLaunch::Off);
            }
            Self::open_in(&data.join("kui"), options, resizable)
        }

        /// The read, in `dir`.
        pub(crate) fn open_in(
            dir: &Path,
            options: &SessionOptions,
            resizable: bool,
        ) -> (Option<Self>, LastLaunch) {
            let _span = tracing::info_span!("session/read").entered();
            let started = Instant::now();
            let slot = Arc::new(Mutex::new(Slot::default()));
            let remembered = Arc::new(Mutex::new(RememberHandOff::default()));
            #[cfg(any(test, feature = "testing"))]
            let pulls = Arc::new(AtomicU64::new(0));
            let pull = pull(
                Arc::clone(&slot),
                Arc::clone(&remembered),
                options.role.clone(),
                options.epoch,
                #[cfg(any(test, feature = "testing"))]
                Arc::clone(&pulls),
            );
            match kui_session::open_with_pull(dir, STORE, pull) {
                Ok(session) => {
                    let last_launch = match session.last_launch {
                        kui_session::LastLaunch::DiedRestoring => {
                            tracing::warn!(
                                "the last launch died while restoring its window: this one \
                                 starts from the defaults, the session it left set aside"
                            );
                            LastLaunch::DiedRestoring
                        }
                        _ => LastLaunch::Restored,
                    };
                    let writes = !matches!(session.store.access(), Access::ReadOnly(_));
                    let read = started.elapsed();
                    probe!(
                        "session-read ns={} last_launch={last_launch:?} writes={writes}",
                        read.as_nanos()
                    );
                    let run = Self {
                        session,
                        slot,
                        remembered,
                        role: options.role.clone(),
                        epoch: options.epoch,
                        writes,
                        resizable,
                        read,
                        applying: None,
                        applied: Duration::ZERO,
                        screens: Vec::new(),
                        facts: Vec::new(),
                        key: DisplaySetKey::of(&[]),
                        generation: 0,
                        stale: true,
                        inset: 0.0,
                        armed: false,
                        first_frame: false,
                        exit_marker: None,
                        #[cfg(feature = "probe-placement")]
                        laps: crate::probe::Laps::start(),
                        #[cfg(any(test, feature = "testing"))]
                        pulls,
                    };
                    (Some(run), last_launch)
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        dir = %dir.display(),
                        "the session could not be read: the window opens at its default placement"
                    );
                    probe!("session-read error={error}");
                    (None, LastLaunch::Off)
                }
            }
        }

        /// Saves the store now (tests: the run's exit flush stands in).
        #[cfg(test)]
        pub(crate) fn flush(&self) -> kui_persist::Flushed {
            self.session.store.flush(Duration::from_secs(5))
        }

        /// [`flush`](Self::flush), within `within` (also the harness's
        /// end of a run, `Harness::end_run`).
        #[cfg(any(test, feature = "testing"))]
        pub(crate) fn flush_within(&self, within: Duration) -> kui_persist::Flushed {
            self.session.store.flush(within)
        }

        /// The pulls the store has run so far: one at the start of each save
        /// (tests, and the session rows' check that no save runs inside a
        /// sample).
        #[cfg(any(test, feature = "testing"))]
        pub(crate) fn pulls(&self) -> u64 {
            self.pulls.load(Ordering::Relaxed)
        }

        /// The session as the store holds it.
        #[cfg(test)]
        pub(crate) fn read<R>(&self, read: impl FnOnce(&SessionFile) -> R) -> R {
            self.session.store.read(read)
        }

        /// Changes the session as the store holds it.
        #[cfg(test)]
        pub(crate) fn edit(&self, edit: impl FnOnce(&mut SessionFile)) {
            self.session.store.update(edit);
        }

        fn refresh_screens(&mut self, host: &dyn PlacementHost) {
            self.stale = false;
            let screens = host.screens();
            if screens == self.screens {
                return;
            }
            self.screens = screens;
            self.facts = self.screens.iter().map(facts).collect();
            self.key = DisplaySetKey::of(&self.facts);
            self.generation += 1;
        }

        /// The probe's line for the screens, when their reading changed
        /// since `generation` (written after a measured span, not in it).
        #[cfg(feature = "probe-placement")]
        fn probe_screens(&self, generation: u64) {
            if self.generation != generation {
                probe!(
                    "screens gen={}{}",
                    self.generation,
                    crate::probe::screens(&self.screens)
                );
            }
        }

        /// Whether this run's session saves (not another instance's).
        pub(crate) const fn saves(&self) -> bool {
            self.writes
        }

        /// The window's remembered values the last run saved, for its
        /// setup to read: after [`Self::resolve`], which drops them when the
        /// app's epoch changed. None for another instance's session (read
        /// only), which starts on the defaults as its placement does, or
        /// after a launch that died restoring (its session set aside).
        pub(crate) fn restored_values(&self) -> Restored {
            if !self.writes {
                return Restored::default();
            }
            let values = self.session.store.read(|file| {
                file.window(&self.role).map(|window| {
                    window
                        .remembered()
                        // A last claim past the run count (a file edited by
                        // hand) reads as the last run's.
                        .map(|(key, sub, value, seen)| {
                            (key.to_owned().into(), sub, value, seen.min(window.runs))
                        })
                        .collect()
                })
            });
            Restored {
                values: values.unwrap_or_default(),
            }
        }

        /// Where the window hands its remembered values over, for a session
        /// that saves: the pull's hand-off, and the store's change mark.
        pub(crate) fn remember_share(&self) -> Option<RememberShare> {
            if !self.writes {
                return None;
            }
            let store = self.session.store.clone();
            Some(RememberShare {
                hand_off: Arc::clone(&self.remembered),
                changed: Box::new(move || store.touch()),
            })
        }

        /// In `resumed` before the window is made: make the launch's
        /// marker, read the screens and the inset, and resolve the saved
        /// placement for a window whose content size is kept within `min`
        /// and `max` (a window that is not resizable gives its one size as
        /// both). `None` opens the window at its default
        /// placement: nothing saved for the role, a launch after one that
        /// died restoring, or another instance's session (read only).
        pub(crate) fn resolve(
            &mut self,
            host: &dyn PlacementHost,
            min: Option<kui_types::Size>,
            max: Option<kui_types::Size>,
        ) -> Option<Opening> {
            if !self.writes {
                probe!("resolve read-only: default placement");
                return None;
            }
            self.applying = Some(Instant::now());
            #[cfg(feature = "probe-placement")]
            {
                self.laps = crate::probe::Laps::start();
            }
            self.session.arm();
            self.armed = true;
            if let Some(marker) = self.session.marker.take() {
                self.exit_marker = Some(marker.clone());
                lock(&self.slot).marker = Some(marker);
            }
            self.drop_another_epoch();
            lap!(self.laps, "arm");
            self.refresh_screens(host);
            lap!(self.laps, "screens");
            self.inset = host.inset(self.resizable).unwrap_or(0.0);
            lap!(self.laps, "inset");
            let min_outer = min.map_or(
                Size {
                    w: 0.0,
                    h: self.inset,
                },
                |min| Size {
                    w: f64::from(min.width),
                    h: f64::from(min.height) + self.inset,
                },
            );
            let max_outer = max.map_or(
                Size {
                    w: f64::INFINITY,
                    h: f64::INFINITY,
                },
                |max| Size {
                    w: f64::from(max.width),
                    h: f64::from(max.height) + self.inset,
                },
            );
            let resolved = self.session.store.read(|file| {
                file.window(&self.role).and_then(|window| {
                    kui_session::resolve(&window.placements, &self.facts, min_outer, max_outer)
                })
            });
            lap!(self.laps, "resolve");
            #[cfg(feature = "probe-placement")]
            self.probe_resolved(resolved.as_ref());
            let resolved = resolved?;
            Some(placement_attributes(
                &resolved,
                self.inset,
                self.resizable,
                min,
                max,
            ))
        }

        /// The probe's line for a resolve: its time since the arm, and what
        /// it chose.
        #[cfg(feature = "probe-placement")]
        fn probe_resolved(&self, resolved: Option<&Resolved>) {
            let ns = self.applying.map_or(0, |at| at.elapsed().as_nanos());
            self.probe_screens(0);
            match resolved {
                Some(resolved) => {
                    let id = self.screens.get(resolved.screen).map(|screen| screen.id);
                    let (f, r) = (resolved.frame, resolved.restore);
                    probe!(
                        "resolve ns={ns}{} screen_id={id:?} matched={:?} state={:?} \
                         frame={},{},{},{} restore={},{},{},{} inset={}",
                        self.laps,
                        resolved.matched,
                        resolved.state,
                        f.x,
                        f.y,
                        f.w,
                        f.h,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        self.inset,
                    );
                }
                None => probe!("resolve ns={ns}{} none: default placement", self.laps),
            }
        }

        /// Values the app remembered under another epoch have another
        /// meaning: dropped, before this run's are written. The placement
        /// stays. In [`Self::resolve`], and in the harness's session on
        /// disk, which resolves no placement (`Harness::with_session`).
        pub(crate) fn drop_another_epoch(&self) {
            let another = self.session.store.read(|file| {
                (file.window(&self.role)).is_some_and(|window| window.epoch != self.epoch)
            });
            if another {
                self.session.store.update(|file| {
                    let window = file.window_mut(&self.role);
                    window.forget_remembered();
                    window.epoch = self.epoch;
                });
            }
        }

        /// Once the window is made (hidden): set the frame asked for when
        /// AppKit gave another, read it back, seed the restore frame with
        /// it, and zoom a window saved zoomed (the observer sees the zoom).
        /// All before the runner reads the window's scale, display and
        /// period. `None` for a session that does not save.
        ///
        /// AppKit can make a window elsewhere than asked (winit's position
        /// at creation is fitted on screen), and the session would then
        /// save that frame with no act of the person's. A frame it does not
        /// keep after the set is held: see [`WindowPlacement::held`].
        pub(crate) fn after_create(
            &mut self,
            host: &dyn PlacementHost,
            opening: Option<&Opening>,
        ) -> Option<WindowPlacement> {
            if !self.writes {
                return None;
            }
            #[cfg(feature = "probe-placement")]
            let started = Instant::now();
            #[cfg(feature = "probe-placement")]
            {
                self.laps = crate::probe::Laps::start();
            }
            let window = host.window()?;
            lap!(self.laps, "window");
            let given = window.frame;
            // A window that is not resizable keeps its own size.
            let asked = opening.map(|opening| {
                if self.resizable {
                    opening.outer
                } else {
                    Frame {
                        x: opening.outer.x,
                        y: opening.outer.y,
                        ..given
                    }
                }
            });
            let HostWindow {
                frame,
                screen,
                display,
                ..
            } = match asked {
                Some(asked) if self.moved_from(given, asked) => {
                    #[cfg(feature = "probe-placement")]
                    let setting = Instant::now();
                    host.set_frame(asked);
                    let now = host.window().unwrap_or(window);
                    probe!(
                        "set-frame ns={} asked={} given={} read={}",
                        setting.elapsed().as_nanos(),
                        crate::probe::frame(asked),
                        crate::probe::frame(given),
                        crate::probe::frame(now.frame),
                    );
                    now
                }
                _ => window,
            };
            lap!(self.laps, "set");
            let kept = asked.is_none_or(|asked| !self.moved_from(frame, asked));
            if !kept {
                tracing::warn!(
                    ?asked,
                    ?frame,
                    "AppKit did not keep the window's restored frame: the saved placement \
                     stays until the window changes"
                );
            }
            let zoom_asked = opening.is_some_and(|opening| opening.zoom);
            let full_screen_asked = opening.is_some_and(|opening| opening.full_screen);
            let normal = !(zoom_asked || full_screen_asked);
            let mut part = WindowPlacement {
                // A zoomed or full-screen window AppKit did not keep at its
                // restore frame keeps the one asked for, so the saved
                // placement stays.
                tracker: RestoreTracker::seeded(match asked {
                    Some(asked) if !kept && !normal => asked,
                    _ => frame,
                }),
                events: Vec::new(),
                screen,
                display,
                settled_on: screen,
                dirty: false,
                capturing: false,
                last: None,
                written: None,
                zoom_asked,
                full_screen_asked,
                entering: None,
                asked: asked.filter(|_| normal),
                held: (!kept && normal).then_some(frame),
            };
            if zoom_asked {
                host.zoom();
            }
            lap!(self.laps, "zoom");
            // The zoom's notifications, so the seed stands.
            self.take(host, &mut part);
            lap!(self.laps, "take");
            self.applied = self
                .applying
                .take()
                .map_or(Duration::ZERO, |at| at.elapsed());
            probe!(
                "after-create ns={} applied_ns={}{} asked={} given={} kept={kept} frame={} \
                 screen={} zoom_asked={zoom_asked} full_screen_asked={full_screen_asked}",
                started.elapsed().as_nanos(),
                self.applied.as_nanos(),
                self.laps,
                opening.map_or_else(|| "none".to_owned(), |o| crate::probe::frame(o.outer)),
                crate::probe::frame(given),
                crate::probe::frame(frame),
                screen.map_or_else(|| "none".to_owned(), crate::probe::frame),
            );
            Some(part)
        }

        /// Whether AppKit's `frame` is not the `asked` one: its top-left
        /// more than half a point off, or, resizable, its size.
        fn moved_from(&self, frame: Frame, asked: Frame) -> bool {
            let off = (frame.x - asked.x).abs() + (frame.y - asked.y).abs();
            let size = (frame.w - asked.w).abs() + (frame.h - asked.h).abs();
            off > 0.5 || (self.resizable && size > 0.5)
        }

        /// At the first frame: a window AppKit moved from the frame asked
        /// for as it showed is held there, as one it did not keep at open.
        fn hold_if_moved(&self, host: &dyn PlacementHost, part: &mut WindowPlacement) {
            let Some(asked) = part.asked.take() else {
                return;
            };
            let Some(HostWindow { frame, .. }) = host.window() else {
                return;
            };
            if self.moved_from(frame, asked) && part.held != Some(frame) {
                tracing::warn!(
                    ?asked,
                    ?frame,
                    "AppKit moved the window from its restored frame as it showed: the saved \
                     placement stays until the window changes"
                );
                probe!("held at=first-frame frame={}", crate::probe::frame(frame));
                part.held = Some(frame);
            }
        }

        /// Once the window shows: a zoom asked at open that AppKit did not
        /// keep is made now (logged: it resizes around the first frame).
        pub(crate) fn shown(&self, host: &dyn PlacementHost, part: &WindowPlacement) {
            if part.zoom_asked && !host.window().is_some_and(|window| window.zoomed) {
                tracing::warn!("the window's restored zoom was made again after it showed");
                probe!("shown zoom-again");
                host.zoom();
            }
        }

        /// At the window's first present: enter a saved full screen (the
        /// marker then finishes once it is entered), or finish the marker
        /// now; captures start with it.
        pub(crate) fn first_frame(
            &mut self,
            host: &dyn PlacementHost,
            part: Option<&mut WindowPlacement>,
        ) {
            if self.first_frame {
                return;
            }
            self.first_frame = true;
            tracing::info!(
                read_us = self.read.as_micros(),
                apply_placement_us = self.applied.as_micros(),
                "the session's first frame"
            );
            probe!(
                "session-first-frame read_ns={} apply_placement_ns={} full_screen_asked={}",
                self.read.as_nanos(),
                self.applied.as_nanos(),
                part.as_ref().is_some_and(|part| part.full_screen_asked),
            );
            match part {
                Some(part) if part.full_screen_asked => {
                    // Nothing, when the person was faster.
                    host.set_full_screen(true);
                    part.entering = Some(Entering::Asked {
                        at: Instant::now(),
                        retried: false,
                    });
                }
                Some(part) => {
                    self.hold_if_moved(host, part);
                    self.restored(part);
                }
                None => self.finish_marker(),
            }
        }

        /// The restore is on screen: finish the marker, start capturing.
        fn restored(&self, part: &mut WindowPlacement) {
            part.entering = None;
            part.capturing = true;
            self.finish_marker();
        }

        /// The pull removes the marker, in a save asked for now: before a
        /// kill could blame this launch, and before a person's first drag
        /// could wait behind the removal.
        fn finish_marker(&self) {
            probe!("finish-marker armed={}", self.armed);
            if !self.armed {
                return;
            }
            lock(&self.slot).finish = true;
            self.session.store.touch();
            crate::persist::save_soon();
        }

        /// The observer's notifications since the last turn, into the
        /// tracker. Each but the start of something may leave the window or
        /// its screen as it was not: the frame is read again.
        fn take(&mut self, host: &dyn PlacementHost, part: &mut WindowPlacement) {
            host.take(&mut part.events);
            for &event in &part.events {
                probe!("note {event:?}");
                part.tracker.note(event);
                match event {
                    PlacementEvent::ScreensChanged => {
                        self.stale = true;
                        part.dirty = true;
                    }
                    PlacementEvent::DidEndLiveResize
                    | PlacementEvent::DidEnterFullScreen
                    | PlacementEvent::DidExitFullScreen => part.dirty = true,
                    PlacementEvent::WillStartLiveResize | PlacementEvent::WillEnterFullScreen => {}
                }
            }
            part.events.clear();
        }

        /// The end of a main-loop turn: take the observer's notifications,
        /// follow a full-screen entry the launch asked for, and capture
        /// when the placement may have changed. When to wake for a retry,
        /// if one is owed.
        pub(crate) fn settle(
            &mut self,
            host: &dyn PlacementHost,
            part: &mut WindowPlacement,
        ) -> Option<Instant> {
            self.take(host, part);
            // A full-screen entry that failed (winit reads no full screen,
            // and none was entered) thaws the restore frame.
            if part.tracker.frozen() && !part.tracker.full_screen() && !host.full_screen() {
                part.tracker.thaw();
                part.dirty = true;
                if let Some(Entering::Asked { retried, .. }) = part.entering {
                    self.entry_failed(part, retried);
                }
            }
            let wake = self.follow_entry(host, part);
            if part.dirty && !part.tracker.live() {
                part.dirty = false;
                #[cfg(feature = "probe-placement")]
                let (started, before, generation) = (Instant::now(), part.last, self.generation);
                self.capture(host, part);
                probe!(
                    "capture at=turn ns={}{} wrote={} last={:?}",
                    started.elapsed().as_nanos(),
                    self.laps,
                    part.last != before,
                    part.last,
                );
                #[cfg(feature = "probe-placement")]
                self.probe_screens(generation);
            }
            wake
        }

        /// A launch's full-screen entry: entered (the restore is done),
        /// not started in time (failed), or a retry due.
        fn follow_entry(
            &mut self,
            host: &dyn PlacementHost,
            part: &mut WindowPlacement,
        ) -> Option<Instant> {
            let entering = part.entering?;
            let now = Instant::now();
            match entering {
                _ if part.tracker.full_screen() => {
                    probe!("entry entered");
                    self.restored(part);
                    None
                }
                // On its way, by this launch or by the person.
                _ if part.tracker.frozen() => None,
                Entering::Asked { at, retried } => {
                    if now < at + ENTRY_START {
                        return Some(at + ENTRY_START);
                    }
                    self.entry_failed(part, retried);
                    match part.entering {
                        Some(Entering::Retry { at }) => Some(at),
                        _ => None,
                    }
                }
                Entering::Retry { at } if now >= at => {
                    // winit holds full screen from the first request on,
                    // also when AppKit never acted on it: then only the
                    // other state reaches AppKit, as the same toggle, and
                    // winit follows the entry by AppKit's notifications.
                    host.set_full_screen(!host.full_screen());
                    probe!("entry retry");
                    part.entering = Some(Entering::Asked {
                        at: now,
                        retried: true,
                    });
                    Some(now + ENTRY_START)
                }
                Entering::Retry { at } => Some(at),
            }
        }

        /// The launch's full-screen entry failed: asked again once, after
        /// [`ENTRY_RETRY`]; after that the window stays as it is, and the
        /// restore is done.
        fn entry_failed(&self, part: &mut WindowPlacement, retried: bool) {
            probe!("entry failed retried={retried}");
            if retried {
                tracing::warn!("the window's restored full screen failed twice: it stays a window");
                self.restored(part);
            } else {
                part.entering = Some(Entering::Retry {
                    at: Instant::now() + ENTRY_RETRY,
                });
            }
        }

        /// The screen whose whole frame is `on`, in the last reading.
        fn index_of(&self, on: Frame) -> Option<usize> {
            self.screens.iter().position(|screen| screen.frame == on)
        }

        /// One capture: the window read once, the restore frame settled,
        /// the screens read again when the window's or the set changed, and
        /// the placement written to the slot when it differs from the last.
        /// The probe's sub-spans are those three: `window`, `screens` and
        /// `write` (the slot and the store's touch; absent when nothing
        /// was written).
        ///
        /// Both frames are saved against the window's screen. A restore
        /// frame from another one, or from this one at another place (a
        /// display unplugged or moved in full screen), goes to the same
        /// place on it.
        fn capture(&mut self, host: &dyn PlacementHost, part: &mut WindowPlacement) {
            #[cfg(feature = "probe-placement")]
            {
                self.laps = crate::probe::Laps::start();
            }
            let Some(window) = host.window() else {
                return;
            };
            lap!(self.laps, "window");
            let frame = window.frame;
            part.tracker.frame(frame);
            let zoomed = self.resizable && window.zoomed;
            part.tracker.settle(zoomed);
            let Some(on) = window.screen else {
                return;
            };
            // A window AppKit moved before it told of the change is on a
            // screen of another frame or another display (one that took
            // the frame of the window's): the old reading is not used. One
            // that stayed on its display while another came or went keys
            // to the old set until the change is told, at a place it had
            // on that display.
            if part.screen != Some(on) || part.display != window.display || self.stale {
                self.refresh_screens(host);
                part.screen = Some(on);
                part.display = window.display;
            }
            lap!(self.laps, "screens");
            let Some(index) = self.index_of(on) else {
                return;
            };
            let held = part.tracker.frozen();
            if !held && !zoomed {
                part.settled_on = Some(on);
            }
            if !part.capturing || !self.writes {
                return;
            }
            // Full screen from its start to its end: the full-screen frames
            // come before AppKit's `DidEnterFullScreen`, and a run that dies
            // between them must not leave a normal window the size of the
            // screen.
            let state = if held && host.full_screen() {
                WindowState::FullScreen
            } else if zoomed {
                WindowState::Zoomed
            } else {
                WindowState::Normal
            };
            // The frame AppKit put the window at, not the one asked for:
            // the saved placement stays until the frame or state changes.
            if let Some(held) = part.held {
                if state == WindowState::Normal && frame == held {
                    probe!("capture held");
                    return;
                }
                part.held = None;
            }
            let restore = part.tracker.restore();
            let restore = match part.settled_on {
                // It opens normal, at its frame.
                _ if !self.resizable => frame,
                Some(home) if home != on => Frame {
                    x: restore.x - home.x + on.x,
                    y: restore.y - home.y + on.y,
                    ..restore
                },
                _ => restore,
            };
            let captured = Captured {
                generation: self.generation,
                screen: on,
                frame,
                restore,
                state,
            };
            if part.last == Some(captured) {
                return;
            }
            part.last = Some(captured);
            let written = Some((self.generation, on));
            let on = &self.facts[index];
            let (frame, restore) = (rect(frame), rect(restore));
            {
                let mut slot = lock(&self.slot);
                match slot.placements.last_mut() {
                    Some((_, placement)) if part.written == written => {
                        placement.moved_to(on, frame, restore, state);
                    }
                    _ => {
                        let placement = SavedPlacement::capture(on, frame, restore, state);
                        slot.placements.retain(|(key, _)| *key != self.key);
                        slot.placements.push((self.key.clone(), placement));
                        part.written = written;
                    }
                }
                slot.changed = true;
            }
            self.session.store.touch();
            lap!(self.laps, "write");
        }

        /// The close's start, before the window hides: the last capture,
        /// also in the middle of a live resize (the window closes at the
        /// frame it has).
        pub(crate) fn before_hide(&mut self, host: &dyn PlacementHost, part: &mut WindowPlacement) {
            self.take(host, part);
            part.dirty = false;
            #[cfg(feature = "probe-placement")]
            let (started, before, generation) = (Instant::now(), part.last, self.generation);
            self.capture(host, part);
            probe!(
                "capture at=before-hide ns={}{} wrote={} last={:?}",
                started.elapsed().as_nanos(),
                self.laps,
                part.last != before,
                part.last,
            );
            #[cfg(feature = "probe-placement")]
            self.probe_screens(generation);
        }

        /// At exit, before the run's last steps: the marker is removed
        /// here, on the main thread (the run is ending), or kept
        /// ([`super::marker_at_exit`]). The run's flush then saves the
        /// placement. A removal here that fails puts the marker back, marked
        /// to be finished: the flush's own pull removes it when the flush
        /// saves (something else changed the store), and the step after the
        /// flush ([`after_exit_flush`](Self::after_exit_flush)) otherwise.
        ///
        /// A pull may be removing the marker right now, and put it back
        /// after this read if the removal fails. The store is then marked
        /// changed: that pull read the change count before it took the
        /// marker, so the store stays unsaved after it, and the run's flush
        /// saves once more. That save's pull removes a marker put back. The
        /// change mark takes no lock, so it does not wait for that pull: if
        /// the flush ends before the pull does, see
        /// [`after_exit_flush`](Self::after_exit_flush).
        pub(crate) fn at_exit(&self, clean: bool) {
            let (restored, marker, removing) = {
                let mut slot = lock(&self.slot);
                (slot.finish, slot.marker.take(), slot.removing)
            };
            #[cfg(test)]
            super::tests::step(&self.role, super::tests::Step::ExitRead);
            let decision = super::marker_at_exit(self.armed, restored, clean);
            probe!(
                "at-exit armed={} restored={restored} clean={clean} decision={decision:?} marker_held={} removing={removing}",
                self.armed,
                marker.is_some(),
            );
            if decision != AtExit::Finish {
                return;
            }
            if let Some(marker) = marker {
                if let Err(error) = marker.finish() {
                    tracing::warn!(%error, "the session's launch marker could not be removed");
                    // Tried again after the flush, also when the exit came
                    // before the first frame asked for the removal.
                    let mut slot = lock(&self.slot);
                    slot.marker = Some(marker);
                    slot.finish = true;
                }
            } else if removing {
                self.session.store.touch();
            }
        }

        /// After the run's flush (and always after
        /// [`at_exit`](Self::at_exit)): the launch's marker, while it is
        /// still this launch's file and to be removed, is removed here, on
        /// the main thread, so the next launch does not read this exit as a
        /// death while restoring. A pull may have put the marker back after
        /// `at_exit` read the slot, the flush not reaching the next pull (it
        /// timed out, or the store's save was refused before its pull), or
        /// `at_exit` put it back after its own removal failed. Or a pull may
        /// still be removing it, the flush having ended first (its bound
        /// passed while the save thread could not run), and that removal
        /// may fail or never run as the process ends. A removal of a file
        /// already gone counts as done, so this and such a pull both end
        /// well. Once a pull has removed it, the path is left alone: a file
        /// there now is another instance's (on a volume without file locks,
        /// or in a folder whose lock another instance took). A marker
        /// `at_exit` kept is not in the slot, and no pull takes one before
        /// the restore is over, so a launch that died restoring keeps it.
        /// Nothing here waits.
        pub(crate) fn after_exit_flush(&self) {
            let (held, removing) = {
                let mut slot = lock(&self.slot);
                (slot.marker.take(), slot.removing)
            };
            probe!(
                "after-exit-flush marker_held={} removing={removing}",
                held.is_some()
            );
            // The launch's file is in the slot (put back), taken by a pull
            // still removing it (the launch's clone names the same file), or
            // not this step's: removed, or kept by `at_exit`.
            let ours = held
                .as_ref()
                .or_else(|| self.exit_marker.as_ref().filter(|_| removing));
            if let Some(marker) = ours
                && let Err(error) = marker.finish()
            {
                tracing::warn!(%error, "the session's launch marker could not be removed");
            }
        }
    }
}

/// The run's session as the runner holds it: kui-session's on macOS with
/// the `session` feature, else a stand-in no run makes.
#[cfg(all(feature = "session", target_os = "macos"))]
pub(crate) use appkit::{OpenPlacement, RunSession};
#[cfg(not(all(feature = "session", target_os = "macos")))]
pub(crate) use standin::{OpenPlacement, RunSession};

/// The runner's steps over AppKit: the window, its observer and the
/// screens.
#[cfg(all(feature = "session", target_os = "macos"))]
mod appkit {
    use std::path::Path;
    use std::time::Instant;

    use kui_host::window::placement::{
        self, Frame, HostScreen, HostWindow, PlacementEvent, PlacementObserver,
    };
    use winit::dpi::{LogicalPosition, LogicalSize};
    use winit::window::{Fullscreen, Window, WindowAttributes};

    use super::run::{Opening, PlacementHost, SessionRun, WindowPlacement};
    use super::{LastLaunch, SessionOptions};
    use crate::window::{RememberShare, Restored};

    /// The window (none before it is made) and its observer.
    struct AppKitPlacement<'a> {
        window: Option<&'a Window>,
        observer: Option<&'a PlacementObserver>,
    }

    impl PlacementHost for AppKitPlacement<'_> {
        fn screens(&self) -> Vec<HostScreen> {
            placement::connected_screens()
        }

        fn inset(&self, resizable: bool) -> Option<f64> {
            placement::title_bar_inset(resizable)
        }

        fn window(&self) -> Option<HostWindow> {
            placement::window_now(self.window?)
        }

        fn full_screen(&self) -> bool {
            self.window
                .is_some_and(|window| window.fullscreen().is_some())
        }

        /// One `-setFrame:display:NO` through kui-host, size and place at
        /// once ([`placement::set_outer_frame`]). The caller reads the frame
        /// AppKit kept from [`Self::window`].
        fn set_frame(&self, frame: Frame) {
            if let Some(window) = self.window {
                let _ = placement::set_outer_frame(window, frame);
            }
        }

        fn zoom(&self) {
            if let Some(window) = self.window {
                window.set_maximized(true);
            }
        }

        fn set_full_screen(&self, on: bool) {
            if let Some(window) = self.window {
                window.set_fullscreen(on.then_some(Fullscreen::Borderless(None)));
            }
        }

        fn take(&self, into: &mut Vec<PlacementEvent>) {
            if let Some(observer) = self.observer {
                observer.take(into);
            }
        }
    }

    /// The run's session (`App::session`).
    #[derive(Debug)]
    pub(crate) struct RunSession(SessionRun);

    /// The window's part of it (`Open::placement`), with the observer.
    #[derive(Debug)]
    pub(crate) struct OpenPlacement {
        part: WindowPlacement,
        observer: Option<PlacementObserver>,
    }

    impl OpenPlacement {
        fn host<'a>(
            &'a mut self,
            window: &'a Window,
        ) -> (AppKitPlacement<'a>, &'a mut WindowPlacement) {
            (
                AppKitPlacement {
                    window: Some(window),
                    observer: self.observer.as_ref(),
                },
                &mut self.part,
            )
        }

        /// winit's `Moved`, `Resized` or `ScaleFactorChanged`: the frame is
        /// read at the turn's end.
        pub(crate) const fn frame_changed(&mut self) {
            self.part.frame_changed();
        }
    }

    impl RunSession {
        /// [`SessionRun::launch`].
        pub(crate) fn launch(
            options: Option<&SessionOptions>,
            data_dir: Option<&Path>,
            resizable: bool,
        ) -> (Option<Self>, LastLaunch) {
            let (run, last) = SessionRun::launch(options, data_dir, resizable);
            (run.map(Self), last)
        }

        /// `attributes` at the saved placement, and what the window opens
        /// with.
        pub(crate) fn opening(
            &mut self,
            attributes: WindowAttributes,
            min: Option<kui_types::Size>,
            max: Option<kui_types::Size>,
        ) -> (WindowAttributes, Option<Opening>) {
            let host = AppKitPlacement {
                window: None,
                observer: None,
            };
            let Some(opening) = self.0.resolve(&host, min, max) else {
                return (attributes, None);
            };
            let (x, y) = opening.position;
            let attributes = attributes.with_position(LogicalPosition::new(x, y));
            let attributes = match opening.size {
                Some((w, h)) => attributes.with_inner_size(LogicalSize::new(w, h)),
                None => attributes,
            };
            (attributes, Some(opening))
        }

        /// The window made and hidden: the observer, then the seed and a
        /// saved zoom. `None` for a session that does not save.
        pub(crate) fn made(
            &mut self,
            window: &Window,
            opening: Option<&Opening>,
        ) -> Option<OpenPlacement> {
            if !self.0.saves() {
                return None;
            }
            let observer = PlacementObserver::for_window(window);
            let host = AppKitPlacement {
                window: Some(window),
                observer: observer.as_ref(),
            };
            let part = self.0.after_create(&host, opening)?;
            Some(OpenPlacement { part, observer })
        }

        /// The window shown.
        pub(crate) fn shown(&self, window: &Window, open: &mut OpenPlacement) {
            let (host, part) = open.host(window);
            self.0.shown(&host, part);
        }

        /// At `Notice::FirstFrame`.
        pub(crate) fn first_frame(&mut self, window: &Window, open: Option<&mut OpenPlacement>) {
            match open {
                Some(open) => {
                    let (host, part) = open.host(window);
                    self.0.first_frame(&host, Some(part));
                }
                None => {
                    let host = AppKitPlacement {
                        window: Some(window),
                        observer: None,
                    };
                    self.0.first_frame(&host, None);
                }
            }
        }

        /// The main-loop turn's end; when to wake for a full-screen retry.
        pub(crate) fn turn(
            &mut self,
            window: &Window,
            open: &mut OpenPlacement,
        ) -> Option<Instant> {
            let (host, part) = open.host(window);
            self.0.settle(&host, part)
        }

        /// The close's start, before the window hides.
        pub(crate) fn before_hide(&mut self, window: &Window, open: &mut OpenPlacement) {
            let (host, part) = open.host(window);
            self.0.before_hide(&host, part);
        }

        /// [`SessionRun::restored_values`]: after [`Self::opening`].
        pub(crate) fn restored_values(&self) -> Restored {
            self.0.restored_values()
        }

        /// [`SessionRun::remember_share`].
        pub(crate) fn remember_share(&self) -> Option<RememberShare> {
            self.0.remember_share()
        }

        /// At exit, before the run's last steps.
        pub(crate) fn at_exit(&self, clean: bool) {
            self.0.at_exit(clean);
        }

        /// After the run's flush.
        pub(crate) fn after_exit_flush(&self) {
            self.0.after_exit_flush();
        }

        /// A run's session made from its steps (tests: the runner's exit).
        #[cfg(test)]
        pub(crate) const fn from_run(run: SessionRun) -> Self {
            Self(run)
        }
    }
}

/// No session: the feature is off, or the platform is not macOS. Neither
/// type has a value; [`RunSession::launch`] only warns when the options ask
/// for a session.
#[cfg(not(all(feature = "session", target_os = "macos")))]
#[expect(
    clippy::uninhabited_references,
    reason = "no value of these types exists, so no reference to one does: each match is never reached"
)]
mod standin {
    use std::path::Path;
    use std::time::Instant;

    use winit::window::{Window, WindowAttributes};

    use super::{LastLaunch, SessionOptions};
    use crate::window::{RememberShare, Restored};

    /// Never made.
    #[derive(Debug)]
    pub(crate) enum RunSession {}

    /// Never made.
    #[derive(Debug)]
    pub(crate) enum OpenPlacement {}

    /// Never made; its type stands in for the real one's.
    #[derive(Debug)]
    pub(crate) enum Opening {}

    impl OpenPlacement {
        pub(crate) const fn frame_changed(&mut self) {
            match *self {}
        }
    }

    impl RunSession {
        pub(crate) fn launch(
            options: Option<&SessionOptions>,
            _: Option<&Path>,
            _: bool,
        ) -> (Option<Self>, LastLaunch) {
            if options.is_some() {
                tracing::warn!(
                    "the window's options ask for a session, and kui-app's `session` feature is \
                     off (or this is not macOS): the window opens at its default placement"
                );
            }
            (None, LastLaunch::Off)
        }

        pub(crate) fn opening(
            &mut self,
            _: WindowAttributes,
            _: Option<kui_types::Size>,
            _: Option<kui_types::Size>,
        ) -> (WindowAttributes, Option<Opening>) {
            match *self {}
        }

        pub(crate) fn made(&mut self, _: &Window, _: Option<&Opening>) -> Option<OpenPlacement> {
            match *self {}
        }

        pub(crate) fn shown(&self, _: &Window, _: &mut OpenPlacement) {
            match *self {}
        }

        pub(crate) fn first_frame(&mut self, _: &Window, _: Option<&mut OpenPlacement>) {
            match *self {}
        }

        pub(crate) fn turn(&mut self, _: &Window, _: &mut OpenPlacement) -> Option<Instant> {
            match *self {}
        }

        pub(crate) fn before_hide(&mut self, _: &Window, _: &mut OpenPlacement) {
            match *self {}
        }

        pub(crate) fn restored_values(&self) -> Restored {
            match *self {}
        }

        pub(crate) fn remember_share(&self) -> Option<RememberShare> {
            match *self {}
        }

        pub(crate) fn at_exit(&self, _: bool) {
            match *self {}
        }

        pub(crate) fn after_exit_flush(&self) {
            match *self {}
        }
    }
}

#[cfg(all(test, feature = "session"))]
pub(crate) mod tests;
