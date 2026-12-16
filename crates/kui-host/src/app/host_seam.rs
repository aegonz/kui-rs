//! The host seam's executors (host-seam note §3.2, §3.5).
//!
//! Where a window's requests to the OS run and answer. The data is
//! kui-types' (`kui_types::host`).
//!
//! - **The process executor** ([`ProcessExecutor`]) runs every main job,
//!   on the main thread, only in its own run-loop source's callback: never
//!   inside winit's handler, where a nested AppKit loop breaks winit, and
//!   never on the text view's drain before a Paste. Its state is its own
//!   (the windows it serves, the process queue), so no callback needs the
//!   runner's `App`, which winit holds borrowed for the whole run.
//! - **The worker** runs the jobs that may block, on a thread of its own
//!   (`host_worker`).
//! - **[`HostSeam`]** is their thread-safe side: the process queue, the
//!   process executor's wake and the worker. Each window's cell routes its
//!   jobs through it ([`JobRoute`]); [`HostHandle`] submits to it.
//! - **[`HostHandle`] and [`HostFuture`]** are the seam for code that is
//!   not a view: a task awaits the answer, runtime-free.
//!
//! With `testing`, this module also holds the `FakeHost`, which takes the
//! place of both executors in tests, the Keychain's fake
//! (`MemoryKeychain`) and the panels' (`ScriptedPanels`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::rc::Rc;
#[cfg(target_os = "macos")]
use std::rc::Weak;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use kui_types::host::{
    Ask, Executor, FromReply, HostError, HostJob, HostReply, HostRequest, ReplySink, Ticket,
};
use parking_lot::Mutex;

use crate::app::app_events::AppEvents;
use crate::app::host_calls::{HostCallCell, JobRoute, RUNAWAY_HAND_OFF};
use crate::app::host_worker::HostWorker;
use crate::app::identity::{AppIdentity, identity};
use crate::app::ime_slot::ImeWake;
use crate::app::job_queue::JobQueue;
use crate::app::services::panels::{NoPanels, Panels, Sheets, count_focus_gain, count_focus_loss};
use crate::event::WindowEvent;
use crate::input::{FocusLossCause, InputEvent};
use crate::window::WindowId;

/// The main thread's job times, for a window check's record (`metrics`).
#[cfg(feature = "metrics")]
pub use crate::app::job_times::{MainJobTimes, main_job_times};
#[cfg(any(test, feature = "testing"))]
pub use crate::app::memory_keychain::MemoryKeychain;
#[cfg(any(test, feature = "testing"))]
pub use crate::app::scripted_panels::ScriptedPanels;
/// The panels' ends and the window's key focus, for a window check's record.
#[doc(hidden)]
pub use crate::app::services::panels::{
    FocusLosses, PanelEnds, focus_losses, panel_ends, sheet_key_trace, sheet_key_trace_on,
};
#[cfg(any(test, feature = "testing"))]
pub use fake::{FakeHost, Seen};

/// The seam's thread-safe side: the process queue and the process
/// executor's wake, and the worker. Every [`HostHandle`] and every window
/// cell's route ([`JobRoute`]) share it.
pub struct HostSeam {
    /// No services here ([`ProcessExecutor::unsupported`]): every request
    /// answers `Unsupported` as it is submitted.
    unsupported: bool,
    /// Main jobs from a [`HostHandle`] (no window).
    process: JobQueue,
    /// Signals the process executor's source; one signal however many come
    /// before it runs.
    main: Arc<dyn ImeWake>,
    worker: HostWorker,
    /// The app's identity as this executor's code reads it: the process's
    /// for the system executor, a scratch one for a headless or test
    /// executor ([`AppIdentity::scratch`]).
    identity: Cow<'static, AppIdentity>,
}

impl std::fmt::Debug for HostSeam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSeam")
            .field("process_queued", &self.process.is_queued())
            .field("worker", &self.worker)
            .finish_non_exhaustive()
    }
}

impl HostSeam {
    fn new(main: Arc<dyn ImeWake>, worker: RunWorker, identity: Cow<'static, AppIdentity>) -> Self {
        Self {
            unsupported: false,
            process: JobQueue::default(),
            main,
            worker: HostWorker::new(worker),
            identity,
        }
    }

    /// Any thread: queue `job` for its executor. A main job wakes the
    /// process executor at once on its queue's clean-to-dirty edge; a
    /// worker job wakes the worker through `wake_defer` (or, the first one
    /// from a frame-path thread, the process executor, which makes the
    /// worker's thread). A cancel whose request has left the queue owes
    /// no wake (`JobQueue::push`), except a panel's (`Cancel`'s `wakes`):
    /// its panel may show, and the process executor closes it, so that
    /// cancel wakes the process executor like a request.
    fn submit(&self, job: HostJob) {
        if self.unsupported {
            job.answer(Err(HostError::Unsupported));
            return;
        }
        match job.executor() {
            Executor::Main => {
                if self.process.push(job) {
                    self.main.wake();
                }
            }
            Executor::Worker => {
                if self.worker.push(job) {
                    self.main.wake();
                }
            }
        }
    }
}

impl JobRoute for HostSeam {
    /// The process executor checks every window's job latch on its pass.
    fn main_jobs(&self, _cell: &HostCallCell) {
        self.main.wake();
    }

    /// A frame-path hand-off that finds no worker thread signals the
    /// process executor, whose pass makes it: never inside a frame.
    fn worker(&self, job: HostJob) {
        if self.worker.push(job) {
            self.main.wake();
        }
    }
}

/// The route where the host has no services (off macOS): every job a
/// window hands off answers `Unsupported` there, at once.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoServices;

impl JobRoute for NoServices {
    fn main_jobs(&self, cell: &HostCallCell) {
        let mut jobs = Vec::new();
        cell.take_jobs(&mut jobs);
        for job in jobs {
            job.answer(Err(HostError::Unsupported));
        }
    }

    fn worker(&self, job: HostJob) {
        job.answer(Err(HostError::Unsupported));
    }
}

/// A window the process executor serves: its cell, which holds its jobs,
/// and the host calls it owes, made before its jobs run.
pub trait MainWindow {
    /// The window's host-call cell.
    fn cell(&self) -> &HostCallCell;
    /// Make the host calls the window owes, on its window
    /// (`make_owed_host_calls`); nothing when its window is gone.
    fn make_calls(&self);
    /// The window a panel shows on as a sheet; `None` once it has gone
    /// (the panel then answers `NoWindow`), and for a window with no
    /// system window (tests).
    fn window(&self) -> Option<Arc<winit::window::Window>> {
        None
    }
    /// Whether the window's close has begun: the runner hides it then, its
    /// UI thread still running. A panel asked for it from then on answers
    /// `NoWindow`, even while the app is hidden (host-seam note §4 (e)),
    /// and a close that ends its sheets only now counts as after the hide
    /// (`panel_ends`).
    fn closing(&self) -> bool {
        false
    }
    /// Send the window a loss of key focus with cause
    /// [`FocusLossCause::Elsewhere`], stamped at its receipt, in order with
    /// its input: its sheet left the live-sheet table with key away from
    /// it and from the window, so the loss the window heard, which went to
    /// that sheet, was not the last. Nothing by default (no window to send
    /// to).
    fn send_focus_lost(&self) {}
    /// Hand the window's press in progress to the system's window drag
    /// ([`DragWindow`](kui_types::host::DragWindow)): its kept primary
    /// mouse-down, while that button is still down and the window can move
    /// (`crate::window::title_bar::drag_window`). Returns whether the press
    /// was handed over; it is refused with no press kept, with the button
    /// up, in full screen, or when the window is not movable. `false` by
    /// default (no system window).
    fn drag_window(&self) -> bool {
        false
    }
    /// Do the user's title-bar double-click action on the window
    /// ([`TitleBarAction`](kui_types::host::TitleBarAction),
    /// `crate::window::title_bar::title_bar_action`). Nothing by default.
    fn title_bar_action(&self) {}
    /// Send the window the pointer taken
    /// ([`InputEvent::PointerCaptureLost`]),
    /// stamped at its receipt, in order with its input: the system's
    /// window drag has its press, so the press ends there, and its
    /// button-up, if one ever comes, does nothing. Nothing by default.
    fn send_pointer_lost(&self) {}
}

/// What runs one main job: the system services in an app, a recorder in
/// tests. On the main thread; it answers the job, or drops it (`Lost`).
pub type RunMain = Box<dyn Fn(HostJob)>;

/// The most jobs one pass of the process executor pops from one queue
/// before it lets the run loop turn ([`ProcessExecutor::drain`]): the
/// runaway hand-off's number.
pub const PASS_LIMIT: usize = RUNAWAY_HAND_OFF;

/// What runs one worker job: the worker's services in an app, a recorder
/// in tests. On the worker's thread; it answers the job, or drops it
/// (`Lost`).
pub type RunWorker = Box<dyn Fn(HostJob) + Send + Sync>;

/// The process executor (host-seam note §3.2, "The main executor").
///
/// It runs every main job, on the main thread, in its own source's
/// callback, and keeps the live-sheet table (§4 (e)): the open and save
/// panels showing.
///
/// **One pass** ([`Self::drain`]): for each window whose job latch is set,
/// pop its jobs one at a time, and for each make the host calls the window
/// owes, then run the job; then the process queue's jobs. A job is popped
/// before the calls are made: a window writes its calls before it hands
/// off the jobs after them, so every call a popped job followed is in the
/// cell by then, and a Copy and then an Open URL from one handler reach
/// the OS in that order. A job leaves its queue only to run, so a cancel
/// handed off while another job runs (a nested loop's, or from the UI
/// thread meanwhile) still removes the jobs behind it. No borrow of the
/// executor's state is held while a job runs.
///
/// **Re-entry.** A job may run a nested AppKit loop, in which the source's
/// callback can run again. That nested pass sets `again`, makes the
/// worker's thread when a frame-path request owes it (F-749), and
/// returns; it runs no job, delivers no app event and never signals (a
/// signal would fire on every turn of the nested loop and hold the main
/// thread busy). The outer pass runs again while `again` is set. If the
/// OS refuses that thread, the worker jobs queued answer `Unsupported`
/// there, inside the nested loop, running their reply sinks: a job that
/// runs a nested loop must not hold a lock or a borrow that a reply sink
/// takes.
///
/// **No request hangs.** A job that panics, or whose window's owed calls
/// panic before it runs, answers `Lost` (its drop) and is logged; the pass
/// goes on. At exit ([`Self::stop`]) the main queues close: the jobs
/// still queued answer `Lost` (each inside a catch, `answer_each`), a
/// request made later answers `Closed`; the worker drains what it has
/// queued, within a bound, and stops.
///
/// **The worker's thread** is made by this executor's pass when the first
/// worker request came from a frame-path thread, so no frame pays for it
/// (B6).
///
/// **The app event route** ([`Self::app_events`], host-seam note §3.4)
/// signals the same wake; each round of a pass moves its waiting events to
/// the owner window's sink, last.
///
/// **Panels** (host-seam note §4 (e)): a panel request shows its panel as
/// a sheet on the asking window (free-standing from a handle) and enters
/// the live-sheet table, from which its completion answers. A cancel of a
/// panel showing closes it, unanswered. A window that closes, and the run
/// that ends, answer their panels `Lost` first, then end them
/// ([`Self::end_sheets`], [`Self::stop_main`]).
pub struct ProcessExecutor {
    seam: Arc<HostSeam>,
    /// The app event route's main-thread side.
    app_events: AppEvents,
    windows: RefCell<Vec<Rc<dyn MainWindow>>>,
    run: RunMain,
    /// The live-sheet table.
    sheets: Rc<Sheets>,
    /// A pass is running (a callback inside it sets `again` and makes an
    /// owed worker thread; see Re-entry).
    draining: Cell<bool>,
    /// A callback ran during the pass: run the pass again.
    again: Cell<bool>,
    /// The passes run, nested callbacks included (tests).
    #[cfg(test)]
    callbacks: Cell<u32>,
    /// The run-loop source whose callback runs the pass ([`Self::on_this_thread`]).
    #[cfg(target_os = "macos")]
    _source: Option<crate::window::main_wake::MainWakeSource>,
}

impl std::fmt::Debug for ProcessExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessExecutor")
            .field("seam", &self.seam)
            .field("windows", &self.windows.borrow().len())
            .field("draining", &self.draining.get())
            .finish_non_exhaustive()
    }
}

impl ProcessExecutor {
    /// The system executor, on this thread's run loop (the main thread's
    /// in an app; the runner makes it before the event loop runs): main
    /// jobs run the system services, worker jobs the worker's. It carries
    /// the process's identity ([`identity`]).
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn system() -> Rc<Self> {
        Self::on_this_thread_with(
            Box::new(crate::app::services::run_main),
            Box::new(crate::app::services::run_worker),
            Box::new(crate::app::services::panels::AppKitPanels),
            Cow::Borrowed(identity()),
        )
    }

