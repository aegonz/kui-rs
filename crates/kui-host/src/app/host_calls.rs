//! Fire-and-forget host calls: cursor, cursor visibility, pointer grab,
//! the window's background colour, the text a Copy or a Cut puts on the
//! pasteboard, and the beep for a command nothing answered.
//!
//! The text view's mode is not one: it rides in the text client's snapshot
//! (`kui_types::ImeSnapshot::mode`), with the answer it goes with.
//!
//! winit 0.30 runs a window's `set_cursor`, `set_cursor_visible` and
//! `set_cursor_grab` synchronously on the main thread when another thread calls them
//! (`MainThreadBound::get_on_main`; on macOS even `maybe_queue_on_main`
//! waits), so a UI thread that called them waited for a main thread that
//! could be busy. A frame step instead writes the newest value of each
//! call into its window's [`HostCallCell`]. On the cell's clean-to-dirty
//! edge the write wakes the host once, through the [`HostCallSink`] (on
//! macOS the window's main-thread wake source, which allocates nothing);
//! the host takes the calls on its next turn and makes them on its own thread,
//! in [`HostCalls::in_order`]'s order ([`make_host_calls`]). The calls are
//! state: only the newest value of each matters, so the cell never fills,
//! and a call written while the main thread is busy is made late, with the
//! newest value. So with the pasteboard: two copies between two takes
//! write the newer, as two copies the main thread made in turn would
//! leave it. The pasteboard is written on the main thread, so the thread
//! that builds frames never waits on it (the pasteboard server, or an app
//! that holds a lazy promise); the text rides into the cell as a shared
//! reference to the window's own copy, which costs no copy of it.
//!
//! Each clipboard write carries its number from the window
//! (`kui_core::phase::Phases::clipboard_writes`). The cell records the
//! number of the last one the host took ([`HostCallCell::clipboard_taken`]);
//! the text view stamps a Paste with it, read after the calls it owed and
//! before the pasteboard, so the window can tell a Paste whose read came
//! before its own Cut or Copy reached the pasteboard, and paste its copy
//! instead.
//!
//! The host re-arms the latch first, then takes. A write that lands after
//! the take finds the cell clean and wakes the host again; one that lands
//! before it is in the take. The lock orders the calls themselves; the `queued` flag only
//! decides whether a wake is owed.
//!
//! The cell also holds the window's menu words ([`HostCallCell::commands`])
//! and its run-time menu titles ([`HostCallCell::titles`]): not calls, but
//! the state the window's text view reads when AppKit validates an item.
//! The window stores them when they change, the words with no lock, the
//! titles with one, and neither with a wake.
//!
//! **Request jobs (host-seam note §3.2, B1b).** The window's hand-off
//! ([`HostCallCell::hand_off`]) stamps each job its app code started with
//! the window's host id and routes it by executor. A main job goes into
//! the cell's job field, which has a latch of its own: its clean-to-dirty
//! edge wakes the process executor ([`JobRoute::main_jobs`]), which pops
//! the jobs one at a time, each just before it runs, making the window's
//! owed calls first ([`HostCallCell::pop_job`]). A worker job goes
//! straight to the worker's queue ([`JobRoute::worker`]), waking no main
//! thread. Jobs are not calls: they are taken only by the process
//! executor, never by the text view's calls-only take before a Paste. A
//! cancel whose request still waits in the field removes it there
//! ([`HostJob::queue_into`]); one whose request has left is queued with no
//! wake, since no B1b service can end work already running (`JobQueue`).
//! Once the window is removed from the
//! executor the field is closed ([`HostCallCell::close_jobs`]): a later
//! hand-off's main jobs answer `Closed`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use kui_types::host::{Executor, HostError, HostJob};

use crate::app::job_queue::JobQueue;

use parking_lot::Mutex;
use winit::window::{CursorGrabMode, CursorIcon, Window};

use crate::app::clipboard::{ClipboardError, ClipboardService};
use crate::app::menu::CommandWords;
use crate::app::menu_titles::MenuTitles;
use crate::window::WindowId;
use kui_types::Color;

/// The host calls a window has written and the host has not taken yet.
/// Each field is the newest value of one call, `None` when it has not
/// changed since the last take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostCalls {
    /// `Window::set_cursor`.
    pub cursor: Option<CursorIcon>,
    /// `Window::set_cursor_visible`.
    pub cursor_visible: Option<bool>,
    /// `Window::set_cursor_grab`. Never set on macOS, where KUI does not
    /// grab the pointer.
    pub grab: Option<CursorGrabMode>,
    /// Native window background colour (`F-219`, `NSWindow` / content layer).
    pub background: Option<Color>,
    /// The text to put on the pasteboard, a Copy's or a Cut's
    /// (`kui_core::phase::Lease::write_clipboard`), with the number of the
    /// window's write that made it (`kui_core::phase::Phases::take_clipboard`).
    /// The text is shared with the window, which keeps it until a Paste
    /// that saw this write.
    pub clipboard: Option<(u32, Arc<str>)>,
    /// The system beep: a menu's command no node handled, or a node asked
    /// for it (`kui_core::phase::Lease::beep`). Beeps owed between two
    /// takes sound once.
    pub beep: bool,
}

impl HostCalls {
    /// Whether no call is carried.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let Self {
            cursor,
            cursor_visible,
            grab,
            background,
            clipboard,
            beep,
        } = self;
        cursor.is_none()
            && cursor_visible.is_none()
            && grab.is_none()
            && background.is_none()
            && clipboard.is_none()
            && !beep
    }

    /// Record a pending runtime window background colour change (`F-219`).
    pub const fn set_background(&mut self, color: Color) {
        self.background = Some(color);
    }

    /// Fold `newer` in: each call it carries replaces this one's. Returns
    /// the clipboard entry it replaced, so the caller frees it outside its
    /// lock.
    #[must_use = "the replaced copy is the caller's to drop, outside any lock"]
    pub fn merge(&mut self, newer: Self) -> Option<(u32, Arc<str>)> {
        self.cursor = newer.cursor.or(self.cursor);
        self.cursor_visible = newer.cursor_visible.or(self.cursor_visible);
        self.grab = newer.grab.or(self.grab);
        self.background = newer.background.or(self.background);
        self.beep |= newer.beep;
        newer
            .clipboard
            .and_then(|copy| self.clipboard.replace(copy))
    }

    /// The calls carried, in the order the host makes them: the cursor's
    /// three, the background, the pasteboard, then the beep.
    pub fn in_order(self) -> impl Iterator<Item = HostCall> {
        [
            self.cursor.map(HostCall::Cursor),
            self.cursor_visible.map(HostCall::CursorVisible),
            self.grab.map(HostCall::Grab),
            self.background.map(HostCall::Background),
            self.clipboard.map(HostCall::Clipboard),
            self.beep.then_some(HostCall::Beep),
        ]
        .into_iter()
        .flatten()
    }
}

/// One call the host makes on a window ([`HostCalls::in_order`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCall {
    /// `Window::set_cursor`.
    Cursor(CursorIcon),
    /// `Window::set_cursor_visible`.
    CursorVisible(bool),
    /// `Window::set_cursor_grab`.
    Grab(CursorGrabMode),
    /// Native window background colour (`F-219`).
    Background(Color),
    /// Put this text on the pasteboard: the window's write with this
    /// number.
    Clipboard((u32, Arc<str>)),
    /// The system beep.
    Beep,
}

/// How hard the process keeps working while the user is not looking at it:
/// whether the OS may slow its timers and park it (App Nap on macOS).
///
/// It is process-wide, and the newest write wins. Off by default, so the
/// OS saves power as usual. The host gives it effect later (MT-26b, on
/// macOS through `beginActivityWithOptions:`); until then an app's setting
/// is stored and has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProcessActivity {
    /// The OS may slow and park the process as it likes.
    #[default]
    Off,
    /// The process keeps its timers while hidden: it serves live data the
    /// user acts on (orders working, alerts set).
    Live,
    /// As [`Self::Live`], and the OS also keeps its timers' latency low.
    LatencyCritical,
}

/// A hand-off of more jobs than this from one step warns, once per process:
/// a runaway `host_send` in a loop (host-seam note §3.2, the hand-off's
/// step 6).
pub const RUNAWAY_HAND_OFF: usize = 64;

/// Warn, once per process, of a hand-off of `count` jobs.
#[cold]
fn runaway(count: usize) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            count,
            limit = RUNAWAY_HAND_OFF,
            "a window handed off more host requests in one step than the limit: a runaway request loop?"
        );
    }
}

/// Where a window's request jobs go: the process executor, woken for its
/// main jobs, and the worker's queue.
///
/// In production the host seam (`crate::app::host_seam::HostSeam`); in
/// tests the fake host, which takes the jobs at once.
pub trait JobRoute: Send + Sync + 'static {
    /// `cell` gained main jobs and its job latch was clean: wake their
    /// executor, which pops them ([`HostCallCell::pop_job`]) or takes them
    /// ([`HostCallCell::take_jobs`]). Called on the UI thread at the
    /// hand-off, with no lock held. Must not block.
    fn main_jobs(&self, cell: &HostCallCell);
    /// Queue `job` on the worker (in arrival order). Must not block or run
    /// the job here.
    fn worker(&self, job: HostJob);
}

/// Where a [`HostCallCell`] sends its wake: in production the window's
/// main-thread wake source, or the host's event-loop proxy for a window
/// with none; either wakes the run loop without waiting.
pub trait HostCallSink: Send + Sync + 'static {
    /// Wake the host to take window `id`'s calls. Must not block; a host
    /// that has exited ignores it.
    fn queue(&self, id: WindowId);
}