    /// An executor whose run-loop source sits on this thread's run loop, in
    /// its common modes; its callback runs [`Self::drain`]. Main jobs run
    /// with `run`, worker jobs with `worker`; a panel request answers
    /// `Unsupported` (the system executor shows AppKit's). It carries a
    /// scratch identity ([`AppIdentity::scratch`]): its services are the
    /// caller's, as in a test.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn on_this_thread(run: RunMain, worker: RunWorker) -> Rc<Self> {
        Self::on_this_thread_with(
            run,
            worker,
            Box::new(NoPanels),
            Cow::Owned(AppIdentity::scratch()),
        )
    }

    #[cfg(target_os = "macos")]
    fn on_this_thread_with(
        run: RunMain,
        worker: RunWorker,
        panels: Box<dyn Panels>,
        identity: Cow<'static, AppIdentity>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let this = this.clone();
            // The callback holds the executor weakly: the executor owns the
            // source, and the source's callout owns the callback.
            let source = crate::window::main_wake::MainWakeSource::new(move || {
                if let Some(executor) = this.upgrade() {
                    executor.drain();
                }
            });
            let wake: Arc<dyn ImeWake> = source.wake();
            Self::make(wake, run, worker, panels, identity, Some(source))
        })
    }

    /// An executor with no services, for a host that has none (off macOS):
    /// a [`HostHandle`]'s request answers `Unsupported` as it is asked, and
    /// nothing ever runs or wakes. (A window's cell routes through
    /// [`NoServices`] there.) It carries the process's identity.
    #[must_use]
    pub fn unsupported() -> Rc<Self> {
        let mut this = Self::make(
            Arc::new(NoWake),
            Box::new(|job: HostJob| drop(job)),
            Box::new(|job: HostJob| drop(job)),
            Box::new(NoPanels),
            Cow::Borrowed(identity()),
            #[cfg(target_os = "macos")]
            None,
        );
        Arc::get_mut(&mut this.seam)
            .expect("the new seam's only holder")
            .unsupported = true;
        Rc::new(this)
    }

    /// An executor woken through `wake`, whose passes the caller runs
    /// ([`Self::drain`]): for headless tests. A panel request answers
    /// `Unsupported`. It carries a scratch identity
    /// ([`AppIdentity::scratch`]), so nothing reads the app's data folder.
    #[must_use]
    pub fn with_wake(wake: Arc<dyn ImeWake>, run: RunMain, worker: RunWorker) -> Rc<Self> {
        Self::with_panels(wake, run, worker, Box::new(NoPanels))
    }

    /// [`Self::with_wake`] whose panels `panels` makes.
    pub(crate) fn with_panels(
        wake: Arc<dyn ImeWake>,
        run: RunMain,
        worker: RunWorker,
        panels: Box<dyn Panels>,
    ) -> Rc<Self> {
        Rc::new(Self::make(
            wake,
            run,
            worker,
            panels,
            Cow::Owned(AppIdentity::scratch()),
            #[cfg(target_os = "macos")]
            None,
        ))
    }

    fn make(
        wake: Arc<dyn ImeWake>,
        run: RunMain,
        worker: RunWorker,
        panels: Box<dyn Panels>,
        identity: Cow<'static, AppIdentity>,
        #[cfg(target_os = "macos")] source: Option<crate::window::main_wake::MainWakeSource>,
    ) -> Self {
        Self {
            app_events: AppEvents::new(Arc::clone(&wake)),
            seam: Arc::new(HostSeam::new(wake, worker, identity)),
            windows: RefCell::new(Vec::new()),
            run,
            sheets: Sheets::new(panels),
            draining: Cell::new(false),
            again: Cell::new(false),
            #[cfg(test)]
            callbacks: Cell::new(0),
            #[cfg(target_os = "macos")]
            _source: source,
        }
    }

    /// The seam: a window cell's route ([`HostCallCell::with_route`]).
    pub fn seam(&self) -> &Arc<HostSeam> {
        &self.seam
    }

    /// The app event route (host-seam note §3.4): the runner installs its
    /// Apple Event target, tells it when the owner window is ready, and
    /// closes it as the exit begins; this executor's passes deliver.
    #[must_use]
    pub fn app_events(&self) -> &AppEvents {
        &self.app_events
    }

    /// A handle for code that is not a view ([`HostHandle`]).
    #[must_use]
    pub fn handle(&self) -> HostHandle {
        HostHandle {
            seam: Arc::clone(&self.seam),
        }
    }

    /// Serve `window` from now on (at its open, before its UI thread
    /// starts). A window whose jobs already wait (its UI thread handed off
    /// first, and a pass skipped the window it did not know) is signalled
    /// for: its latch is set, so no later hand-off would wake the executor.
    pub fn add(&self, window: Rc<dyn MainWindow>) {
        let waiting = window.cell().jobs_queued();
        self.windows.borrow_mut().push(window);
        if waiting {
            self.seam.main.wake();
        }
    }

    /// Stop serving window `id` (at its close, after its UI thread ended):
    /// its job field closes, so a later hand-off's main jobs answer
    /// `Closed` (a UI thread detached past its bound), and the requests it
    /// still holds move to the process queue, whose next pass reaches them
    /// (at exit, [`Self::stop_main`] answers them `Lost` if no pass came
    /// first). A view's request among them whose state went with the
    /// window is not wanted any more, and that pass drops it unrun
    /// ([`HostJob::wanted`], B2a's ruling); a request sent for its effect
    /// alone runs. The cancels it holds drop here, unanswered (they carry
    /// no sink): moved, they would wait in the process queue for a request
    /// that may never come. Its panels, if any still show (the runner ends
    /// them as the close begins: [`Self::end_sheets`]), answer `Lost` and
    /// end here, so a panel's dropped cancel leaves none showing.
    pub fn remove(&self, id: WindowId) {
        let removed = {
            let mut windows = self.windows.borrow_mut();
            let at = windows.iter().position(|window| window.cell().id() == id);
            at.map(|at| windows.remove(at))
        };
        let Some(window) = removed else {
            return;
        };
        let ended = self.sheets.end_window(window.cell().host_id());
        if ended > 0 {
            crate::app::services::panels::count_removal(ended);
            tracing::warn!(ended, "a removed window's panels ended at its removal");
        }
        // A pass running now (this is a job's nested loop) moved past an
        // index that just shifted: it runs again.
        if self.draining.get() {
            self.again.set(true);
        }
        let mut jobs = Vec::new();
        window.cell().close_jobs(&mut jobs);
        let mut wake = false;
        for job in jobs {
            if !job.is_cancel() {
                wake |= self.seam.process.push(job);
            }
        }
        if wake {
            self.seam.main.wake();
        }
    }

    /// The window at `at`, its borrow released at once.
    fn window_at(&self, at: usize) -> Option<Rc<dyn MainWindow>> {
        self.windows.borrow().get(at).map(Rc::clone)
    }

    /// One pass (the source's callback): the worker's thread, if a
    /// frame-path request owed it; then each window's jobs, each after the
    /// calls the window owes, then the process queue's, in order, then the
    /// app events waiting, to the owner's sink; all of it again while a
    /// nested callback asked. A nested callback (a job's nested AppKit
    /// loop: a menu, a modal) makes the worker's thread too when a
    /// frame-path request owes it (one load once the thread exists, two
    /// before; the queue's lock once if a cancel left the latch set), so
    /// that request does not wait out the nested loop (F-749). A queue whose
    /// latch is clear costs one load. Allocates nothing (but the one time
    /// it makes the worker's thread).
    ///
    /// A visit pops at most [`PASS_LIMIT`] jobs from one queue. A queue
    /// left holding jobs keeps its latch set, so no push will signal: the
    /// pass signals the source once as it ends, and the run loop turns (an
    /// input event, a frame) before the next pass. A producer as fast as
    /// its jobs never holds the main thread.
    pub fn drain(&self) {
        #[cfg(test)]
        self.callbacks.set(self.callbacks.get() + 1);
        if self.draining.replace(true) {
            // A nested loop inside a job: never signal; the outer pass
            // loops. A frame-path worker request's thread is made now, not
            // when the nested loop ends; it runs no job, delivers no app
            // event and sends no signal. (If the OS refuses the thread,
            // the worker jobs queued answer `Unsupported` here, running
            // their sinks.)
            self.again.set(true);
            self.seam.worker.make_owed_thread();
            return;
        }
        let mut left = false;
        loop {
            self.again.set(false);
            // A frame-path push's worker thread, made here, off every
            // frame, in each round (a nested callback makes it as well,
            // F-749).
            self.seam.worker.make_owed_thread();
            let mut at = 0;
            while let Some(window) = self.window_at(at) {
                at += 1;
                let cell = window.cell();
                if cell.jobs_queued() {
                    left |= self.visit(|| cell.pop_job(), || window.make_calls());
                }
            }
            if self.seam.process.is_queued() {
                left |= self.visit(|| self.seam.process.pop(), || {});
            }
            // One load while no app event waits.
            self.app_events.pump();
            if !self.again.get() {
                break;
            }
        }
        self.draining.set(false);
        if left {
            // The outer pass only: a nested callback never gets here.
            self.seam.main.wake();
        }
    }

    /// Pop and run one queue's jobs, each after `before`, up to
    /// [`PASS_LIMIT`]. Returns whether the limit stopped it (jobs may be
    /// left, its latch set).
    ///
    /// The pop, `before` (the window's owed calls) and the job run inside
    /// one `catch_unwind`: a panic in any of them must not unwind into the
    /// run loop, which aborts. A panic after the pop answers the job
    /// `Lost` (it drops as it unwinds), is logged, and the visit goes on.
    /// A pop that panicked took no job, so the visit ends there rather than
    /// spin on it; its latch stays set, so the queue waits for the next
    /// pass another wake brings. (A pop does not panic: its lock ignores
    /// poison.) The panic's payload drops inside a catch of its own: a
    /// payload whose drop panics must not unwind either.
    ///
    /// A panic in `before` loses the rest of that window's owed calls:
    /// they were taken as one batch. A cursor change after the panicking
    /// call, say, waits for the view's next one. No latch stays set.
    fn visit(&self, mut pop: impl FnMut() -> Option<HostJob>, mut before: impl FnMut()) -> bool {
        for _ in 0..PASS_LIMIT {
            let mut ticket = None;
            let step = catch_unwind(AssertUnwindSafe(|| {
                let Some(job) = pop() else {
                    return false;
                };
                ticket = Some(job.ticket);
                before();
                self.run_one(job);
                true
            }));
            match step {
                Ok(true) => {}
                Ok(false) => return false,
                Err(payload) => {
                    drop_payload(payload);
                    let Some(ticket) = ticket else {
                        tracing::error!("a main host queue's pop panicked; the visit ends");
                        return false;
                    };
                    tracing::error!(
                        ?ticket,
                        "a main host job, or the calls made before it, panicked; it answered Lost"
                    );
                }
            }
        }
        true
    }

    /// Run one job, timed at debug level and, with `metrics`, into the
    /// main-job table (`crate::app::job_times`); a job nobody wants any more
    /// drops unrun ([`wanted`]), untimed, and a job that panics is not
    /// timed either. A panel request shows its panel
    /// ([`Self::show_panel`]); a cancel of a panel showing closes it;
    /// every other job runs with `run`.
    fn run_one(&self, job: HostJob) {
        let Some(job) = wanted(job) else {
            return;
        };
        let ticket = job.ticket;
        let timed = (cfg!(feature = "metrics") || tracing::enabled!(tracing::Level::DEBUG))
            .then(Instant::now);
        match job.request {
            HostRequest::OpenPanel(_) | HostRequest::SavePanel(_) => self.show_panel(job),
            HostRequest::DragWindow(_) | HostRequest::TitleBarAction(_) => {
                self.title_bar_job(job);
            }
            HostRequest::Cancel { ticket, .. } if self.sheets.cancel(ticket) => {}
            _ => (self.run)(job),
        }
        if let Some(start) = timed {
            let micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
            #[cfg(feature = "metrics")]
            crate::app::job_times::keep_job(micros);
            tracing::debug!(?ticket, micros, "a main host job ran");
        }
    }

    /// Run `job`, a window drag or the double-click action, on its window,
    /// found by its host id: a drag the system took sends the window the
    /// pointer taken ([`MainWindow::send_pointer_lost`]) before the job
    /// answers. Answers `Done`, also for a drag the button's release came
    /// before; `NoWindow` for a request from no window, from one the
    /// executor no longer serves, or from one whose close has begun.
    fn title_bar_job(&self, job: HostJob) {
        let found = job.window.and_then(|host_id| {
            self.windows
                .borrow()
                .iter()
                .find(|window| window.cell().host_id() == host_id)
                .map(Rc::clone)
        });
        let Some(window) = found.filter(|window| !window.closing()) else {
            crate::app::services::answer(job, Err(HostError::NoWindow));
            return;
        };
        if matches!(job.request, HostRequest::DragWindow(_)) {
            if window.drag_window() {
                window.send_pointer_lost();
            }
        } else {
            window.title_bar_action();
        }
        crate::app::services::answer(job, Ok(HostReply::Done));
    }

    /// Show `job`'s panel: a sheet on its window, found by its host id
    /// (`NoWindow` once that window has left the executor), or
    /// free-standing for a request from a handle.
    fn show_panel(&self, job: HostJob) {
        let parent = match job.window {
            None => None,
            Some(host_id) => {
                let found = self
                    .windows
                    .borrow()
                    .iter()
                    .find(|window| window.cell().host_id() == host_id)
                    .map(Rc::clone);
                let Some(found) = found else {
                    crate::app::services::answer(job, Err(HostError::NoWindow));
                    return;
                };
                Some(found)
            }
        };
        self.sheets.show(job, parent.as_ref());
    }

    /// The window of host id `window` closes: before it hides, its panels
    /// answer `Lost`, then end (a sheet's end runs its completion as a
    /// user's Cancel, which then answers nothing). Returns how many ended.
    /// Main thread, outside the executor's pass (a close in winit's
    /// handler): ending a sheet runs no nested loop. Each end is counted
    /// (`panel_ends`), apart when the window's close had already begun
    /// ([`MainWindow::closing`]): the window hid with its sheet up.
    pub fn end_sheets(&self, window: u64) -> usize {
        let hidden = self
            .windows
            .borrow()
            .iter()
            .find(|served| served.cell().host_id() == window)
            .is_some_and(|served| served.closing());
        let ended = self.sheets.end_window(window);
        crate::app::services::panels::count_close(ended, hidden);
        ended
    }

    /// Tag `event`, translated from the OS event of the window of host id
    /// `window`, with what only this executor knows: a loss of key focus
    /// while one of the window's sheets is in the live-sheet table is taken
    /// to be that sheet taking key ([`FocusLossCause::OwnSheet`]). A window
    /// whose sheet shows is not key (the sheet is). It can be key with an
    /// entry for a moment: before its sheet shows, with a sheet queued
    /// behind one going, or back from the Dock before its sheet takes key.
    /// A loss to another app then is tagged `OwnSheet` too, which ends in
    /// the same state as the sheet taking key first, unless the sheet never
    /// shows; when its completion then runs with key elsewhere, the window
    /// is sent the loss again as `Elsewhere` ([`MainWindow::send_focus_lost`]).
    /// A free-standing panel is not the window's: the cause stays as the
    /// translator wrote it. Each loss is counted ([`focus_losses`]), and
    /// each gain of key (for a window check's wait for key). Any other
    /// event is left as is. Main thread, on each event the translator
    /// gives: a discriminant test or two for any other event.
    #[inline]
    pub fn tag_focus_loss(&self, window: u64, event: &mut WindowEvent) {
        match event {
            WindowEvent::Input(InputEvent::WindowFocusLost { cause, .. }) => {
                if self.sheets.shows_on(window) {
                    *cause = FocusLossCause::OwnSheet;
                }
                count_focus_loss(*cause);
                if sheet_key_trace_on() {
                    sheet_key_trace(format_args!(
                        "tag window={window} cause={cause:?} in_pass={} showing={}",
                        self.draining.get(),
                        self.sheets.len()
                    ));
                }
            }
            WindowEvent::Input(InputEvent::WindowFocusGained { .. }) => count_focus_gain(),
            _ => {}
        }
    }

    /// How many panels show (tests).
    #[cfg(test)]
    pub(crate) fn sheets_showing(&self) -> usize {
        self.sheets.len()
    }

    /// At exit: [`Self::stop_main`], then [`Self::stop_worker`]. Returns
    /// whether the worker drained and ended in time.
    pub fn stop(&self, within: Duration) -> bool {
        self.stop_main();
        self.stop_worker(within)
    }

    /// At exit, once the windows have closed: the panels still showing
    /// (a free-standing one's) answer `Lost` and end; then close the
    /// process queue and every window's field, so a main request made from
    /// now on answers `Closed` (a [`HostHandle`]'s, an exit hook's, a
    /// detached UI thread's hand-off) and none waits for a pass that will
    /// not come (the main thread is the one exiting); answer `Lost` to
    /// every main job still queued (into closed inboxes, on this thread).
    /// The worker keeps serving, for an exit hook's worker requests.
    pub fn stop_main(&self) {
        self.sheets.end_all();
        self.close_main();
    }

    /// At exit, after the exit hook, the worker's drain: seal its queue (a
    /// request made from now on answers `Closed`), let its thread serve what
    /// is queued and end, within `within`. Past it, what still waits
    /// answers `Lost` and the thread ends after its current job, detached.
    /// Returns whether it ended in time. A request sent for its effect (a
    /// Keychain write a close handler or the hook sent) runs here, after
    /// the window has gone; a view's request whose state went with the
    /// window is dropped unrun, as at any pass ([`HostJob::wanted`]).
    pub fn stop_worker(&self, within: Duration) -> bool {
        self.seam.worker.stop(within)
    }

    /// Close the process queue and every window's field; what waits
    /// answers `Lost` here, past every lock and borrow, each answer inside
    /// a catch ([`answer_each`]): this runs before the exit hook, and a
    /// panicking sink must not skip it.
    fn close_main(&self) {
        let mut jobs = Vec::new();
        self.seam.process.close(&mut jobs);
        for window in self.windows.borrow().iter() {
            window.cell().close_jobs(&mut jobs);
        }
        answer_each(jobs, HostError::Lost);
    }
}