/// A window's host calls, written by its UI thread and taken by the host.
/// See the module docs.
pub struct HostCallCell {
    id: WindowId,
    /// The calls not taken yet. Locked only to merge a write or to take.
    calls: Mutex<HostCalls>,
    /// Whether a wake is owed and not yet answered: set by the write that
    /// found the cell clean, cleared by the host before it takes.
    queued: AtomicBool,
    /// The number of the last clipboard write a take carried
    /// ([`Self::clipboard_taken`]). Written by `take` and read by
    /// `clipboard_taken` on the thread that makes the window's host calls
    /// (the main thread in an app; a test's own thread in the harness and
    /// the tests), so `Relaxed`.
    clipboard_taken: AtomicU32,
    /// The window's menu words ([`Self::commands`]).
    commands: CommandWords,
    /// The window's run-time menu titles ([`Self::titles`]).
    titles: MenuTitles,
    sink: Arc<dyn HostCallSink>,
    /// The main jobs handed off and not taken yet ([`Self::hand_off`]),
    /// with a latch of their own, as `queued` is the calls'.
    jobs: JobQueue,
    /// Where jobs go; with none, a main job waits in the field for a test
    /// to take, and a worker job is answered `Unsupported`.
    route: Option<Arc<dyn JobRoute>>,
    /// The window's host id, stamped on each job ([`HostJob::window`]).
    host_id: u64,
}

impl HostCallCell {
    /// A clean cell for window `id`, waking its host through `sink`, with
    /// no route for jobs ([`Self::with_route`]).
    pub fn new(id: WindowId, sink: Arc<dyn HostCallSink>) -> Self {
        /// Host ids, from 1, process-wide.
        static NEXT_HOST_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id,
            calls: Mutex::new(HostCalls::default()),
            queued: AtomicBool::new(false),
            clipboard_taken: AtomicU32::new(0),
            commands: CommandWords::new(),
            titles: MenuTitles::new(),
            sink,
            jobs: JobQueue::default(),
            route: None,
            host_id: NEXT_HOST_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Route the window's request jobs through `route`.
    #[must_use]
    pub fn with_route(mut self, route: Arc<dyn JobRoute>) -> Self {
        self.route = Some(route);
        self
    }

    /// The window's id.
    pub const fn id(&self) -> WindowId {
        self.id
    }

    /// The window's host id, stamped on each of its jobs
    /// ([`HostJob::window`]).
    pub const fn host_id(&self) -> u64 {
        self.host_id
    }

    /// UI thread: the hand-off. Drain `jobs` (the window's outbox's take),
    /// in order: stamp each with the window's host id; a main job goes
    /// into the job field ([`HostJob::queue_into`]: a cancel whose request
    /// still waits there removes it; once the field is closed, the job
    /// answers `Closed`), a worker job to the worker. When the field was
    /// clean and gained a job that owes a wake (not a cancel, or a panel's
    /// cancel that found its request already taken: its panel may show),
    /// wake the process executor once.
    /// `jobs` keeps its capacity. Never waits for the host: each lock is
    /// held for one push.
    pub fn hand_off(&self, jobs: &mut Vec<HostJob>) {
        if jobs.len() > RUNAWAY_HAND_OFF {
            runaway(jobs.len());
        }
        let mut wake = false;
        for mut job in jobs.drain(..) {
            job.window = Some(self.host_id);
            match job.executor() {
                Executor::Main => wake |= self.jobs.push(job),
                Executor::Worker => match &self.route {
                    Some(route) => route.worker(job),
                    None => {
                        job.answer(Err(HostError::Unsupported));
                    }
                },
            }
        }
        // With no route the jobs wait for a test's take.
        if wake && let Some(route) = &self.route {
            route.main_jobs(self);
        }
    }

    /// Host (the process executor): the oldest main job, out of the field
    /// as it is about to run, so a cancel handed off meanwhile still
    /// reaches the jobs behind it. `None` when none waits, which re-arms
    /// the latch: the next hand-off wakes the executor.
    pub fn pop_job(&self) -> Option<HostJob> {
        self.jobs.pop()
    }

    /// Host (a consumer that answers them all at once: the fake host, a
    /// route with no services): re-arm, then move every main job handed
    /// off so far, in order, to the end of `into`. Returns how many it
    /// moved.
    pub fn take_jobs(&self, into: &mut Vec<HostJob>) -> usize {
        self.jobs.take(into)
    }

    /// Host, as the window leaves the executor: close the job field, so a
    /// later hand-off's main jobs answer `Closed` (a UI thread detached
    /// past its bound), and move what waits, in order, to the end of
    /// `into`. Returns how many moved.
    pub fn close_jobs(&self, into: &mut Vec<HostJob>) -> usize {
        self.jobs.close(into)
    }

    /// Host: whether the executor's wake for jobs is owed and no pop has
    /// found the field empty since. One load.
    pub fn jobs_queued(&self) -> bool {
        self.jobs.is_queued()
    }

    /// The window's menu words: the window stores them as they change, its
    /// text view reads them as AppKit validates an app's item.
    pub const fn commands(&self) -> &CommandWords {
        &self.commands
    }

    /// The window's run-time menu titles: its text view reads them as
    /// AppKit validates Undo, Redo and a retitled item at a menu open.
    pub const fn titles(&self) -> &MenuTitles {
        &self.titles
    }

    /// UI thread: publish the window's changed menu titles
    /// (kui-core's `Phases::take_menu_titles`): the Edit pair's enabled
    /// bits (bit 0 Undo, bit 1 Redo) and each changed entry with its text
    /// and stamp. One lock held for the changed entries' copies (none when
    /// only the bits changed), one relaxed store, one release store, no
    /// allocation. Unlike [`Self::write`], it wakes nothing: the menu reads
    /// the titles as it opens, so a title change costs no frame and no
    /// main-thread turn. The only way a window publishes its titles.
    pub fn publish_titles(
        &self,
        edit: u8,
        changed: impl IntoIterator<Item = (usize, kui_types::MenuText, u32)>,
    ) {
        self.titles.publish(edit, changed);
    }

    /// UI thread: fold `calls` into the cell and, when the cell was clean,
    /// wake the host once. An empty `calls` owes no wake. Never waits for
    /// the host: the lock is held only for the merge, and the wake is sent
    /// after it is released.
    pub fn write(&self, calls: HostCalls) {
        if calls.is_empty() {
            return;
        }
        // The guard drops at the end of this statement; a copy the merge
        // replaced is freed after it, outside the lock.
        let replaced = self.calls.lock().merge(calls);
        drop(replaced);
        // SeqCst: the host clears the flag before it locks, so a take that
        // missed this merge is ordered before this swap by the lock, and the
        // swap sees the flag cleared.
        if !self.queued.swap(true, Ordering::SeqCst) {
            self.sink.queue(self.id);
        }
    }

    /// Host: re-arm, then take every call written so far, recording the
    /// number of the clipboard write it carries, if any
    /// ([`Self::clipboard_taken`]).
    pub fn take(&self) -> HostCalls {
        self.queued.store(false, Ordering::SeqCst);
        // The guard drops at the end of this statement: the record is made
        // outside the lock.
        let calls = std::mem::take(&mut *self.calls.lock());
        if let Some((number, _)) = &calls.clipboard {
            // Relaxed: the thread that takes is the one that reads it.
            self.clipboard_taken.store(*number, Ordering::Relaxed);
        }
        calls
    }

    /// Host: the number of the window's last clipboard write a take carried
    /// (0 before any). A Paste carries it, sampled after the host made the
    /// calls it owed and before it read the pasteboard: the window then
    /// knows which of its writes the read could have seen. A take records
    /// it whether or not the write then reached the pasteboard (a target
    /// with none drops it, and a refused write is logged), as the window
    /// cannot do better than the host's attempt. Read it on the thread
    /// that takes (the main thread in an app).
    pub fn clipboard_taken(&self) -> u32 {
        // Relaxed: written by `take`, on the thread that reads it.
        self.clipboard_taken.load(Ordering::Relaxed)
    }

    /// Host: [`Self::take`] when a wake is owed, else nothing, without
    /// locking. The host calls it at the start of every run-loop turn and
    /// before each window event, so the calls are made before any event of
    /// a later turn than their write is handled, and their wake, when it
    /// comes, finds the cell empty.
    pub fn take_if_queued(&self) -> Option<HostCalls> {
        // SeqCst, as `write`'s swap: a write whose swap this load misses
        // has also sent its wake, which takes it.
        self.queued.load(Ordering::SeqCst).then(|| self.take())
    }

    /// A cell whose wakes a [`CountingSink`] counts (`test`, `testing`):
    /// the loop harness and the headless step have no host.
    #[cfg(any(test, feature = "testing"))]
    pub fn counting(id: WindowId) -> (Arc<Self>, Arc<CountingSink>) {
        let sink = Arc::new(CountingSink::default());
        let cell = Self::new(id, Arc::clone(&sink) as Arc<dyn HostCallSink>);
        (Arc::new(cell), sink)
    }

    /// [`Self::counting`], with its jobs routed through `route` (`test`,
    /// `testing`): the harness routes them to its fake host.
    #[cfg(any(test, feature = "testing"))]
    pub fn counting_routed(
        id: WindowId,
        route: Arc<dyn JobRoute>,
    ) -> (Arc<Self>, Arc<CountingSink>) {
        let sink = Arc::new(CountingSink::default());
        let cell = Self::new(id, Arc::clone(&sink) as Arc<dyn HostCallSink>).with_route(route);
        (Arc::new(cell), sink)
    }
}

/// Counts the wakes it receives and wakes nothing (`test`, `testing`).
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Default)]
pub struct CountingSink {
    wakes: AtomicU32,
}

#[cfg(any(test, feature = "testing"))]
impl CountingSink {
    /// The wakes received so far.
    pub fn wakes(&self) -> u32 {
        // Relaxed: a reader that must see a wake is ordered after the
        // writer by other means (a join, or the loop harness's probe lock).
        self.wakes.load(Ordering::Relaxed)
    }
}

#[cfg(any(test, feature = "testing"))]
impl HostCallSink for CountingSink {
    fn queue(&self, _id: WindowId) {
        self.wakes.fetch_add(1, Ordering::Relaxed);
    }
}

/// The window a host makes its calls on: the winit window
/// ([`WindowCalls`]), or a test's recorder. Main thread only.
pub trait HostCallTarget {
    /// `Window::set_cursor`.
    fn set_cursor(&self, icon: CursorIcon);
    /// `Window::set_cursor_visible`.
    fn set_cursor_visible(&self, visible: bool);
    /// `Window::set_cursor_grab`.
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError>;
    /// Native window background colour (`F-219`, `NSWindow` and view layer).
    fn set_background(&self, color: Color) {
        let _ = color;
    }
    /// Put `text` on the pasteboard.
    fn write_clipboard(&self, text: &str) {
        let _ = text;
    }
    /// The system beep (macOS: the user's alert sound, played off the main
    /// thread).
    fn beep(&self) {}
}