impl Drop for ProcessExecutor {
    /// The seam outlives its executor in every [`HostHandle`]: close it
    /// even when the run ended without [`ProcessExecutor::stop`] (an event
    /// loop error), so a later request answers `Closed`; panels still
    /// showing answer `Lost` and end. The worker is asked to end, not
    /// waited for. After a stop, this does nothing more.
    fn drop(&mut self) {
        self.app_events.close();
        self.sheets.end_all();
        self.close_main();
        self.seam.worker.begin_stop();
    }
}

/// `job`, unless nobody wants it any more ([`HostJob::wanted`]): a view's
/// request whose state has gone, its window closed or the state removed
/// (B2a's ruling, host-seam note §3.2's cancellation table). That job
/// drops here unrun and unanswered, as its cancel would have taken it out
/// of its queue. Both executors ask just before they run a job: one check,
/// under the requester's inbox lock, never on a frame path.
pub(crate) fn wanted(mut job: HostJob) -> Option<HostJob> {
    if job.wanted() {
        return Some(job);
    }
    tracing::debug!(ticket = ?job.ticket, "a host request whose requester had gone dropped unrun");
    job.forget();
    None
}

/// The wake of an executor that never runs ([`ProcessExecutor::unsupported`]).
struct NoWake;

impl ImeWake for NoWake {
    fn wake(&self) {}
}

/// Drop a caught panic's payload, catching a panic in its drop (whose own
/// payload is leaked): nothing unwinds into the run loop, nor out of the
/// exit's steps ([`answer_each`]), nor out of the app event route's
/// delivery and Apple Event handlers.
pub(crate) fn drop_payload(payload: Box<dyn std::any::Any + Send>) {
    if let Err(again) = catch_unwind(AssertUnwindSafe(move || drop(payload))) {
        std::mem::forget(again);
    }
}

/// Answer each of `jobs` `error`, in order, each inside a `catch_unwind`
/// of its own (F-748): the batches the main thread answers at exit (the
/// main queues' `Lost`, the worker's drain past its bound and with no
/// thread, and the worker's close when the executor drops without a stop)
/// and a refused worker thread's `Unsupported` (in the process executor's
/// pass, too). A reply sink is app code (a future's waker): a panic in one
/// is logged and its payload dropped ([`drop_payload`]), and the answers
/// after it still go, with no unwind out of the exit's steps (the exit
/// hook still runs; nothing unwinds into AppKit's `terminate:`, nor out of
/// a run-loop callback, which aborts). A cancel drops, answering nothing
/// (KUI's cancels carry no sink). Nothing more than the answers themselves
/// while none panics.
///
/// This guards builds that unwind (dev, tests, an app built with
/// unwinding). In a `panic = "abort"` build (KUI's release profile) a
/// panicking sink ends the process where it is, and the catch compiles to
/// nothing.
pub(crate) fn answer_each(jobs: Vec<HostJob>, error: HostError) {
    for job in jobs {
        let ticket = job.ticket;
        let answered = catch_unwind(AssertUnwindSafe(move || {
            if !job.is_cancel() {
                job.answer(Err(error));
            }
        }));
        if let Err(payload) = answered {
            drop_payload(payload);
            tracing::error!(
                ?ticket,
                %error,
                "a host request's answer panicked; the answers after it still go"
            );
        }
    }
}

/// The seam for code that is not a view (host-seam note §3.2): a task's,
/// an exit hook's. Clone it freely; it is `Send` and `Sync`.
///
/// A request asked here has no window: a panel shows free-standing, not as
/// a sheet. Such a panel does not bring the app forward: asked while the
/// user is in another app, it may show behind that app with no Dock bounce,
/// and its future waits until the user comes back. Send
/// [`Activate`](kui_types::host::Activate) first to ask for the front (the
/// OS may decline); KUI never takes focus from another app on its own.
#[derive(Clone, Debug)]
pub struct HostHandle {
    seam: Arc<HostSeam>,
}

impl HostHandle {
    /// Ask for `request`; the future gives its answer. Dropping the future
    /// before it is ready cancels the request (a queued one is removed).
    pub fn request<A: Ask>(&self, request: A) -> HostFuture<A::Answer> {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let sink: Box<dyn ReplySink> = Box::new(FutureSink::<A::Answer>(Arc::clone(&slot)));
        let job = HostJob::new(HostRequest::from_ask(request), Some(sink));
        let (ticket, on) = (job.ticket, job.executor());
        let wakes = job.request.ends_while_running();
        self.seam.submit(job);
        HostFuture {
            slot,
            ticket,
            on,
            wakes,
            seam: Some(Arc::clone(&self.seam)),
        }
    }

    /// Ask for `request` when nobody needs the answer: nothing is woken
    /// when it ends, and an error is logged at debug level.
    pub fn send<A: Ask>(&self, request: A) {
        self.seam.submit(HostJob::new(
            HostRequest::from_ask(request),
            Some(Box::new(LogSink)),
        ));
    }

    /// The app's identity: its id, its name and its data folder (F-717),
    /// as its executor carries it: the process's for the system executor
    /// (read once per process), a scratch one for a headless or test
    /// executor ([`AppIdentity::scratch`]). Asks nothing of the executors.
    #[must_use]
    pub fn identity(&self) -> &AppIdentity {
        &self.seam.identity
    }
}

/// Logs a [`HostHandle::send`]'s error.
struct LogSink;

impl ReplySink for LogSink {
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
        if let Err(error) = result {
            tracing::debug!(%error, "a host request sent with no answer failed");
        }
    }
}

/// A [`HostFuture`]'s one answer and its one waker.
struct Slot<T> {
    answer: Option<Result<T, HostError>>,
    waker: Option<Waker>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self {
            answer: None,
            waker: None,
        }
    }
}

/// The sink a [`HostFuture`] answers through: converts the reply on the
/// answering thread, stores it, then wakes the future's waker past the
/// lock. A conversion that panics answers `Lost` as it unwinds, so the
/// future never waits for ever.
struct FutureSink<T>(Arc<Mutex<Slot<T>>>);

impl<T: FromReply> ReplySink for FutureSink<T> {
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
        let mut guard = LostOnUnwind(Some(self.0));
        let answer = result.and_then(T::from_reply);
        if let Some(slot) = guard.0.take() {
            fill(&slot, answer);
        }
    }
}

/// Store `answer` in `slot`, then wake its waker past the lock.
fn fill<T>(slot: &Mutex<Slot<T>>, answer: Result<T, HostError>) {
    let waker = {
        let mut slot = slot.lock();
        slot.answer = Some(answer);
        slot.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// A [`FutureSink`]'s slot while its conversion runs: answered `Lost` if
/// it drops still holding it (the conversion unwound).
struct LostOnUnwind<T>(Option<Arc<Mutex<Slot<T>>>>);

impl<T> Drop for LostOnUnwind<T> {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            fill(&slot, Err(HostError::Lost));
        }
    }
}

/// A [`HostHandle::request`]'s answer, for any executor to await: it uses
/// `std::task` only. Not for a frame path: a view uses `HostCall`.
///
/// Dropping it before it is ready cancels the request: a queued one is
/// removed, unanswered.
#[must_use = "dropping the future cancels the request"]
pub struct HostFuture<T> {
    slot: Arc<Mutex<Slot<T>>>,
    ticket: Ticket,
    on: Executor,
    /// Its cancel wakes the executor (a panel, which a cancel closes).
    wakes: bool,
    /// Where its cancel goes; `None` once it gave its answer.
    seam: Option<Arc<HostSeam>>,
}

impl<T> std::fmt::Debug for HostFuture<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostFuture")
            .field("ticket", &self.ticket)
            .field("done", &self.seam.is_none())
            .finish_non_exhaustive()
    }
}

impl<T> HostFuture<T> {
    /// The request's ticket (logs, tests).
    pub const fn ticket(&self) -> Ticket {
        self.ticket
    }
}

impl<T> Future for HostFuture<T> {
    type Output = Result<T, HostError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        debug_assert!(
            kui_types::FramePath::current().is_none(),
            "a HostFuture was polled on a frame-path thread ({:?}); a view uses HostCall",
            kui_types::FramePath::current(),
        );
        let answer = {
            let mut slot = self.slot.lock();
            match slot.answer.take() {
                Some(answer) => answer,
                None => {
                    if !slot
                        .waker
                        .as_ref()
                        .is_some_and(|waker| waker.will_wake(cx.waker()))
                    {
                        slot.waker = Some(cx.waker().clone());
                    }
                    return Poll::Pending;
                }
            }
        };
        self.seam = None;
        Poll::Ready(answer)
    }
}

impl<T> Drop for HostFuture<T> {
    /// Before its answer: cancel the request, unless the answer has come.
    fn drop(&mut self) {
        let Some(seam) = self.seam.take() else {
            return;
        };
        if self.slot.lock().answer.is_some() {
            return;
        }
        seam.submit(HostJob::new(
            HostRequest::Cancel {
                ticket: self.ticket,
                on: self.on,
                wakes: self.wakes,
            },
            None,
        ));
    }
}

// Both cross threads: a task holds a handle and awaits on any worker.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<HostHandle>();
    shared::<HostSeam>();
    fn sent<T: Send>() {}
    sent::<HostFuture<()>>();
};

#[cfg(any(test, feature = "testing"))]
mod fake {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use kui_types::host::{Executor, HostError, HostJob, HostReply, HostRequest, Ticket};
    use parking_lot::Mutex;

    use crate::app::host_calls::{HostCallCell, JobRoute};
    use crate::app::identity::AppIdentity;
    use crate::app::memory_keychain::MemoryKeychain;
    use crate::app::scripted_panels::ScriptedPanels;