/// A winit window as the host calls' target, with the pasteboard its
/// Copy and Cut write.
#[derive(Clone, Copy)]
pub struct WindowCalls<'a> {
    /// The window.
    pub window: &'a Window,
    /// The pasteboard, when the app has one: with none, a copy is dropped
    /// (and logged).
    pub clipboard: Option<&'a dyn ClipboardService>,
}

impl HostCallTarget for WindowCalls<'_> {
    fn set_cursor(&self, icon: CursorIcon) {
        self.window.set_cursor(icon);
    }

    fn set_cursor_visible(&self, visible: bool) {
        self.window.set_cursor_visible(visible);
    }

    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
        self.window.set_cursor_grab(mode)
    }

    fn set_background(&self, color: Color) {
        #[cfg(target_os = "macos")]
        {
            let _ = crate::graphics::metal_layer::set_window_background(self.window, color);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = color;
    }

    fn write_clipboard(&self, text: &str) {
        match self.clipboard {
            Some(clipboard) => write_clipboard(clipboard, text),
            None => tracing::warn!(
                bytes = text.len(),
                "a copy had no pasteboard to go to: the app opened none"
            ),
        }
    }

    fn beep(&self) {
        // The host makes its calls on the main thread; the sound plays on
        // the alert's own thread.
        #[cfg(target_os = "macos")]
        system_beep();
    }
}

/// Main thread: put `text` on `clipboard`. A write that fails is logged;
/// the pasteboard keeps what it held. Each write's time goes to the debug
/// log, as [`read_clipboard`]'s does. Crate-only: a write goes through
/// the window's host calls ([`HostCallTarget::write_clipboard`]), which
/// keep its number for the Paste after it.
pub(crate) fn write_clipboard(clipboard: &dyn ClipboardService, text: &str) {
    let start = tracing::enabled!(tracing::Level::DEBUG).then(std::time::Instant::now);
    let written = clipboard.write_text(text);
    if let Some(start) = start {
        tracing::debug!(
            micros = start.elapsed().as_micros(),
            bytes = text.len(),
            "the pasteboard write returned"
        );
    }
    if let Err(error) = written {
        tracing::warn!(%error, bytes = text.len(), "the pasteboard refused a copy");
    }
}

/// Main thread: the text on `clipboard`, for a Paste.
///
/// `None` when it holds none (empty, another type only, or unavailable).
/// The read waits on the
/// pasteboard server, and on the app that put the text there when that
/// app promised it lazily: the main thread waits, never the thread that
/// builds frames, and a frame the display link raises meanwhile is still
/// built (the link ticks on its own thread). Each read's time goes to the
/// debug log, read in a window run with a build that keeps debug events;
/// a build that compiles them out reads no clock.
pub fn read_clipboard(clipboard: &dyn ClipboardService) -> Option<String> {
    let start = tracing::enabled!(tracing::Level::DEBUG).then(std::time::Instant::now);
    let read = clipboard.read_text();
    if let Some(start) = start {
        tracing::debug!(
            micros = start.elapsed().as_micros(),
            bytes = read.as_ref().map_or(0, String::len),
            "the pasteboard read returned"
        );
    }
    match read {
        Ok(text) if !text.is_empty() => Some(text),
        Ok(_) | Err(ClipboardError::Empty | ClipboardError::WrongType) => None,
        Err(error) => {
            tracing::warn!(%error, "the pasteboard could not be read");
            None
        }
    }
}

/// Main thread (macOS): the user's alert sound, for a command nothing
/// answered and for a menu item the text view refuses: one play, on the
/// alert's own thread ([`crate::app::alert`], F-565), the call AppKit's
/// `NSBeep` makes. The main thread only hands it over, and returns without
/// waiting for the sound. Each call's main-thread time goes to the debug
/// log (`handed_off` says whether the play left the main thread), and the
/// play's own time to a second line from the alert's thread; read them in
/// a window run with a build that keeps debug events. A build that
/// compiles them out (release) reads no clock.
#[cfg(target_os = "macos")]
pub(crate) fn system_beep() {
    let alert = crate::app::alert::system();
    if !tracing::enabled!(tracing::Level::DEBUG) {
        alert.ask();
        return;
    }
    let start = std::time::Instant::now();
    let handed_off = alert.ask();
    tracing::debug!(
        micros = start.elapsed().as_micros(),
        handed_off,
        "the system beep returned"
    );
}

/// Host: make window `id`'s taken `calls` on `target`, in
/// [`HostCalls::in_order`]'s order. A grab that fails is logged; the drag
/// then continues inside the window only.
pub fn make_host_calls(calls: HostCalls, target: &impl HostCallTarget, id: WindowId) {
    for call in calls.in_order() {
        match call {
            HostCall::Cursor(icon) => target.set_cursor(icon),
            HostCall::CursorVisible(visible) => target.set_cursor_visible(visible),
            HostCall::Grab(mode) => {
                if let Err(err) = target.set_cursor_grab(mode) {
                    tracing::warn!(
                        ?err,
                        ?mode,
                        window_id = ?id,
                        "set_cursor_grab failed; drag continues inside window only"
                    );
                }
            }
            HostCall::Background(color) => target.set_background(color),
            HostCall::Clipboard((_, text)) => target.write_clipboard(&text),
            HostCall::Beep => target.beep(),
        }
    }
}

/// Host: make the calls each of `windows` owes, on its own target, before
/// their wakes are delivered. A window that owes nothing costs one atomic
/// load and gets no call.
pub fn make_owed_host_calls<'a, T: HostCallTarget + 'a>(
    windows: impl IntoIterator<Item = (&'a HostCallCell, &'a T)>,
) {
    for (cell, target) in windows {
        if let Some(calls) = cell.take_if_queued() {
            make_host_calls(calls, target, cell.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{OnceLock, Weak};
    use std::time::Duration;

    use super::*;

    /// A host that takes the calls inside its wake, on the writer's thread.
    /// A cell that woke its host while holding its lock would deadlock here.
    #[derive(Default)]
    struct TakingSink {
        cell: OnceLock<Weak<HostCallCell>>,
        taken: Mutex<Vec<HostCalls>>,
    }

    impl HostCallSink for TakingSink {
        fn queue(&self, _id: WindowId) {
            let cell = self
                .cell
                .get()
                .and_then(Weak::upgrade)
                .expect("the cell outlives its writes");
            self.taken.lock().push(cell.take());
        }
    }

    /// Wakes a host on another thread through a channel.
    struct ChannelSink(mpsc::Sender<()>);

    impl HostCallSink for ChannelSink {
        fn queue(&self, _id: WindowId) {
            let _ = self.0.send(());
        }
    }

    /// Records the calls made on it, in order; its grab fails.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<HostCall>>);

    impl HostCallTarget for Recorder {
        fn set_cursor(&self, icon: CursorIcon) {
            self.0.lock().push(HostCall::Cursor(icon));
        }

        fn set_cursor_visible(&self, visible: bool) {
            self.0.lock().push(HostCall::CursorVisible(visible));
        }

        fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), winit::error::ExternalError> {
            self.0.lock().push(HostCall::Grab(mode));
            Err(winit::error::ExternalError::Ignored)
        }

        fn set_background(&self, color: Color) {
            self.0.lock().push(HostCall::Background(color));
        }

        /// The target sees the text only, so the log's number is 0.
        fn write_clipboard(&self, text: &str) {
            self.0
                .lock()
                .push(HostCall::Clipboard((0, Arc::from(text))));
        }

        fn beep(&self) {
            self.0.lock().push(HostCall::Beep);
        }
    }

    fn cursor(icon: CursorIcon) -> HostCalls {
        HostCalls {
            cursor: Some(icon),
            ..HostCalls::default()
        }
    }

    #[test]
    fn a_write_wakes_the_host_once_until_it_takes() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(sink.wakes(), 1, "the clean-to-dirty edge wakes the host");
        cell.write(HostCalls {
            cursor_visible: Some(false),
            ..HostCalls::default()
        });
        assert_eq!(sink.wakes(), 1, "a dirty cell owes no second wake");
        assert_eq!(
            cell.take(),
            HostCalls {
                cursor: Some(CursorIcon::Pointer),
                cursor_visible: Some(false),
                ..HostCalls::default()
            },
            "one take gets every call written since the last"
        );
        assert!(cell.take().is_empty(), "a take empties the cell");
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(sink.wakes(), 2, "a write after a take wakes the host again");
    }

    /// Several cursor changes while the main thread is busy reach it as one
    /// call, the newest.
    #[test]
    fn the_last_cursor_wins_within_one_drain() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls {
            cursor: Some(CursorIcon::Pointer),
            cursor_visible: Some(false),
            ..HostCalls::default()
        });
        cell.write(cursor(CursorIcon::Text));
        cell.write(cursor(CursorIcon::Grab));
        assert_eq!(sink.wakes(), 1, "one wake for the three writes");
        let recorder = Recorder::default();
        make_host_calls(cell.take(), &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Grab),
                HostCall::CursorVisible(false)
            ],
            "the newest cursor is made once, and a call no newer write \
             carries stays"
        );
    }

    #[test]
    fn an_empty_write_owes_no_wake() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        cell.write(HostCalls::default());
        assert_eq!(sink.wakes(), 0);
        assert!(cell.take().is_empty());
    }

    #[test]
    fn the_host_makes_its_calls_in_a_fixed_order() {
        let bg = Color::rgb(240, 236, 228);
        let calls = HostCalls {
            cursor: Some(CursorIcon::Text),
            cursor_visible: Some(true),
            grab: Some(CursorGrabMode::Confined),
            background: Some(bg),
            clipboard: Some((1, Arc::from("copied"))),
            beep: true,
        };
        let recorder = Recorder::default();
        make_host_calls(calls, &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Text),
                HostCall::CursorVisible(true),
                HostCall::Grab(CursorGrabMode::Confined),
                HostCall::Background(bg),
                HostCall::Clipboard((0, Arc::from("copied"))),
                HostCall::Beep,
            ],
            "background follows the cursor's calls, then the pasteboard, the \
             beep comes last, and a failed grab stops nothing after it"
        );
        let only_visible = HostCalls {
            cursor_visible: Some(false),
            ..HostCalls::default()
        };
        assert_eq!(
            only_visible.in_order().collect::<Vec<_>>(),
            [HostCall::CursorVisible(false)],
            "only the calls carried are made"
        );
    }

    #[test]
    fn background_coalesces_last_write_and_runs_in_fixed_order() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let first = Color::rgb(12, 16, 20);
        let second = Color::rgb(245, 242, 236);
        let mut a = HostCalls::default();
        a.set_background(first);
        let mut b = HostCalls::default();
        b.set_background(second);
        cell.write(a);
        cell.write(cursor(CursorIcon::Pointer));
        cell.write(b);
        assert_eq!(sink.wakes(), 1, "one wake for coalesced background writes");

        let recorder = Recorder::default();
        make_host_calls(cell.take(), &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Pointer),
                HostCall::Background(second),
            ],
            "newest background wins and runs after cursor in fixed order"
        );
        assert!(cell.take().is_empty());
    }

    /// Beeps written between two takes sound once, and a newer write that
    /// carries none keeps the one owed; an empty take owes none.
    #[test]
    fn beeps_owed_between_takes_sound_once() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        let beep = HostCalls {
            beep: true,
            ..HostCalls::default()
        };
        cell.write(beep.clone());
        cell.write(beep);
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(sink.wakes(), 1, "one wake for the drain");
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [HostCall::Cursor(CursorIcon::Pointer), HostCall::Beep],
        );
        assert!(cell.take().is_empty(), "the beep was taken");
    }

    /// Two copies within one drain: the pasteboard gets the newer, once, as
    /// two copies the main thread made in turn would leave it; a newer write
    /// that carries none keeps it, and a take empties it.
    #[test]
    fn the_newest_copy_wins_within_one_drain() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        for (number, text) in [(1, "first"), (2, "last")] {
            cell.write(HostCalls {
                clipboard: Some((number, Arc::from(text))),
                ..HostCalls::default()
            });
        }
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(sink.wakes(), 1, "one wake for the drain");
        let recorder = Recorder::default();
        make_host_calls(cell.take(), &recorder, WindowId::next());
        assert_eq!(
            *recorder.0.lock(),
            [
                HostCall::Cursor(CursorIcon::Pointer),
                HostCall::Clipboard((0, Arc::from("last"))),
            ],
        );
        assert!(cell.take().is_empty(), "the copy was taken");
    }

    /// A target with no pasteboard: it drops the text, as `WindowCalls`
    /// with none does.
    struct NoPasteboard;

    impl HostCallTarget for NoPasteboard {
        fn set_cursor(&self, _icon: CursorIcon) {}

        fn set_cursor_visible(&self, _visible: bool) {}

        fn set_cursor_grab(
            &self,
            _mode: CursorGrabMode,
        ) -> Result<(), winit::error::ExternalError> {
            Ok(())
        }
    }

    fn copy(number: u32, text: &str) -> HostCalls {
        HostCalls {
            clipboard: Some((number, Arc::from(text))),
            ..HostCalls::default()
        }
    }

    /// The cell records the number of the last clipboard write a take
    /// carried: a merge keeps the newer and hands back the older, a take
    /// with no clipboard call keeps the record, and making the calls,
    /// whatever the target does with them, does not move it.
    #[test]
    fn the_cell_records_the_last_clipboard_number_taken() {
        let mut merged = copy(1, "a");
        assert_eq!(merged.merge(copy(2, "b")), Some((1, Arc::from("a"))));
        assert_eq!(merged.clipboard, Some((2, Arc::from("b"))));
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        assert_eq!(cell.clipboard_taken(), 0, "none taken yet");
        cell.write(copy(1, "a"));
        cell.write(copy(2, "b"));
        assert_eq!(cell.clipboard_taken(), 0, "a write records nothing");
        let calls = cell.take();
        assert_eq!(cell.clipboard_taken(), 2, "the take records the newest");
        cell.write(cursor(CursorIcon::Pointer));
        let later = cell.take();
        assert_eq!(cell.clipboard_taken(), 2, "a take with no copy keeps it");
        make_host_calls(calls.clone(), &Recorder::default(), WindowId::next());
        make_host_calls(calls, &NoPasteboard, WindowId::next());
        make_host_calls(later, &Recorder::default(), WindowId::next());
        assert_eq!(cell.clipboard_taken(), 2, "making the calls moves nothing");
    }

    /// The pasteboard's read and write through the service, as the host
    /// makes them: a read of nothing, or of another type, is no text, and
    /// so is an empty string.
    #[test]
    fn the_pasteboard_reads_text_only() {
        use crate::app::clipboard::{ClipboardImage, MemoryClipboardService};
        let clipboard = MemoryClipboardService::new();
        assert_eq!(read_clipboard(&clipboard), None, "empty");
        write_clipboard(&clipboard, "copied");
        assert_eq!(read_clipboard(&clipboard).as_deref(), Some("copied"));
        write_clipboard(&clipboard, "");
        assert_eq!(read_clipboard(&clipboard), None, "an empty string");
        let image = ClipboardImage {
            width: 1,
            height: 1,
            bytes: Arc::from(vec![0_u8; 4]),
        };
        clipboard
            .write_image(&image)
            .expect("the memory board takes it");
        assert_eq!(read_clipboard(&clipboard), None, "an image only");
    }

    /// The cursor hidden and shown again within one drain: the newest
    /// visibility is made, once.
    #[test]
    fn the_newest_visibility_wins_within_one_drain() {
        let (cell, _sink) = HostCallCell::counting(WindowId::next());
        for visible in [false, true] {
            cell.write(HostCalls {
                cursor_visible: Some(visible),
                ..HostCalls::default()
            });
        }
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(
            cell.take().in_order().collect::<Vec<_>>(),
            [
                HostCall::Cursor(CursorIcon::Pointer),
                HostCall::CursorVisible(true)
            ],
            "a newer write that carries no visibility keeps it"
        );
    }

    #[test]
    fn a_host_that_takes_inside_its_wake_gets_every_write() {
        let sink = Arc::new(TakingSink::default());
        let cell = Arc::new(HostCallCell::new(
            WindowId::next(),
            Arc::clone(&sink) as Arc<dyn HostCallSink>,
        ));
        sink.cell
            .set(Arc::downgrade(&cell))
            .expect("the cell is set once");
        cell.write(cursor(CursorIcon::Pointer));
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(
            *sink.taken.lock(),
            [cursor(CursorIcon::Pointer), cursor(CursorIcon::Text)],
            "the cell wakes outside its lock, and the take re-arms it before \
             taking, so each write after a take wakes the host again"
        );
    }

    /// A host that takes before it handles a window event: it makes the
    /// calls written so far, and the wake that follows finds nothing.
    #[test]
    fn a_take_before_an_event_leaves_the_wake_nothing() {
        let (cell, sink) = HostCallCell::counting(WindowId::next());
        assert_eq!(cell.take_if_queued(), None, "a clean cell owes nothing");
        cell.write(cursor(CursorIcon::Pointer));
        assert_eq!(
            cell.take_if_queued().and_then(|calls| calls.cursor),
            Some(CursorIcon::Pointer)
        );
        assert!(cell.take().is_empty(), "the wake finds the cell empty");
        cell.write(cursor(CursorIcon::Text));
        assert_eq!(sink.wakes(), 2, "a write after the early take wakes again");
    }

    /// The drain at a run-loop turn's start: each window that owes calls has
    /// them made on its own window, and a clean window gets no call.
    #[test]
    fn a_turn_start_drain_makes_each_owed_window_s_calls_and_no_other() {
        let (owing, owing_sink) = HostCallCell::counting(WindowId::next());
        let (clean, _clean_sink) = HostCallCell::counting(WindowId::next());
        let (answered, _answered_sink) = HostCallCell::counting(WindowId::next());
        owing.write(cursor(CursorIcon::Pointer));
        answered.write(cursor(CursorIcon::Text));
        let _ = answered.take();
        let targets = [
            Recorder::default(),
            Recorder::default(),
            Recorder::default(),
        ];
        make_owed_host_calls([
            (&*owing, &targets[0]),
            (&*clean, &targets[1]),
            (&*answered, &targets[2]),
        ]);
        assert_eq!(
            *targets[0].0.lock(),
            [HostCall::Cursor(CursorIcon::Pointer)]
        );
        assert!(
            targets[1].0.lock().is_empty(),
            "a clean window gets nothing"
        );
        assert!(
            targets[2].0.lock().is_empty(),
            "a window whose wake was answered gets nothing"
        );
        assert!(owing.take().is_empty(), "the wake finds the cell empty");
        assert_eq!(owing_sink.wakes(), 1);
    }

    /// The latch under two threads: however the writes and the takes
    /// interleave, the host is woken for the last write, or takes it in a
    /// take it was already making.
    #[test]
    fn the_last_write_always_reaches_the_host() {
        const WRITES: i32 = 20_000;
        let (wakes, woken) = mpsc::channel();
        let cell = Arc::new(HostCallCell::new(
            WindowId::next(),
            Arc::new(ChannelSink(wakes)),
        ));
        let host = {
            let cell = Arc::clone(&cell);
            std::thread::spawn(move || {
                // Only the last write carries `Grab`.
                let mut last = None;
                while last != Some(CursorIcon::Grab) {
                    woken
                        .recv_timeout(Duration::from_secs(5))
                        .expect("a write was left in the cell without a wake");
                    if let Some(icon) = cell.take().cursor {
                        last = Some(icon);
                    }
                }
            })
        };
        for x in 0..WRITES {
            let icon = if x == WRITES - 1 {
                CursorIcon::Grab
            } else if x % 2 == 0 {
                CursorIcon::Pointer
            } else {
                CursorIcon::Text
            };
            cell.write(cursor(icon));
        }
        host.join().expect("the host took the last write");
    }
}