    /// What the fake host saw, in arrival order ([`FakeHost::seen`]).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Seen {
        /// A request, held for the test.
        Request {
            /// Its ticket.
            ticket: Ticket,
            /// The executor it would run on.
            on: Executor,
        },
        /// A request refused at once, answered `error`, as the system host
        /// does: by its own check ([`HostRequest::check`]: a URL that may
        /// not open, a reveal with no file); a panel for a type the
        /// scripted panels refuse (`Invalid`, [`ScriptedPanels::refuse_type`]);
        /// a second panel for a window a held panel shows on (`Busy`).
        Refused {
            /// Its ticket.
            ticket: Ticket,
            /// The check's error, the refused type's, or `Busy`.
            error: HostError,
        },
        /// A cancel of `ticket`: `held` when it found that job held, and
        /// took it out unanswered (as an executor's cancel removes a queued
        /// job); otherwise it did nothing.
        Cancel {
            /// The request it ends.
            ticket: Ticket,
            /// Whether that request was held.
            held: bool,
        },
    }

    /// The headless stand-in for both executors (host-seam note §3.5).
    ///
    /// It records every job a window hands it and holds each request for the
    /// test to answer ([`Self::answer`]), fail ([`Self::fail`]), drop
    /// ([`Self::drop_job`], which answers `Lost`) or take
    /// ([`Self::take`]). A cancel takes the job it names out unanswered. A
    /// cancel whose request had left the window owes no wake, as on the
    /// system host (`JobQueue`), so as a route it reaches the fake with the
    /// window's next request; a panel's cancel owes the wake (`Cancel`'s
    /// `wakes`: its panel may show), as there, and reaches it at once. A
    /// request its own check refuses
    /// ([`HostRequest::check`]) is answered that error at once, as the
    /// system host answers it; so is a panel for a type the scripted panels
    /// refuse ([`ScriptedPanels::refuse_type`]: `Invalid`). A held panel
    /// is the sheet showing on its window: a second panel asked for the
    /// same window while it is held answers `Busy` at once, as the system
    /// host's one sheet per window does (after the check and before the
    /// types, as there), in either mode; a free-standing panel (no window)
    /// is not limited, and a panel the test took out ([`Self::take`]) no
    /// longer counts.
    ///
    /// **Run in order** ([`Self::running`]): it runs each request as it
    /// arrives instead, as an executor runs a batch, keeps it
    /// ([`Self::with_ran`]) and answers it: `Done` for an open URL, a
    /// reveal and an activate (a recording opener), a Keychain request
    /// from its memory keychain ([`Self::keychain`]), and a panel from its
    /// scripted panels ([`Self::panels`]: the next pick, or a Cancel). A request a cancel
    /// removed before it left its window never reaches it, so a test reads
    /// what the OS would have been asked to do.
    ///
    /// As a window's job route ([`JobRoute`]) it takes the window's jobs
    /// from its cell as they are handed off, main and worker alike, and
    /// counts the main executor's wakes ([`Self::main_wakes`]). Its order
    /// ([`Self::seen`]) is start order for each executor; across the two it
    /// is not, as on the system host, where they are separate threads (a
    /// hand-off passes its worker jobs on before it wakes the main
    /// executor).
    #[derive(Debug, Default)]
    pub struct FakeHost {
        inner: Mutex<Inner>,
        /// Runs each request as it arrives ([`Self::running`]).
        runs: AtomicBool,
        /// The main executor's wakes, as a route.
        main_wakes: AtomicU32,
        /// The Keychain the running mode answers from.
        keychain: MemoryKeychain,
        /// The picks the running mode answers panels with.
        panels: ScriptedPanels,
        /// Its identity, made at the first read: a scratch one.
        identity: std::sync::OnceLock<AppIdentity>,
    }

    #[derive(Debug, Default)]
    struct Inner {
        held: Vec<HostJob>,
        seen: Vec<Seen>,
        /// The requests it ran, in order, answered ([`FakeHost::running`]).
        ran: Vec<HostJob>,
    }

    impl FakeHost {
        /// A fake host holding nothing.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// A fake host that runs each request as it arrives, in order, and
        /// answers it `Done` (a recording opener), holding none.
        #[must_use]
        pub fn running() -> Self {
            let host = Self::default();
            host.run_in_order(true);
            host
        }

        /// From now on, run each request as it arrives (`true`, as
        /// [`Self::running`]) or hold it (`false`).
        pub fn run_in_order(&self, on: bool) {
            self.runs.store(on, Ordering::Relaxed);
        }

        /// Run `f` on the requests it ran, in order ([`Self::running`]),
        /// each answered. The fake is locked while `f` runs, so `f` must not
        /// call it.
        pub fn with_ran<R>(&self, f: impl FnOnce(&[HostJob]) -> R) -> R {
            f(&self.inner.lock().ran)
        }

        /// The app's identity as this fake host carries it: a scratch one
        /// ([`AppIdentity::scratch`]), whose data folder no harness run
        /// reads or makes.
        pub fn identity(&self) -> &AppIdentity {
            self.identity.get_or_init(AppIdentity::scratch)
        }

        /// The memory keychain its running mode answers Keychain requests
        /// from: a test seeds items in it, or reads what was stored.
        pub fn keychain(&self) -> &MemoryKeychain {
            &self.keychain
        }

        /// The scripted panels its running mode answers open and save
        /// panels from: a test scripts the next picks, or a Cancel; with
        /// none scripted a panel answers as a Cancel.
        pub fn panels(&self) -> &ScriptedPanels {
            &self.panels
        }

        /// The main executor's wakes it received as a window's route: one
        /// per clean-to-dirty edge of the window's job latch (a cancel whose
        /// request had left the window owes none, but a panel's cancel,
        /// whose panel may show, owes one).
        pub fn main_wakes(&self) -> u32 {
            self.main_wakes.load(Ordering::Relaxed)
        }

        /// Take `jobs` as the executors would, in order: each cancel takes
        /// the job it names out of the held ones, its sink dropped
        /// unanswered; a request its check refuses is answered that error;
        /// every other job is held.
        pub fn receive(&self, jobs: impl IntoIterator<Item = HostJob>) {
            let mut cancelled = Vec::new();
            let mut refused = Vec::new();
            let mut answered = Vec::new();
            {
                let mut inner = self.inner.lock();
                for job in jobs {
                    if let HostRequest::Cancel { ticket, .. } = job.request {
                        let at = inner.held.iter().position(|held| held.ticket == ticket);
                        if let Some(at) = at {
                            let mut held = inner.held.remove(at);
                            held.forget();
                            cancelled.push(held);
                        }
                        inner.seen.push(Seen::Cancel {
                            ticket,
                            held: at.is_some(),
                        });
                        cancelled.push(job);
                    } else if let Err(error) = job.request.check().and_then(|()| {
                        Self::sheet_free(&inner.held, &job)?;
                        self.panels.refuses(&job.request)
                    }) {
                        inner.seen.push(Seen::Refused {
                            ticket: job.ticket,
                            error,
                        });
                        refused.push((job, error));
                    } else {
                        inner.seen.push(Seen::Request {
                            ticket: job.ticket,
                            on: job.executor(),
                        });
                        if self.runs.load(Ordering::Relaxed) {
                            let mut job = job;
                            let reply = match &job.request {
                                HostRequest::Keychain(op) => self.keychain.run(op),
                                HostRequest::OpenPanel(_) | HostRequest::SavePanel(_) => {
                                    self.panels.run(&job.request)
                                }
                                _ => Ok(HostReply::Done),
                            };
                            answered.extend(job.reply.take().map(|sink| (sink, reply)));
                            inner.ran.push(job);
                        } else {
                            inner.held.push(job);
                        }
                    }
                }
            }
            // Past the lock: a request's own drop or answer may run app
            // code, which may call the fake.
            drop(cancelled);
            for (job, error) in refused {
                job.answer(Err(error));
            }
            for (sink, reply) in answered {
                sink.reply(reply);
            }
        }

        /// `Busy` for a panel asked for a window that a held panel already
        /// shows on: the system host's one sheet per window
        /// (`Sheets::show`). The running mode holds no panel (it answers
        /// each as it arrives), so only one held before it began counts.
        fn sheet_free(held: &[HostJob], job: &HostJob) -> Result<(), HostError> {
            let Some(window) = job.window else {
                return Ok(());
            };
            let panel = |job: &HostJob| {
                matches!(
                    job.request,
                    HostRequest::OpenPanel(_) | HostRequest::SavePanel(_)
                )
            };
            if panel(job)
                && held
                    .iter()
                    .any(|held| held.window == Some(window) && panel(held))
            {
                return Err(HostError::Busy);
            }
            Ok(())
        }

        /// The tickets of the requests held, in arrival order.
        #[must_use]
        pub fn tickets(&self) -> Vec<Ticket> {
            self.inner
                .lock()
                .held
                .iter()
                .map(|job| job.ticket)
                .collect()
        }

        /// Run `f` on the requests held, in arrival order. The fake is
        /// locked while `f` runs, so `f` must not call it.
        pub fn with_jobs<R>(&self, f: impl FnOnce(&[HostJob]) -> R) -> R {
            f(&self.inner.lock().held)
        }

        /// Everything it saw so far, in arrival order: each request and
        /// each cancel.
        #[must_use]
        pub fn seen(&self) -> Vec<Seen> {
            self.inner.lock().seen.clone()
        }

        /// Take every held request out, in arrival order: the test then
        /// answers each ([`HostJob::answer`]) or drops it (which answers
        /// `Lost`).
        #[must_use]
        pub fn take(&self) -> Vec<HostJob> {
            std::mem::take(&mut self.inner.lock().held)
        }

        /// Answer held request `ticket` with `reply`. False when no such
        /// request is held.
        pub fn answer(&self, ticket: Ticket, reply: HostReply) -> bool {
            self.settle(ticket, Ok(reply))
        }

        /// Fail held request `ticket` with `error`. False when no such
        /// request is held.
        pub fn fail(&self, ticket: Ticket, error: HostError) -> bool {
            self.settle(ticket, Err(error))
        }

        /// Drop held request `ticket` unanswered, as work that ended with
        /// no answer: it answers `Lost`. False when no such request is
        /// held.
        pub fn drop_job(&self, ticket: Ticket) -> bool {
            let job = self.remove(ticket);
            let found = job.is_some();
            drop(job);
            found
        }

        fn settle(&self, ticket: Ticket, result: Result<HostReply, HostError>) -> bool {
            self.remove(ticket).is_some_and(|job| {
                job.answer(result);
                true
            })
        }

        /// Held request `ticket`, taken out under the lock and answered or
        /// dropped past it.
        fn remove(&self, ticket: Ticket) -> Option<HostJob> {
            let mut inner = self.inner.lock();
            let at = inner.held.iter().position(|job| job.ticket == ticket)?;
            Some(inner.held.remove(at))
        }
    }

    impl JobRoute for FakeHost {
        /// Counted, and the cell's jobs taken at once, as the window hands
        /// them off.
        fn main_jobs(&self, cell: &HostCallCell) {
            self.main_wakes.fetch_add(1, Ordering::Relaxed);
            let mut jobs = Vec::new();
            cell.take_jobs(&mut jobs);
            self.receive(jobs);
        }

        fn worker(&self, job: HostJob) {
            self.receive([job]);
        }
    }

    // A test may answer from another thread, with the fake shared.
    const _: fn() = || {
        fn shared<T: Send + Sync>() {}
        shared::<FakeHost>();
    };

    #[cfg(test)]
    mod tests {
        use std::sync::{Arc, Mutex as StdMutex};

        use kui_types::host::{OpenPanel, OpenUrl, ReplySink, SavePanel};

        use super::*;

        type Log = Arc<StdMutex<Vec<Result<HostReply, HostError>>>>;

        struct Record(Log);

        impl ReplySink for Record {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                // Poison-tolerant: a failed assert holding the log must
                // not turn the held jobs' `Lost` answers into an abort.
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(result);
            }
        }

        fn job(log: &Log) -> HostJob {
            open(log, OpenUrl::web("https://a.example"))
        }

        fn open(log: &Log, url: OpenUrl) -> HostJob {
            HostJob::new(url.into(), Some(Box::new(Record(Arc::clone(log)))))
        }

        fn cancel(job: &HostJob) -> HostJob {
            HostJob::new(job.request.cancel_of(job.ticket), None)
        }

        /// Requests are held until answered, failed or dropped; each
        /// answers its own sink once.
        #[test]
        fn it_holds_requests_until_the_test_settles_them() {
            let log = Log::default();
            let host = FakeHost::new();
            let (a, b, c) = (job(&log), job(&log), job(&log));
            let tickets = [a.ticket, b.ticket, c.ticket];
            host.receive([a, b, c]);
            assert_eq!(host.tickets(), tickets);
            assert!(host.with_jobs(|jobs| jobs.iter().all(|job| job.reply.is_some())));
            assert!(host.answer(tickets[1], HostReply::Done));
            assert!(!host.answer(tickets[1], HostReply::Done), "answered once");
            assert!(host.fail(tickets[0], HostError::NoHandler));
            assert!(host.drop_job(tickets[2]));
            assert!(host.tickets().is_empty());
            assert_eq!(
                *log.lock().unwrap(),
                [
                    Ok(HostReply::Done),
                    Err(HostError::NoHandler),
                    Err(HostError::Lost)
                ]
            );
        }

        /// A URL its check refuses is answered that error at once and not
        /// held: a script or file URL as a web link, a URL with no scheme.
        /// A file URL opened as any URL is held.
        #[test]
        fn a_url_its_check_refuses_is_answered_at_once() {
            let log = Log::default();
            let host = FakeHost::new();
            let script = open(&log, OpenUrl::web("javascript:alert(1)"));
            let file = open(&log, OpenUrl::web("file:///etc/hosts"));
            let bare = open(&log, OpenUrl::any("a.example"));
            let any_file = open(&log, OpenUrl::any("file:///tmp/a.txt"));
            let (refused, held) = ([script.ticket, file.ticket, bare.ticket], any_file.ticket);
            host.receive([script, file, bare, any_file]);
            let web_only = HostError::Invalid("only an http or https URL opens here");
            let no_scheme = HostError::Invalid("the URL has no scheme");
            assert_eq!(
                *log.lock().unwrap(),
                [Err(web_only), Err(web_only), Err(no_scheme)]
            );
            assert_eq!(host.tickets(), [held]);
            assert_eq!(
                host.seen()[..3],
                [
                    Seen::Refused {
                        ticket: refused[0],
                        error: web_only
                    },
                    Seen::Refused {
                        ticket: refused[1],
                        error: web_only
                    },
                    Seen::Refused {
                        ticket: refused[2],
                        error: no_scheme
                    },
                ]
            );
        }

        /// Run in order: each request runs as it arrives, in order, and is
        /// answered `Done`; none is held. A refused one is still refused,
        /// and a cancel of one that ran finds nothing held.
        #[test]
        fn a_running_fake_runs_each_request_in_order() {
            let log = Log::default();
            let host = FakeHost::running();
            let (a, b) = (job(&log), open(&log, OpenUrl::web("https://b.example")));
            let (ta, tb) = (a.ticket, b.ticket);
            let cancel_a = cancel(&a);
            let refused = open(&log, OpenUrl::web("file:///etc/hosts"));
            host.receive([a, refused, b, cancel_a]);
            assert!(host.tickets().is_empty(), "nothing held");
            assert_eq!(
                host.with_ran(|jobs| jobs
                    .iter()
                    .map(|job| (job.ticket, job.reply.is_none()))
                    .collect::<Vec<_>>()),
                [(ta, true), (tb, true)],
                "ran in order, answered"
            );
            assert_eq!(
                *log.lock().unwrap(),
                [
                    Err(HostError::Invalid("only an http or https URL opens here")),
                    Ok(HostReply::Done),
                    Ok(HostReply::Done),
                ],
                "the refusal is answered under the lock's release, before the runs"
            );
            assert_eq!(
                host.seen().last(),
                Some(&Seen::Cancel {
                    ticket: ta,
                    held: false
                })
            );
        }

        /// A cancel takes its job out unanswered; one for a ticket no
        /// longer held does nothing. Both are seen, in order.
        #[test]
        fn a_cancel_takes_its_job_out_unanswered() {
            let log = Log::default();
            let host = FakeHost::new();
            let (a, b) = (job(&log), job(&log));
            let (ta, tb) = (a.ticket, b.ticket);
            let (cancel_a, cancel_b) = (cancel(&a), cancel(&b));
            host.receive([a, cancel_a]);
            host.receive([b]);
            let taken = host.take();
            host.receive([cancel_b]);
            assert_eq!(
                host.seen(),
                [
                    Seen::Request {
                        ticket: ta,
                        on: Executor::Main
                    },
                    Seen::Cancel {
                        ticket: ta,
                        held: true
                    },
                    Seen::Request {
                        ticket: tb,
                        on: Executor::Main
                    },
                    Seen::Cancel {
                        ticket: tb,
                        held: false
                    },
                ]
            );
            assert!(log.lock().unwrap().is_empty(), "a cancel answers nothing");
            assert_eq!(taken.len(), 1);
            drop(taken);
            assert_eq!(
                *log.lock().unwrap(),
                [Err(HostError::Lost)],
                "a taken job dropped by the test answers Lost"
            );
        }

        fn panel(log: &Log, request: impl Into<HostRequest>, window: Option<u64>) -> HostJob {
            let mut job = HostJob::new(request.into(), Some(Box::new(Record(Arc::clone(log)))));
            job.window = window;
            job
        }

        /// A held panel is the sheet up on its window: a second panel for
        /// that window answers `Busy` at once, as the system host's one
        /// sheet per window does, and is not held; another window's panel,
        /// a free-standing one and a URL are not limited. Once the first is
        /// answered (or taken out), the window takes a panel again. The
        /// running mode holds none, so it never answers `Busy` itself.
        #[test]
        fn a_held_panel_makes_its_window_busy() {
            let log = Log::default();
            let host = FakeHost::new();
            let first = panel(&log, OpenPanel::files(), Some(1));
            let second = panel(&log, SavePanel::new(), Some(1));
            let other_window = panel(&log, OpenPanel::files(), Some(2));
            let free = panel(&log, SavePanel::new(), None);
            let url = panel(&log, OpenUrl::web("https://a.example"), Some(1));
            let tickets = [
                first.ticket,
                second.ticket,
                other_window.ticket,
                free.ticket,
                url.ticket,
            ];
            host.receive([first, second, other_window, free, url]);
            assert_eq!(
                host.tickets(),
                [tickets[0], tickets[2], tickets[3], tickets[4]],
                "the second panel on window 1 is not held"
            );
            assert_eq!(
                host.seen()[1],
                Seen::Refused {
                    ticket: tickets[1],
                    error: HostError::Busy
                }
            );
            assert_eq!(*log.lock().unwrap(), [Err(HostError::Busy)]);
            let again = panel(&log, OpenPanel::folders(), Some(2));
            host.receive([again]);
            assert_eq!(
                log.lock().unwrap().last(),
                Some(&Err(HostError::Busy)),
                "window 2 holds one too"
            );
            assert!(host.answer(tickets[0], HostReply::Paths(Vec::new())));
            let after = panel(&log, SavePanel::new(), Some(1));
            let after_ticket = after.ticket;
            host.receive([after]);
            assert!(
                host.tickets().contains(&after_ticket),
                "window 1 is free again"
            );
            let taken = host.take();
            let next = panel(&log, OpenPanel::files(), Some(2));
            let next_ticket = next.ticket;
            host.receive([next]);
            assert_eq!(
                host.tickets(),
                [next_ticket],
                "a taken panel no longer counts"
            );
            drop(taken);
            assert!(host.drop_job(next_ticket));
            log.lock().unwrap().clear();
            host.run_in_order(true);
            host.panels().pick(["/tmp/a"]);
            host.receive([
                panel(&log, OpenPanel::files(), Some(1)),
                panel(&log, OpenPanel::files(), Some(1)),
            ]);
            assert_eq!(
                *log.lock().unwrap(),
                [
                    Ok(HostReply::Paths(vec![std::path::PathBuf::from("/tmp/a")])),
                    Ok(HostReply::Paths(Vec::new())),
                ],
                "running: each answered as it arrives, none Busy"
            );
        }

        /// A panel for a type the scripted panels refuse answers `Invalid`
        /// at once, in either mode, as the system host answers a type it
        /// cannot make; it is not held and uses no scripted pick. Busy is
        /// read first, as on the system host.
        #[test]
        fn a_refused_type_answers_invalid_in_either_mode() {
            let log = Log::default();
            let host = FakeHost::new();
            host.panels().refuse_type("tar.gz");
            host.panels().pick(["/tmp/a"]);
            let refused = panel(
                &log,
                OpenPanel::files().of_types(["csv", ".tar.gz"]),
                Some(1),
            );
            let refused_ticket = refused.ticket;
            host.receive([refused]);
            assert!(host.tickets().is_empty(), "not held");
            assert_eq!(
                host.seen(),
                [Seen::Refused {
                    ticket: refused_ticket,
                    error: HostError::Invalid("a type names no file type")
                }]
            );
            let up = panel(&log, OpenPanel::files(), Some(1));
            host.receive([
                up,
                panel(&log, SavePanel::new().of_types(["tar.gz"]), Some(1)),
            ]);
            host.run_in_order(true);
            host.receive([panel(&log, SavePanel::new().of_types(["tar.gz"]), None)]);
            assert_eq!(
                *log.lock().unwrap(),
                [
                    Err(HostError::Invalid("a type names no file type")),
                    Err(HostError::Busy),
                    Err(HostError::Invalid("a type names no file type")),
                ]
            );
            assert_eq!(host.panels().left(), 1, "no pick used");
        }
    }
}

#[cfg(test)]
mod seam_tests {
    use std::cell::{OnceCell, RefCell};
    use std::rc::Weak;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::task::Wake;

    use kui_frame::counted;
    use kui_types::host::{Activate, DragWindow, OpenUrl, TitleBarAction};

    use super::*;
    use crate::app::host_calls::{HostCallSink, HostCalls};

    /// The bound of a stop or an answer that must come: wall time where
    /// the stop and the channel wait on their own clocks, so a minute,
    /// which a stop of the test process rarely outlasts; counted time
    /// ([`counted`]) where a test polls. Only a failing run waits it out.
    const STOP: Duration = Duration::from_mins(1);

    /// Counts the process executor's wakes.
    #[derive(Default)]
    struct Wakes(AtomicU32);

    impl ImeWake for Wakes {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Wakes {
        fn count(&self) -> u32 {
            self.0.load(Ordering::Relaxed)
        }
    }

    /// A host-call sink that wakes nothing.
    struct Quiet;

    impl HostCallSink for Quiet {
        fn queue(&self, _id: WindowId) {}
    }

    type Log = Rc<RefCell<Vec<String>>>;

    /// A window whose owed calls are logged as they are made.
    struct TestWindow {
        cell: Arc<HostCallCell>,
        log: Log,
    }

    impl MainWindow for TestWindow {
        fn cell(&self) -> &HostCallCell {
            &self.cell
        }

        fn make_calls(&self) {
            if let Some(calls) = self.cell.take_if_queued() {
                self.log
                    .borrow_mut()
                    .push(format!("calls beep={}", calls.beep));
            }
        }
    }

    /// The name a job is logged under.
    fn name(job: &HostJob) -> String {
        match &job.request {
            HostRequest::OpenUrl(open) => format!("open {}", open.url),
            HostRequest::Activate(_) => "activate".to_owned(),
            other => format!("{other:?}"),
        }
    }

    /// An executor with a counting wake whose main jobs are logged and
    /// answered `Done`; its worker answers `Unsupported`. On macOS it first
    /// holds every log line's interest, as its app event route reaches
    /// lines the app event tests capture
    /// ([`crate::ns_string::testing::hold_interest`], F-866).
    fn executor(log: &Log) -> (Rc<ProcessExecutor>, Arc<Wakes>) {
        #[cfg(target_os = "macos")]
        crate::ns_string::testing::hold_interest();
        let wakes = Arc::new(Wakes::default());
        let log = Rc::clone(log);
        let executor = ProcessExecutor::with_wake(
            Arc::clone(&wakes) as Arc<dyn ImeWake>,
            Box::new(move |job: HostJob| {
                log.borrow_mut().push(name(&job));
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(|job: HostJob| {
                job.answer(Err(HostError::Unsupported));
            }),
        );
        (executor, wakes)
    }

    /// A window the executor serves, its cell routed through the seam.
    fn window(executor: &ProcessExecutor, log: &Log) -> Arc<HostCallCell> {
        let cell = Arc::new(
            HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
        );
        executor.add(Rc::new(TestWindow {
            cell: Arc::clone(&cell),
            log: Rc::clone(log),
        }));
        cell
    }

    fn open(url: &str) -> HostJob {
        HostJob::new(OpenUrl::web(url).into(), None)
    }

    fn cancel(job: &HostJob) -> HostJob {
        HostJob::new(job.request.cancel_of(job.ticket), None)
    }

    fn log_of(log: &Log) -> Vec<String> {
        log.borrow().clone()
    }

    /// A window's hand-off wakes the process executor once per
    /// clean-to-dirty edge; its pass makes the window's owed calls, then
    /// runs its jobs in order, each stamped with the window's host id.
    #[test]
    fn a_pass_makes_the_calls_then_runs_the_jobs_in_order() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        cell.write(HostCalls {
            beep: true,
            ..HostCalls::default()
        });
        let mut jobs = vec![open("https://a.example"), open("https://b.example")];
        cell.hand_off(&mut jobs);
        assert!(
            jobs.is_empty() && jobs.capacity() >= 2,
            "drained, capacity kept"
        );
        let mut more = vec![HostJob::new(Activate.into(), None)];
        cell.hand_off(&mut more);
        assert_eq!(wakes.count(), 1, "one wake for the edge");
        assert!(cell.jobs_queued());
        executor.drain();
        assert_eq!(
            log_of(&log),
            [
                "calls beep=true",
                "open https://a.example",
                "open https://b.example",
                "activate"
            ]
        );
        assert!(!cell.jobs_queued());
        executor.drain();
        assert_eq!(log_of(&log).len(), 4, "an empty pass runs nothing");
    }

    /// With `metrics`, each main job the pass runs is timed into the
    /// main-job table (F-760). The table is process-wide and only grows,
    /// so the job holds the main thread 23 ms and the test reads the total
    /// and the longest grow by that much.
    #[cfg(feature = "metrics")]
    #[test]
    fn a_main_job_s_run_is_kept_in_the_job_table() {
        use crate::app::job_times::main_job_times;
        #[cfg(target_os = "macos")]
        crate::ns_string::testing::hold_interest();
        let executor = ProcessExecutor::with_wake(
            Arc::new(Wakes::default()) as Arc<dyn ImeWake>,
            Box::new(|job: HostJob| {
                std::thread::sleep(Duration::from_millis(23));
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(|job: HostJob| {
                job.answer(Err(HostError::Unsupported));
            }),
        );
        let cell = window(&executor, &Log::default());
        let before = main_job_times();
        cell.hand_off(&mut vec![open("https://a.example")]);
        executor.drain();
        let after = main_job_times();
        assert!(after.jobs > before.jobs, "{after:?}");
        assert!(
            after.jobs_total_us >= before.jobs_total_us + 23_000,
            "{after:?}"
        );
        assert!(after.job_max_us >= 23_000, "{after:?}");
    }

    /// The window stamps each job with its host id.
    #[test]
    fn the_hand_off_stamps_the_window() {
        let (cell, _) = HostCallCell::counting(WindowId::next());
        let mut jobs = vec![open("https://a.example")];
        cell.hand_off(&mut jobs);
        let mut taken = Vec::new();
        assert_eq!(cell.take_jobs(&mut taken), 1);
        assert_eq!(taken[0].window, Some(cell.host_id()));
        let (other, _) = HostCallCell::counting(WindowId::next());
        assert_ne!(other.host_id(), cell.host_id(), "one id per window");
    }

    /// A cancel whose request still waits in the window's field (handed
    /// off in an earlier step, before the executor's pass) removes it
    /// there, unanswered, and wakes nothing. (One batch never holds both:
    /// the window's outbox applied the same rule.) A cancel of a request
    /// already taken follows it.
    #[test]
    fn a_cancel_removes_its_request_from_the_field() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let (a, b) = (open("https://a.example"), open("https://b.example"));
        let cancel_a = cancel(&a);
        cell.hand_off(&mut vec![a]);
        cell.hand_off(&mut vec![cancel_a, b]);
        assert_eq!(wakes.count(), 1, "the first request's edge only");
        executor.drain();
        assert_eq!(log_of(&log), ["open https://b.example"], "a never ran");
        log.borrow_mut().clear();
        let c = open("https://c.example");
        let cancel_c = cancel(&c);
        cell.hand_off(&mut vec![c]);
        executor.drain();
        cell.hand_off(&mut vec![cancel_c, open("https://d.example")]);
        executor.drain();
        assert_eq!(log_of(&log).len(), 3);
        assert_eq!(log_of(&log)[0], "open https://c.example");
        assert!(
            log_of(&log)[1].starts_with("Cancel"),
            "it follows its request"
        );
        assert_eq!(log_of(&log)[2], "open https://d.example");
    }

    /// A cancel whose request has already run (or runs now) owes no wake:
    /// no B1b service can end work handed to the OS. It is queued, inert,
    /// without the latch, and leaves with the next pass a request wakes.
    /// Start, let the job run, then start again: the second start's
    /// cancel signals nothing (its request does). A lone cancel (a dropped
    /// call, a dropped future) signals nothing at all.
    #[test]
    fn a_cancel_for_work_already_running_wakes_nothing() {
        let log = Log::default();
        let held = Rc::new(RefCell::new(Vec::new()));
        let wakes = Arc::new(Wakes::default());
        let executor = {
            let (log, held) = (Rc::clone(&log), Rc::clone(&held));
            ProcessExecutor::with_wake(
                Arc::clone(&wakes) as Arc<dyn ImeWake>,
                // The work is handed to the OS and not yet answered.
                Box::new(move |job: HostJob| {
                    log.borrow_mut().push(name(&job));
                    held.borrow_mut().push(job);
                }),
                Box::new(drop),
            )
        };
        let cell = window(&executor, &log);
        let a = open("https://a.example");
        let cancel_a = cancel(&a);
        cell.hand_off(&mut vec![a]);
        executor.drain();
        assert_eq!(wakes.count(), 1);
        let b = open("https://b.example");
        let cancel_b = cancel(&b);
        cell.hand_off(&mut vec![cancel_a]);
        assert_eq!(wakes.count(), 1, "the cancel signalled nothing");
        assert!(!cell.jobs_queued(), "nor set the latch");
        executor.drain();
        assert_eq!(log_of(&log).len(), 1, "a pass skips the inert cancel");
        cell.hand_off(&mut vec![b]);
        assert_eq!(wakes.count(), 2, "the request's wake");
        executor.drain();
        let ran = log_of(&log);
        assert!(ran[1].starts_with("Cancel"), "{ran:?}");
        assert_eq!(ran[2], "open https://b.example");
        cell.hand_off(&mut vec![cancel_b]);
        assert_eq!(wakes.count(), 2, "a lone cancel signals nothing");
        assert!(!cell.jobs_queued());
        let future = executor.handle().request(Activate);
        assert_eq!(wakes.count(), 3);
        executor.drain();
        assert!(
            matches!(
                held.borrow().last().map(|job| &job.request),
                Some(HostRequest::Activate(_))
            ),
            "the activate runs, unanswered"
        );
        assert!(!cell.jobs_queued(), "b's cancel still waits, inert");
        drop(future);
        assert_eq!(
            wakes.count(),
            3,
            "a dropped future's cancel signals nothing"
        );
        assert!(!executor.seam().process.is_queued());
    }

    /// A worker job goes from the hand-off to the worker's queue, waking no
    /// main thread. A cancel for work that has left the queue owes no
    /// wake: it makes no thread and waits, inert, until the stop, which
    /// makes no thread for it either and drops it (this test's sink then
    /// answers `Lost`).
    #[test]
    fn a_worker_job_wakes_no_main_thread() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let (tx, rx) = std::sync::mpsc::channel();
        struct Answer(std::sync::mpsc::Sender<Result<HostReply, HostError>>);
        impl ReplySink for Answer {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                let _ = self.0.send(result);
            }
        }
        let job = HostJob::new(
            HostRequest::Cancel {
                ticket: Ticket::next(),
                on: Executor::Worker,
                wakes: false,
            },
            Some(Box::new(Answer(tx))),
        );
        cell.hand_off(&mut vec![job]);
        assert!(!executor.seam().worker.has_thread(), "no thread made");
        assert_eq!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty),
            "nothing ran it"
        );
        assert_eq!(wakes.count(), 0);
        assert!(!cell.jobs_queued());
        assert!(executor.stop(STOP), "no thread to wait for");
        assert_eq!(
            rx.recv_timeout(STOP),
            Ok(Err(HostError::Lost)),
            "the stop's close answered it"
        );
    }

    /// Where the host has no services, the [`NoServices`] route answers
    /// every handed-off job `Unsupported` at once, main or worker, and
    /// leaves nothing in the window's field.
    #[test]
    fn a_route_with_no_services_answers_every_job_at_once() {
        let (tx, rx) = std::sync::mpsc::channel();
        struct Answer(std::sync::mpsc::Sender<Result<HostReply, HostError>>);
        impl ReplySink for Answer {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                let _ = self.0.send(result);
            }
        }
        let cell = HostCallCell::new(WindowId::next(), Arc::new(Quiet))
            .with_route(Arc::new(NoServices) as Arc<dyn JobRoute>);
        let main = HostJob::new(
            OpenUrl::web("https://a.example").into(),
            Some(Box::new(Answer(tx.clone()))),
        );
        let worker = HostJob::new(
            HostRequest::Cancel {
                ticket: Ticket::next(),
                on: Executor::Worker,
                wakes: false,
            },
            Some(Box::new(Answer(tx))),
        );
        cell.hand_off(&mut vec![main, worker]);
        assert!(!cell.jobs_queued());
        let answers: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            answers,
            [Err(HostError::Unsupported), Err(HostError::Unsupported)]
        );
    }

    /// A counting waker.
    #[derive(Default)]
    struct Woken(AtomicU32);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn poll<T>(future: &mut HostFuture<T>, waker: &Waker) -> Poll<Result<T, HostError>> {
        Pin::new(future).poll(&mut Context::from_waker(waker))
    }

    /// A handle's request runs on the process executor; its future wakes
    /// its one waker with the answer, converted.
    #[test]
    fn a_handle_request_answers_its_future() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let handle = executor.handle();
        let woken = Arc::new(Woken::default());
        let task = Waker::from(Arc::clone(&woken));
        let mut future = handle.request(OpenUrl::web("https://a.example"));
        assert_eq!(wakes.count(), 1);
        assert!(poll(&mut future, &task).is_pending());
        executor.drain();
        assert_eq!(woken.0.load(Ordering::Relaxed), 1, "one wake");
        assert_eq!(poll(&mut future, &task), Poll::Ready(Ok(())));
        drop(future);
        assert!(
            !executor.seam().process.is_queued(),
            "an answered future cancels nothing"
        );
        handle.send(Activate);
        executor.drain();
        assert_eq!(log_of(&log), ["open https://a.example", "activate"]);
    }

    /// A future dropped while its request waits removes the request,
    /// unanswered; one dropped after the work ran sends a cancel the
    /// executor ignores.
    #[test]
    fn a_dropped_future_cancels_its_request() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let handle = executor.handle();
        drop(handle.request(OpenUrl::web("https://a.example")));
        executor.drain();
        assert!(log_of(&log).is_empty(), "removed before it ran");
        assert_eq!(wakes.count(), 1);
        let pending = handle.request(Activate);
        executor.drain();
        assert_eq!(log_of(&log), ["activate"]);
        drop(pending);
        assert!(!executor.seam().process.is_queued(), "answered: no cancel");
    }

    /// A job that runs a nested loop, in which the source's callback runs
    /// again, gets one nested callback per signal: it sets `again` (it
    /// would also wake a worker's owed frame-path request; none here), runs
    /// no job and never signals; the outer pass then runs what the nested
    /// callback was for, after the job, in order. A request queued behind
    /// the running job (the process queue, still being popped) owes no wake
    /// at all: the outer pass reaches it.
    #[test]
    fn a_nested_callback_sets_again_and_never_signals() {
        let log = Log::default();
        let handle: Rc<OnceCell<HostHandle>> = Rc::default();
        let cell: Rc<OnceCell<Arc<HostCallCell>>> = Rc::default();
        let this: Rc<OnceCell<Weak<ProcessExecutor>>> = Rc::default();
        let wakes = Arc::new(Wakes::default());
        let executor = {
            let (log, handle, cell, this) = (
                Rc::clone(&log),
                Rc::clone(&handle),
                Rc::clone(&cell),
                Rc::clone(&this),
            );
            ProcessExecutor::with_wake(
                Arc::clone(&wakes) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    log.borrow_mut().push(name(&job));
                    if matches!(job.request, HostRequest::Activate(_)) {
                        // The nested loop: a window hands off a request
                        // (its edge signals the source, whose callback runs
                        // inside this job, many turns), and a task queues
                        // one behind this job.
                        cell.get()
                            .expect("set")
                            .hand_off(&mut vec![open("https://nested.example")]);
                        handle
                            .get()
                            .expect("set")
                            .send(OpenUrl::web("https://queued.example"));
                        let executor = this.get().and_then(Weak::upgrade).expect("alive");
                        for _ in 0..10 {
                            executor.drain();
                        }
                    }
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let _ = this.set(Rc::downgrade(&executor));
        let _ = handle.set(executor.handle());
        let _ = cell.set(window(&executor, &log));
        executor.handle().send(Activate);
        assert_eq!(wakes.count(), 1);
        executor.drain();
        assert_eq!(
            log_of(&log),
            [
                "activate",
                "open https://queued.example",
                "open https://nested.example"
            ]
        );
        assert_eq!(
            wakes.count(),
            2,
            "the window's edge only: no re-signal, and none for the queued request"
        );
        assert_eq!(
            executor.callbacks.get(),
            11,
            "each nested call returned at once"
        );
        assert!(!executor.draining.get() && !executor.again.get());
    }

    /// A cancel handed off while a job runs reaches a job queued behind
    /// it: jobs leave their queue one at a time, each as it is about to
    /// run.
    #[test]
    fn a_cancel_reaches_the_job_behind_the_running_one() {
        let log = Log::default();
        /// The cancel to hand off while the first job runs, and its cell.
        type Plant = Rc<RefCell<Option<(Arc<HostCallCell>, HostJob)>>>;
        let plant = Plant::default();
        let executor = {
            let (log, plant) = (Rc::clone(&log), Rc::clone(&plant));
            ProcessExecutor::with_wake(
                Arc::new(Wakes::default()) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    log.borrow_mut().push(name(&job));
                    // The UI thread hands off a cancel while this job runs.
                    if let Some((cell, cancel)) = plant.borrow_mut().take() {
                        cell.hand_off(&mut vec![cancel]);
                    }
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let cell = window(&executor, &log);
        let (a, b, c) = (
            open("https://a.example"),
            open("https://b.example"),
            open("https://c.example"),
        );
        *plant.borrow_mut() = Some((Arc::clone(&cell), cancel(&b)));
        cell.hand_off(&mut vec![a, b, c]);
        executor.drain();
        assert_eq!(
            log_of(&log),
            ["open https://a.example", "open https://c.example"],
            "b was removed while a ran"
        );
        assert!(!cell.jobs_queued());
    }

    /// A main job that panics answers `Lost`, and the pass goes on.
    #[test]
    fn a_panicking_main_job_answers_lost_and_the_pass_goes_on() {
        let log = Log::default();
        let executor = {
            let log = Rc::clone(&log);
            ProcessExecutor::with_wake(
                Arc::new(Wakes::default()) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    assert!(
                        !matches!(job.request, HostRequest::Activate(_)),
                        "a planted panic"
                    );
                    log.borrow_mut().push(name(&job));
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let handle = executor.handle();
        let mut boom = handle.request(Activate);
        let mut after = handle.request(OpenUrl::web("https://a.example"));
        executor.drain();
        assert_eq!(
            poll(&mut boom, Waker::noop()),
            Poll::Ready(Err(HostError::Lost))
        );
        assert_eq!(poll(&mut after, Waker::noop()), Poll::Ready(Ok(())));
        assert_eq!(log_of(&log), ["open https://a.example"]);
        assert!(!executor.draining.get());
    }

    /// A panic payload whose own drop panics.
    struct PanicsOnDrop;

    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            panic!("a planted panic in a payload's drop");
        }
    }

    /// F-723: a main job panics with a payload whose drop panics too. The
    /// job answers `Lost`, the second panic stays inside the pass (it must
    /// never unwind into the run loop), and the pass goes on.
    #[test]
    fn a_payload_whose_drop_panics_stays_inside_the_pass() {
        let log = Log::default();
        let executor = {
            let log = Rc::clone(&log);
            ProcessExecutor::with_wake(
                Arc::new(Wakes::default()) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    if matches!(job.request, HostRequest::Activate(_)) {
                        std::panic::panic_any(PanicsOnDrop);
                    }
                    log.borrow_mut().push(name(&job));
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let handle = executor.handle();
        let mut boom = handle.request(Activate);
        let mut after = handle.request(OpenUrl::web("https://a.example"));
        executor.drain();
        assert_eq!(
            poll(&mut boom, Waker::noop()),
            Poll::Ready(Err(HostError::Lost))
        );
        assert_eq!(poll(&mut after, Waker::noop()), Poll::Ready(Ok(())));
        assert_eq!(log_of(&log), ["open https://a.example"]);
        assert!(!executor.draining.get());
    }

    /// A window whose drag and double-click action are logged: the system
    /// takes its drag when `takes` (the button still down), and its close
    /// has begun when `closing`.
    struct TitleWindow {
        cell: Arc<HostCallCell>,
        log: Log,
        takes: bool,
        closing: bool,
    }

    impl MainWindow for TitleWindow {
        fn cell(&self) -> &HostCallCell {
            &self.cell
        }

        fn make_calls(&self) {}

        fn closing(&self) -> bool {
            self.closing
        }

        fn drag_window(&self) -> bool {
            self.log.borrow_mut().push("drag".to_owned());
            self.takes
        }

        fn title_bar_action(&self) {
            self.log.borrow_mut().push("title bar action".to_owned());
        }

        fn send_pointer_lost(&self) {
            self.log.borrow_mut().push("pointer lost".to_owned());
        }
    }

    /// A drag the system takes tells the window the pointer is taken, after
    /// the drag and once; one it refuses (the button already up) tells
    /// nothing, its press ending by its own button-up; the double-click
    /// runs the window's action. Each answers `Done`, and none reaches the
    /// executor's other services.
    #[test]
    fn a_drag_the_system_takes_ends_the_press_and_one_it_refuses_does_not() {
        for takes in [true, false] {
            let log = Log::default();
            let (executor, _) = executor(&log);
            let cell = Arc::new(
                HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                    .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
            );
            executor.add(Rc::new(TitleWindow {
                cell: Arc::clone(&cell),
                log: Rc::clone(&log),
                takes,
                closing: false,
            }));
            let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
            let job = |request: HostRequest| {
                HostJob::new(request, Some(Box::new(Recorded(Arc::clone(&answers)))))
            };
            cell.hand_off(&mut vec![
                job(DragWindow.into()),
                job(TitleBarAction.into()),
            ]);
            executor.drain();
            let told: &[&str] = if takes {
                &["drag", "pointer lost", "title bar action"]
            } else {
                &["drag", "title bar action"]
            };
            assert_eq!(log_of(&log), told, "takes {takes}");
            assert_eq!(
                *answers.lock().unwrap(),
                [Ok(HostReply::Done), Ok(HostReply::Done)]
            );
        }
    }

    /// A drag or a double-click from no window, or from a window whose
    /// close has begun, answers `NoWindow` and touches no window.
    #[test]
    fn a_title_bar_request_needs_its_window() {
        let log = Log::default();
        let (executor, _) = executor(&log);
        let cell = Arc::new(
            HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
        );
        executor.add(Rc::new(TitleWindow {
            cell: Arc::clone(&cell),
            log: Rc::clone(&log),
            takes: true,
            closing: true,
        }));
        let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
        cell.hand_off(&mut vec![HostJob::new(
            DragWindow.into(),
            Some(Box::new(Recorded(Arc::clone(&answers)))),
        )]);
        let handle = executor.handle();
        let mut drag = handle.request(DragWindow);
        let mut action = handle.request(TitleBarAction);
        executor.drain();
        assert_eq!(*answers.lock().unwrap(), [Err(HostError::NoWindow)]);
        assert_eq!(
            poll(&mut drag, Waker::noop()),
            Poll::Ready(Err(HostError::NoWindow))
        );
        assert_eq!(
            poll(&mut action, Waker::noop()),
            Poll::Ready(Err(HostError::NoWindow))
        );
        assert!(log_of(&log).is_empty(), "no window touched, no service run");
    }

    /// A sink that records its answer.
    struct Recorded(Arc<std::sync::Mutex<Vec<Result<HostReply, HostError>>>>);

    impl ReplySink for Recorded {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.0.lock().unwrap().push(result);
        }
    }

    /// A window whose owed calls panic the first time they are made.
    struct PanickyWindow {
        cell: Arc<HostCallCell>,
        armed: Cell<bool>,
    }

    impl MainWindow for PanickyWindow {
        fn cell(&self) -> &HostCallCell {
            &self.cell
        }

        fn make_calls(&self) {
            assert!(!self.armed.replace(false), "a planted panic in the calls");
        }
    }

    /// The calls made before a job panic (a service in
    /// `make_owed_host_calls`): the panic stays inside the pass, the job
    /// it was made for answers `Lost`, the pass goes on to the next, and
    /// the executor is ready for the next pass.
    #[test]
    fn a_panicking_call_before_a_job_answers_lost_and_the_pass_goes_on() {
        let log = Log::default();
        let (executor, _) = executor(&log);
        let cell = Arc::new(
            HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
        );
        executor.add(Rc::new(PanickyWindow {
            cell: Arc::clone(&cell),
            armed: Cell::new(true),
        }));
        let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let job = |url| {
            HostJob::new(
                OpenUrl::web(url).into(),
                Some(Box::new(Recorded(Arc::clone(&answers)))),
            )
        };
        cell.hand_off(&mut vec![
            job("https://a.example"),
            job("https://b.example"),
        ]);
        executor.drain();
        assert_eq!(
            *answers.lock().unwrap(),
            [Err(HostError::Lost), Ok(HostReply::Done)]
        );
        assert_eq!(log_of(&log), ["open https://b.example"]);
        assert!(!executor.draining.get());
        cell.hand_off(&mut vec![job("https://c.example")]);
        executor.drain();
        assert_eq!(log_of(&log).len(), 2, "the next pass runs");
    }

    /// An answer type whose conversion panics.
    struct Boom;

    impl FromReply for Boom {
        fn from_reply(_: HostReply) -> Result<Self, HostError> {
            panic!("a planted conversion panic");
        }
    }

    /// A future whose answer's conversion panics is answered `Lost` as the
    /// conversion unwinds, and woken: it never waits for ever.
    #[test]
    fn a_panicking_conversion_answers_the_future_lost() {
        let slot = Arc::new(Mutex::new(Slot::<Boom>::default()));
        let woken = Arc::new(Woken::default());
        let task = Waker::from(Arc::clone(&woken));
        let mut future = HostFuture {
            slot: Arc::clone(&slot),
            ticket: Ticket::next(),
            on: Executor::Main,
            wakes: false,
            seam: None,
        };
        assert!(poll(&mut future, &task).is_pending());
        let sink: Box<dyn ReplySink> = Box::new(FutureSink::<Boom>(slot));
        let unwound = catch_unwind(AssertUnwindSafe(|| sink.reply(Ok(HostReply::Done))));
        assert!(unwound.is_err(), "the conversion panicked");
        assert_eq!(woken.0.load(Ordering::Relaxed), 1, "woken");
        assert!(matches!(
            poll(&mut future, &task),
            Poll::Ready(Err(HostError::Lost))
        ));
    }

    /// A window added after its UI thread handed off (a pass ran
    /// meanwhile and skipped the window it did not know, leaving the
    /// latch set, so no later hand-off wakes the executor): the add
    /// signals, and the next pass runs its jobs.
    #[test]
    fn a_window_added_after_its_first_hand_off_is_served() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = Arc::new(
            HostCallCell::new(WindowId::next(), Arc::new(Quiet))
                .with_route(Arc::clone(executor.seam()) as Arc<dyn JobRoute>),
        );
        cell.hand_off(&mut vec![open("https://a.example")]);
        assert_eq!(wakes.count(), 1);
        executor.drain();
        assert!(log_of(&log).is_empty(), "an unknown window is skipped");
        cell.hand_off(&mut vec![open("https://b.example")]);
        assert_eq!(wakes.count(), 1, "the latch is still set");
        executor.add(Rc::new(TestWindow {
            cell: Arc::clone(&cell),
            log: Rc::clone(&log),
        }));
        assert_eq!(wakes.count(), 2, "the add signalled");
        executor.drain();
        assert_eq!(
            log_of(&log),
            ["open https://a.example", "open https://b.example"]
        );
        let other = window(&executor, &log);
        assert_eq!(wakes.count(), 2, "a window with nothing waiting: no signal");
        drop(other);
    }

    /// A window removed during a pass (a job's nested loop closed it):
    /// its field closes, its waiting jobs move to the process queue and
    /// run later in the same pass, and a later hand-off from its UI thread
    /// answers `Closed`.
    #[test]
    fn a_window_removed_during_a_pass_runs_its_jobs_and_refuses_more() {
        let log = Log::default();
        let this: Rc<OnceCell<Weak<ProcessExecutor>>> = Rc::default();
        let other: Rc<OnceCell<WindowId>> = Rc::default();
        let executor = {
            let (log, this, other) = (Rc::clone(&log), Rc::clone(&this), Rc::clone(&other));
            ProcessExecutor::with_wake(
                Arc::new(Wakes::default()) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    log.borrow_mut().push(name(&job));
                    if matches!(job.request, HostRequest::Activate(_)) {
                        let executor = this.get().and_then(Weak::upgrade).expect("alive");
                        executor.remove(*other.get().expect("set"));
                        assert!(executor.again.get(), "the pass runs again");
                    }
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let _ = this.set(Rc::downgrade(&executor));
        let first = window(&executor, &log);
        let second = window(&executor, &log);
        let _ = other.set(second.id());
        first.hand_off(&mut vec![HostJob::new(Activate.into(), None)]);
        second.hand_off(&mut vec![open("https://b.example")]);
        executor.drain();
        assert_eq!(log_of(&log), ["activate", "open https://b.example"]);
        let (tx, rx) = std::sync::mpsc::channel();
        struct Answer(std::sync::mpsc::Sender<Result<HostReply, HostError>>);
        impl ReplySink for Answer {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                let _ = self.0.send(result);
            }
        }
        second.hand_off(&mut vec![HostJob::new(
            OpenUrl::web("https://late.example").into(),
            Some(Box::new(Answer(tx))),
        )]);
        assert_eq!(rx.try_recv(), Ok(Err(HostError::Closed)));
        assert!(!second.jobs_queued());
    }

    /// A pass pops at most `PASS_LIMIT` jobs from one queue, then signals
    /// itself once and returns, so the run loop turns before the rest run;
    /// the next pass runs them and owes nothing more.
    #[test]
    fn a_pass_yields_after_its_limit_and_comes_back() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let half = PASS_LIMIT / 2 + 3;
        for _ in 0..2 {
            let mut jobs: Vec<HostJob> = (0..half).map(|_| open("https://a.example")).collect();
            cell.hand_off(&mut jobs);
        }
        assert_eq!(wakes.count(), 1, "the field's edge");
        executor.drain();
        assert_eq!(log_of(&log).len(), PASS_LIMIT);
        assert_eq!(wakes.count(), 2, "the pass signalled itself once");
        assert!(cell.jobs_queued());
        executor.drain();
        assert_eq!(log_of(&log).len(), 2 * half);
        assert_eq!(wakes.count(), 2, "nothing left: no signal");
        assert!(!cell.jobs_queued());
    }

    /// An executor dropped without a stop still closes the seam its
    /// handles hold: a request made after it answers `Closed`.
    #[test]
    fn a_dropped_executor_closes_the_seam() {
        let log = Log::default();
        let (executor, _) = executor(&log);
        let handle = executor.handle();
        let mut queued = handle.request(Activate);
        drop(executor);
        assert_eq!(
            poll(&mut queued, Waker::noop()),
            Poll::Ready(Err(HostError::Lost))
        );
        let mut late = handle.request(OpenUrl::web("https://a.example"));
        assert_eq!(
            poll(&mut late, Waker::noop()),
            Poll::Ready(Err(HostError::Closed))
        );
    }

    /// After the executor stops, every request answers `Closed` at once:
    /// a handle's, main or worker, and a window's hand-off; none waits for
    /// a pass that will not come, and nothing is woken.
    #[test]
    fn a_request_after_stop_answers_closed() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let handle = executor.handle();
        assert!(executor.stop(STOP));
        let mut main = handle.request(OpenUrl::web("https://a.example"));
        assert_eq!(
            poll(&mut main, Waker::noop()),
            Poll::Ready(Err(HostError::Closed))
        );
        let (tx, rx) = std::sync::mpsc::channel();
        struct Answer(std::sync::mpsc::Sender<Result<HostReply, HostError>>);
        impl ReplySink for Answer {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                let _ = self.0.send(result);
            }
        }
        cell.hand_off(&mut vec![
            HostJob::new(
                OpenUrl::web("https://b.example").into(),
                Some(Box::new(Answer(tx.clone()))),
            ),
            HostJob::new(
                HostRequest::Cancel {
                    ticket: Ticket::next(),
                    on: Executor::Worker,
                    wakes: false,
                },
                Some(Box::new(Answer(tx))),
            ),
        ]);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [Err(HostError::Closed), Err(HostError::Closed)]
        );
        assert_eq!(wakes.count(), 0);
        executor.drain();
        assert!(log_of(&log).is_empty(), "nothing ran");
    }

    /// A window removed while it holds jobs: they move to the process
    /// queue and run on the next pass.
    #[test]
    fn a_removed_windows_jobs_run_from_the_process_queue() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        cell.hand_off(&mut vec![open("https://a.example")]);
        executor.remove(cell.id());
        assert_eq!(wakes.count(), 2, "the window's edge, then the queue's");
        executor.drain();
        assert_eq!(log_of(&log), ["open https://a.example"]);
    }

    /// A removed window's inert cancels (for work already running) drop
    /// at the remove: none waits in the process queue for a request that
    /// may never come.
    #[test]
    fn a_removed_windows_inert_cancels_drop_there() {
        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let a = open("https://a.example");
        let cancel_a = cancel(&a);
        cell.hand_off(&mut vec![a]);
        executor.drain();
        cell.hand_off(&mut vec![cancel_a]);
        executor.remove(cell.id());
        assert_eq!(wakes.count(), 1, "the request's edge only");
        let mut left = Vec::new();
        assert_eq!(executor.seam().process.take(&mut left), 0, "{left:?}");
    }

    /// At exit every job still queued answers `Lost`.
    #[test]
    fn stop_answers_lost_to_what_is_queued() {
        let log = Log::default();
        let (executor, _) = executor(&log);
        let cell = window(&executor, &log);
        let handle = executor.handle();
        let mut queued = handle.request(Activate);
        cell.hand_off(&mut vec![open("https://a.example")]);
        assert!(executor.stop(STOP));
        assert_eq!(
            poll(&mut queued, Waker::noop()),
            Poll::Ready(Err(HostError::Lost))
        );
        executor.drain();
        assert!(log_of(&log).is_empty(), "nothing ran");
    }

    /// A sink that panics as it answers: app code (a future's waker).
    struct PanickySink;

    impl ReplySink for PanickySink {
        fn reply(self: Box<Self>, _: Result<HostReply, HostError>) {
            panic!("a planted panic in a reply sink");
        }
    }

    /// A sink that panics with a [`PanicsOnDrop`] payload (F-723's).
    struct PayloadPanics;

    impl ReplySink for PayloadPanics {
        fn reply(self: Box<Self>, _: Result<HostReply, HostError>) {
            std::panic::panic_any(PanicsOnDrop);
        }
    }

    /// F-748: a caught answer's payload drops inside a catch of its own
    /// (`drop_payload`), so a payload whose drop panics still unwinds
    /// nothing out of the batch, and the answers after it go.
    #[test]
    fn a_payload_that_panics_on_drop_stays_inside_the_batch() {
        let answered = Arc::new(std::sync::Mutex::new(Vec::new()));
        answer_each(
            vec![
                HostJob::new(Activate.into(), Some(Box::new(PayloadPanics))),
                HostJob::new(
                    Activate.into(),
                    Some(Box::new(Recorded(Arc::clone(&answered)))),
                ),
            ],
            HostError::Lost,
        );
        assert_eq!(*answered.lock().unwrap(), [Err(HostError::Lost)]);
    }

    /// F-748, the main queues' close at exit, before the exit hook: a
    /// panicking sink among the jobs still queued stops neither the stop
    /// nor the `Lost` answers after it, the process queue's and a
    /// window's.
    #[test]
    fn stop_main_answers_lost_past_a_panicking_sink() {
        let log = Log::default();
        let (executor, _) = executor(&log);
        let cell = window(&executor, &log);
        let answered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = || Some(Box::new(Recorded(Arc::clone(&answered))) as Box<dyn ReplySink>);
        let process = &executor.seam().process;
        assert!(process.push(HostJob::new(Activate.into(), Some(Box::new(PanickySink)))));
        assert!(!process.push(HostJob::new(Activate.into(), recorded())));
        cell.hand_off(&mut vec![HostJob::new(
            OpenUrl::web("https://a.example").into(),
            recorded(),
        )]);
        executor.stop_main();
        assert_eq!(
            *answered.lock().unwrap(),
            [Err(HostError::Lost), Err(HostError::Lost)]
        );
        executor.drain();
        assert!(log_of(&log).is_empty(), "nothing ran");
    }

    /// The real source: a signal runs one pass on this thread's run loop;
    /// with nothing signalled, turns of the run loop run nothing.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_source_runs_a_pass_per_signal_and_nothing_idle() {
        use objc2_core_foundation_03::{CFRunLoop, kCFRunLoopDefaultMode};
        let turn = || {
            // SAFETY: CoreFoundation's constant, set before any code runs.
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, true);
        };
        let log = Log::default();
        let ran = Rc::clone(&log);
        let executor = ProcessExecutor::on_this_thread(
            Box::new(move |job: HostJob| {
                ran.borrow_mut().push(name(&job));
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(drop),
        );
        let handle = executor.handle();
        handle.send(Activate);
        handle.send(Activate);
        turn();
        assert_eq!(log_of(&log), ["activate", "activate"]);
        assert_eq!(executor.callbacks.get(), 1, "coalesced");
        for _ in 0..5 {
            turn();
        }
        assert_eq!(executor.callbacks.get(), 1, "idle: nothing runs");
    }

    /// A job that runs a nested run loop (a modal panel's) on the real
    /// source: a window's request handed off inside it signals once, the
    /// nested turn runs the callback once (it sets `again` and runs no job;
    /// no worker request is owed here), the nested turns after it run
    /// nothing (no signal, so no busy loop), and
    /// the outer pass runs the request after the job.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_nested_run_loop_on_the_real_source_never_spins() {
        use objc2_core_foundation_03::{CFRunLoop, kCFRunLoopDefaultMode};
        let turn = || {
            // SAFETY: CoreFoundation's constant, set before any code runs.
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, true);
        };
        let log = Log::default();
        let cell: Rc<OnceCell<Arc<HostCallCell>>> = Rc::default();
        let executor = {
            let (ran, cell) = (Rc::clone(&log), Rc::clone(&cell));
            ProcessExecutor::on_this_thread(
                Box::new(move |job: HostJob| {
                    ran.borrow_mut().push(name(&job));
                    if matches!(job.request, HostRequest::Activate(_)) {
                        cell.get()
                            .expect("set")
                            .hand_off(&mut vec![open("https://nested.example")]);
                        for _ in 0..10 {
                            turn();
                        }
                        ran.borrow_mut().push("nested loop ended".to_owned());
                    }
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(drop),
            )
        };
        let _ = cell.set(window(&executor, &log));
        executor.handle().send(Activate);
        turn();
        assert_eq!(
            log_of(&log),
            [
                "activate",
                "nested loop ended",
                "open https://nested.example"
            ]
        );
        assert_eq!(
            executor.callbacks.get(),
            2,
            "the outer pass and one nested callback"
        );
        for _ in 0..5 {
            turn();
        }
        assert_eq!(executor.callbacks.get(), 2, "idle again");
    }

    /// A sink that wants its answer while `wanted` holds, and counts the
    /// answers it gets.
    struct Wanting {
        wanted: Arc<std::sync::atomic::AtomicBool>,
        answers: Arc<AtomicU32>,
    }

    impl ReplySink for Wanting {
        fn reply(self: Box<Self>, _result: Result<HostReply, HostError>) {
            self.answers.fetch_add(1, Ordering::Relaxed);
        }

        fn wanted(&self) -> bool {
            self.wanted.load(Ordering::Relaxed)
        }
    }

    /// B2a's ruling (a request lives as long as its state): a pass drops a
    /// job whose requester went after the hand-off, unrun and unanswered,
    /// as it reaches it. A job still wanted runs, and so does one with no
    /// sink, sent for its effect alone.
    #[test]
    fn a_pass_drops_a_job_nobody_wants_unrun() {
        use std::sync::atomic::AtomicBool;

        let log = Log::default();
        let (executor, _) = executor(&log);
        let cell = window(&executor, &log);
        let answers = Arc::new(AtomicU32::new(0));
        let asked = |url: &str, wanted: &Arc<AtomicBool>| {
            HostJob::new(
                OpenUrl::web(url).into(),
                Some(Box::new(Wanting {
                    wanted: Arc::clone(wanted),
                    answers: Arc::clone(&answers),
                })),
            )
        };
        let (kept, gone) = (
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicBool::new(true)),
        );
        cell.hand_off(&mut vec![
            asked("https://a.example", &kept),
            asked("https://b.example", &gone),
            open("https://c.example"),
        ]);
        gone.store(false, Ordering::Relaxed);
        executor.drain();
        assert_eq!(
            log_of(&log),
            ["open https://a.example", "open https://c.example"]
        );
        assert_eq!(
            answers.load(Ordering::Relaxed),
            1,
            "the dropped job answered nothing"
        );
    }

    /// A window's first worker request from its UI thread (a frame-path
    /// thread) makes no thread inside the frame: the hand-off signals the
    /// process executor once, and its pass makes the thread, which runs
    /// the request.
    #[test]
    fn a_frame_path_worker_request_makes_its_thread_on_the_main_pass() {
        use kui_types::FramePath;
        use kui_types::host::ReadSecret;

        let log = Log::default();
        let wakes = Arc::new(Wakes::default());
        let (ran, names) = std::sync::mpsc::channel();
        let ran = std::sync::Mutex::new(ran);
        let executor = ProcessExecutor::with_wake(
            Arc::clone(&wakes) as Arc<dyn ImeWake>,
            Box::new(drop),
            Box::new(move |job: HostJob| {
                let name = std::thread::current().name().map(str::to_owned);
                let _ = ran.lock().unwrap().send(name);
                drop(job);
            }),
        );
        let cell = window(&executor, &log);
        {
            let _frame = FramePath::Ui.enter();
            cell.hand_off(&mut vec![HostJob::new(
                ReadSecret::new("user").into(),
                None,
            )]);
        }
        assert!(
            !executor.seam().worker.has_thread(),
            "none inside the frame"
        );
        assert_eq!(wakes.count(), 1, "one signal for the pass");
        executor.drain();
        assert!(executor.seam().worker.has_thread(), "the pass made it");
        assert_eq!(
            names.recv_timeout(STOP),
            Ok(Some("kui-host-worker".to_owned()))
        );
        assert!(executor.stop(STOP));
    }

    /// A frame-path worker request whose signal a nested loop took gets
    /// its thread from that nested callback (F-749), not when the nested
    /// loop ends (a menu the user keeps open), and the outer pass's next
    /// round finds it made: the latch it set owes no later push a signal,
    /// so no other pass would come for it.
    #[test]
    fn a_nested_callback_makes_the_owed_thread() {
        use kui_types::FramePath;
        use kui_types::host::ReadSecret;

        let handle: Rc<OnceCell<HostHandle>> = Rc::default();
        let this: Rc<OnceCell<Weak<ProcessExecutor>>> = Rc::default();
        // Whether the thread was made once the nested callback returned,
        // read outside the job (a failed assert inside it is caught).
        let nested_made: Rc<Cell<Option<bool>>> = Rc::default();
        let wakes = Arc::new(Wakes::default());
        let (ran, names) = std::sync::mpsc::channel();
        let ran = std::sync::Mutex::new(ran);
        let executor = {
            let (handle, this, nested_made) = (
                Rc::clone(&handle),
                Rc::clone(&this),
                Rc::clone(&nested_made),
            );
            ProcessExecutor::with_wake(
                Arc::clone(&wakes) as Arc<dyn ImeWake>,
                Box::new(move |job: HostJob| {
                    {
                        // A UI thread's first worker request, made while
                        // this job runs its nested loop.
                        let _frame = FramePath::Ui.enter();
                        handle.get().expect("set").send(ReadSecret::new("user"));
                    }
                    let executor = this.get().and_then(Weak::upgrade).expect("alive");
                    executor.drain();
                    nested_made.set(Some(executor.seam().worker.has_thread()));
                    job.answer(Ok(HostReply::Done));
                }),
                Box::new(move |job: HostJob| {
                    let name = std::thread::current().name().map(str::to_owned);
                    let _ = ran.lock().unwrap().send(name);
                    drop(job);
                }),
            )
        };
        let _ = this.set(Rc::downgrade(&executor));
        let _ = handle.set(executor.handle());
        executor.handle().send(Activate);
        assert_eq!(wakes.count(), 1);
        executor.drain();
        assert_eq!(wakes.count(), 2, "the worker request's one signal");
        assert_eq!(
            nested_made.get(),
            Some(true),
            "the nested callback made it, inside the nested loop"
        );
        assert!(executor.seam().worker.has_thread());
        assert_eq!(
            names.recv_timeout(STOP),
            Ok(Some("kui-host-worker".to_owned()))
        );
        assert!(executor.stop(STOP));
    }

    /// Once its request is answered, the worker stays parked: idle passes
    /// neither signal nor wake it.
    #[test]
    fn an_idle_worker_stays_parked_through_idle_passes() {
        use kui_types::host::StoreSecret;

        let keychain = Arc::new(MemoryKeychain::new());
        let serving = Arc::clone(&keychain);
        let wakes = Arc::new(Wakes::default());
        let executor = ProcessExecutor::with_wake(
            Arc::clone(&wakes) as Arc<dyn ImeWake>,
            Box::new(drop),
            Box::new(move |job: HostJob| serving.answer(job)),
        );
        let handle = executor.handle();
        assert_eq!(
            pollster::block_on(handle.request(StoreSecret::new("user", "s3cret"))),
            Ok(())
        );
        // The thread parks twice once the queue is empty: the making's
        // wake leaves a token its first park takes at once (or ends that
        // park, when it came after it), so the second park is the one with
        // nothing to take. Counted ([`counted`]), as a stop of the test
        // process must not fail it.
        let worker = &executor.seam().worker;
        assert!(
            counted::until(STOP, || worker.parks() >= 2),
            "it parks: {}",
            worker.parks()
        );
        let parks = worker.parks();
        assert_eq!(parks, 2, "twice");
        let signals = wakes.count();
        for _ in 0..100 {
            executor.drain();
        }
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(worker.parks(), parks, "never woken");
        assert_eq!(wakes.count(), signals, "no signal");
        assert!(executor.stop(STOP));
    }

    /// Keychain requests through a handle, on the worker's own thread, in
    /// arrival order and each with its typed answer: a read asked right
    /// after a store, before either is awaited, reads the stored secret; a
    /// delete answers whether there was an item; a read then answers
    /// `None`. (The memory keychain stands in for the login keychain.)
    #[test]
    fn keychain_requests_run_in_order_with_their_answers() {
        use kui_types::host::{DeleteSecret, ReadSecret, Secret, StoreSecret};

        let keychain = Arc::new(MemoryKeychain::new());
        let serving = Arc::clone(&keychain);
        let executor = ProcessExecutor::with_wake(
            Arc::new(NoWake),
            Box::new(drop),
            Box::new(move |job: HostJob| serving.answer(job)),
        );
        let handle = executor.handle();
        let stored = handle.request(StoreSecret::new("user", "s3cret"));
        let read = handle.request(ReadSecret::new("user"));
        assert_eq!(pollster::block_on(read), Ok(Some(Secret::from("s3cret"))));
        assert_eq!(pollster::block_on(stored), Ok(()));
        assert_eq!(
            pollster::block_on(handle.request(DeleteSecret::new("user"))),
            Ok(true)
        );
        assert_eq!(
            pollster::block_on(handle.request(ReadSecret::new("user"))),
            Ok(None)
        );
        assert!(keychain.is_empty());
        assert!(executor.stop(STOP));
    }

    /// An executor with no services (off macOS) answers a handle's
    /// requests `Unsupported` as they are asked, makes no worker thread
    /// and wakes nothing.
    #[test]
    fn an_unsupported_executor_answers_every_request_at_once() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let executor = ProcessExecutor::unsupported();
        let handle = executor.handle();
        for mut answer in [
            handle.request(Activate),
            handle.request(OpenUrl::web("https://a.example")),
        ] {
            let polled =
                std::pin::Pin::new(&mut answer).poll(&mut Context::from_waker(Waker::noop()));
            assert_eq!(polled, Poll::Ready(Err(HostError::Unsupported)));
        }
        handle.send(Activate);
        assert!(!executor.seam().process.is_queued(), "nothing queued");
        assert!(!executor.seam().worker.has_thread());
        assert!(executor.stop(Duration::ZERO));
    }

    /// The app event route rides the executor's wake: an event after the
    /// owner is ready signals once, and the executor's pass hands it to
    /// the owner's sink, in order and after the window jobs of the same
    /// pass (host-seam note §3.2); one route for a launch's events (flushed
    /// at `ready`) and a running app's. A pass with none waiting delivers
    /// nothing, and the executor's drop closes the route.
    #[test]
    fn a_pass_delivers_the_app_events_to_the_owner() {
        use crate::app::app_events::AppEvent;

        let log = Log::default();
        let (executor, wakes) = executor(&log);
        let cell = window(&executor, &log);
        let route = executor.app_events().route().clone();
        route.push(AppEvent::OpenUrl("kuiproof://launch".to_owned()));
        assert_eq!(wakes.count(), 0, "held until the owner is ready");
        let into = Rc::clone(&log);
        executor.app_events().ready(Some(Box::new(move |event| {
            into.borrow_mut().push(format!("event {event:?}"));
        })));
        assert_eq!(
            log_of(&log),
            ["event OpenUrl(\"kuiproof://launch\")"],
            "the launch's event at ready"
        );

        route.push(AppEvent::OpenUrl("kuiproof://ping".to_owned()));
        route.push(AppEvent::OpenFiles(vec!["/a.csv".into()]));
        cell.hand_off(&mut vec![open("https://example.com/")]);
        assert_eq!(wakes.count(), 2, "the route's one wake, and the jobs'");
        executor.drain();
        assert_eq!(
            log_of(&log)[1..],
            [
                "open https://example.com/",
                "event OpenUrl(\"kuiproof://ping\")",
                "event OpenFiles([\"/a.csv\"])"
            ]
        );
        executor.drain();
        assert_eq!(log_of(&log).len(), 4, "nothing waits: nothing delivered");

        drop(executor);
        route.push(AppEvent::OpenUrl("kuiproof://late".to_owned()));
        assert_eq!(log_of(&log).len(), 4, "closed with the executor");
        assert_eq!(wakes.count(), 2, "and wakes no one");
    }

    /// The executor carries the identity (F-717, P2 ruling (a)): the
    /// system executor the process's, every other one a scratch identity
    /// of its own, never the process's data folder; a handle reads its
    /// executor's.
    #[test]
    fn each_executor_carries_its_identity() {
        let log = Log::default();
        let (headless, _wakes) = executor(&log);
        let scratch = headless.handle().identity().clone();
        let process = identity();
        assert!(
            scratch.id().starts_with("dev.kui.test."),
            "a headless executor carries the app's own identity: {}",
            scratch.id()
        );
        let dir = scratch.data_dir().expect("a scratch data folder");
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert_ne!(scratch.data_dir(), process.data_dir());
        assert_eq!(headless.handle().identity(), &scratch, "one per executor");
        let other =
            ProcessExecutor::with_wake(Arc::new(Wakes::default()), Box::new(drop), Box::new(drop));
        assert_ne!(other.handle().identity().data_dir(), scratch.data_dir());
        assert!(std::ptr::eq(
            ProcessExecutor::unsupported().handle().identity(),
            process
        ));
        #[cfg(target_os = "macos")]
        {
            assert!(std::ptr::eq(
                ProcessExecutor::system().handle().identity(),
                process
            ));
            let custom = ProcessExecutor::on_this_thread(Box::new(drop), Box::new(drop));
            assert_ne!(custom.handle().identity().data_dir(), process.data_dir());
        }
        let fake = FakeHost::new();
        assert!(std::ptr::eq(fake.identity(), fake.identity()), "made once");
        assert!(fake.identity().id().starts_with("dev.kui.test."));
        assert_ne!(fake.identity().data_dir(), process.data_dir());
    }
}
