//! The app scope and the run's exit (host-seam note §3.3, B2a).
//!
//! [`crate::run_scoped`] builds the app's scope, a value of the app's own
//! type `S`, on the main thread before the first window, gives each
//! window's setup an `Arc<S>`, and hands the scope to the app's exit hook
//! once the window has closed, on every quit route KUI sees.
//!
//! - **[`LaunchCx`]** is what the scope closure works with: the host
//!   handle, for requests that belong to no window (store it in the scope
//!   to ask from a task later), and the app's identity, whose data folder
//!   is where the app's kui-persist stores belong.
//! - **[`ExitCx`]** is the exit hook's: why the run ends ([`ExitReason`]),
//!   whether every window's close handlers finished first
//!   ([`ExitCx::closed_cleanly`]), and a bounded wait for one worker
//!   request ([`ExitCx::wait`]), such as storing a refreshed token in the
//!   Keychain.
//! - **The stores' exit flush** (kui-app's `session` feature): after the
//!   hook, whether it returned or panicked, KUI saves every kui-persist
//!   store in the process and makes it durable, within
//!   `PERSIST_FLUSH_BOUND` (500 ms), taking no store's lock. A hook needs
//!   no flush of its own: a change it makes to a store is saved then.
//!
//! **What the scope holds:** data and handles that are `Send + Sync` (the
//! host handle, a store, a tokio runtime's `Handle`), never app logic,
//! which runs in the owner window's handlers, and never the tokio
//! `Runtime` itself: the app's `main` owns that and shuts it down with a
//! bound after the run returns (a runtime that drops on one of its own
//! threads panics, and the hook gets only an `Arc`).
//!
//! **What the exit hook cannot cover:** `SIGKILL`, a force quit, a crash,
//! a UI-thread panic in a `panic = "abort"` build (KUI's release profile),
//! a main-thread panic inside the event loop's handlers (the window's root
//! included, which runs as the window opens), and AppKit's `terminate:`
//! called from inside one of those handlers (hop to the main queue first)
//! end the process, or unwind out of the run, without the hook. `SIGHUP` (the terminal closed)
//! and `SIGQUIT` keep their default actions. A child process forked
//! without `exec` keeps the do-nothing `SIGINT` and `SIGTERM` handler and
//! no watch: the two do nothing to it.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use kui_host::app::host_seam::{HostFuture, HostHandle};
use kui_host::app::identity::AppIdentity;
use kui_types::host::HostError;

use crate::session::LastLaunch;

/// What the app scope's closure works with, on the main thread before the
/// first window ([`crate::run_scoped`]).
pub struct LaunchCx<'a> {
    host: &'a HostHandle,
    last_launch: LastLaunch,
}

impl<'a> LaunchCx<'a> {
    pub(crate) const fn new(host: &'a HostHandle) -> Self {
        Self {
            host,
            last_launch: LastLaunch::Off,
        }
    }

    /// How the run's session found the last launch's restore.
    pub(crate) const fn with_last_launch(mut self, last_launch: LastLaunch) -> Self {
        self.last_launch = last_launch;
        self
    }

    /// How the last launch's restore of the window's session ended, as
    /// this run read it before the scope: [`LastLaunch::DiedRestoring`]
    /// when it died while restoring (this launch opens at the defaults,
    /// and the session it left is set aside), [`LastLaunch::Off`] when the
    /// run has no session ([`crate::WindowOptions::session`]).
    #[must_use]
    pub const fn last_launch(&self) -> LastLaunch {
        self.last_launch
    }

    /// The host handle, for requests that belong to no window: clone it
    /// into the scope to ask from a task. A request asked here queues: a
    /// worker request runs at once, a main-thread one once the event loop
    /// runs.
    #[must_use]
    pub const fn host(&self) -> &HostHandle {
        self.host
    }

    /// The app's identity: its id, its name, and its data folder, as the
    /// run's executor carries it ([`HostHandle::identity`]).
    ///
    /// The id is the bundle's, or `dev.kui.<binary>`; the data folder
    /// ([`AppIdentity::data_dir`]) is where the app's kui-persist stores
    /// belong. Open them here, in the scope, or later: the run gives the
    /// stores' save thread its scheduling class just before the scope
    /// runs, and a store opened before the run leaves the thread at its
    /// default class. A headless run's is a scratch identity
    /// ([`AppIdentity::scratch`]), whose folder is under the temporary
    /// folder.
    #[must_use]
    pub fn identity(&self) -> &'a AppIdentity {
        self.host.identity()
    }
}

impl std::fmt::Debug for LaunchCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchCx").finish_non_exhaustive()
    }
}

/// Why the run ends ([`ExitCx::reason`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// The window's close button, or a close without asking (AppleScript,
    /// accessibility).
    WindowClosed,
    /// The user asked to quit: the menu's Quit (⌘Q), the Dock's Quit, the
    /// app switcher's ⌘Q.
    Quit,
    /// A logout, a restart or a shutdown. The OS waits for the exit, but
    /// not for ever: a hook may save less.
    System,
    /// `SIGINT` (Ctrl-C in a terminal) or `SIGTERM` (`kill`). A second
    /// one, of either kind, ends the process at once, and so does a first
    /// `SIGINT` once the hook's phase has begun, so a hung hook still dies;
    /// a first `SIGTERM` then is absorbed (a supervisor's grace period).
    ///
    /// The run then returns `Ok`, and the process exits 0 unless `main`
    /// says otherwise: by the shell's convention a program that cleans up
    /// after a signal exits by it, or with 128 plus its number (130 for
    /// `SIGINT`, 143 for `SIGTERM`).
    Signal,
    /// The window's UI thread panicked (only in a build that unwinds:
    /// KUI's release profile aborts on a panic). Its close handlers did
    /// not all run: a handler that panics ends the thread, and the ones
    /// after it and the last hand-off do not run.
    Died,
    /// Code outside KUI called AppKit's `terminate:`: the process ends as
    /// the hook returns, and a panic in the hook is logged, not unwound.
    /// (A loop that code outside KUI stopped with `stop:` reads the same,
    /// though the process goes on.)
    Terminated,
    /// The window could not be opened (`run_scoped` returns the error).
    NotOpened,
}

/// What the app's exit hook works with, on the main thread, once
/// ([`crate::run_scoped`]).
///
/// By the time it runs the window's UI thread has ended, or the main
/// thread stopped waiting for it ([`Self::closed_cleanly`]); every main-
/// thread request still queued has answered `Lost`, and a new one answers
/// `Closed` (the main thread is the one exiting). The host worker still
/// runs: a hook may ask it for work and wait ([`Self::wait`]). After the
/// hook, kui-persist's stores are flushed (with kui-app's `session`
/// feature, within 500 ms); then the worker serves what it has queued,
/// within what is left of the exit's budget (and at least 100 ms when it
/// still has work), and stops.
pub struct ExitCx<'a> {
    reason: ExitReason,
    host: &'a HostHandle,
    clean: bool,
}

impl<'a> ExitCx<'a> {
    pub(crate) const fn new(reason: ExitReason, host: &'a HostHandle, clean: bool) -> Self {
        Self {
            reason,
            host,
            clean,
        }
    }

    /// Why the run ends.
    #[must_use]
    pub const fn reason(&self) -> ExitReason {
        self.reason
    }

    /// The host handle: worker requests still run, main-thread ones answer
    /// `Closed`. Only a request the hook waits for ([`Self::wait`]) is sure
    /// to finish. One it sends for its effect (`HostHandle::send`) is
    /// served after the hook, with what the worker has queued, within what
    /// is left of the exit's budget
    /// ([`UI_THREAD_EXIT_TIMEOUT`](kui_host::app::ui_thread::UI_THREAD_EXIT_TIMEOUT)
    /// from the close; the hook's own time is not counted, and the drain
    /// gets at least 100 ms); one not started by then answers `Lost`.
    #[must_use]
    pub const fn host(&self) -> &HostHandle {
        self.host
    }

    /// Whether every window's close handlers (`SetupCx::on_close`) had
    /// finished before this hook ran. When not, its UI thread was detached
    /// at the exit bound (or died), and a handler may still be running: save
    /// the last snapshot the handlers completed, never one a handler may
    /// be writing.
    #[must_use]
    pub const fn closed_cleanly(&self) -> bool {
        self.clean
    }

    /// Wait on this thread for `request`'s answer, for at most `within`:
    /// `None` if it had not come by then (the request is cancelled as its
    /// future drops). For worker requests (a Keychain store); a main-thread
    /// request answers `Closed` at once, since this thread is the one
    /// waiting.
    ///
    /// It polls the future with no runtime, parking this thread between
    /// polls, so it takes a [`HostFuture`] only: a tokio future needs
    /// tokio's reactor or timer, which would panic here.
    pub fn wait<T>(
        &mut self,
        request: HostFuture<T>,
        within: Duration,
    ) -> Option<Result<T, HostError>> {
        wait_on(request, within)
    }
}

impl std::fmt::Debug for ExitCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExitCx")
            .field("reason", &self.reason)
            .field("closed_cleanly", &self.clean)
            .finish_non_exhaustive()
    }
}

/// Wakes the thread that waits ([`wait_on`]).
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Poll `future` on this thread until it is ready or `within` has passed,
/// parking in between; its waker unparks this thread.
fn wait_on<F: Future>(future: F, within: Duration) -> Option<F::Output> {
    let deadline = Instant::now().checked_add(within);
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(answer) = future.as_mut().poll(&mut cx) {
            return Some(answer);
        }
        match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return None;
                }
                thread::park_timeout(left);
            }
            None => thread::park(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use kui_host::app::host_seam::ProcessExecutor;
    use kui_host::app::ime_slot::ImeWake;
    use kui_types::host::{Activate, HostError, HostJob, HostReply, OpenUrl};

    use super::*;

    /// Counts the process executor's wakes.
    #[derive(Default)]
    struct Wakes(AtomicU32);

    impl ImeWake for Wakes {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// An answer another thread gives after a delay, waking the waiter the
    /// way a host future's sink does, with no worker service in the test.
    #[derive(Default)]
    struct Later {
        answer: Option<u32>,
        waker: Option<Waker>,
    }

    struct LaterFuture(Arc<Mutex<Later>>);

    impl Future for LaterFuture {
        type Output = u32;

        fn poll(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
            let mut later = self.0.lock().unwrap();
            match later.answer {
                Some(answer) => Poll::Ready(answer),
                None => {
                    later.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        }
    }

    /// A future another thread answers `7` after `delay`.
    fn answered_after(delay: Duration) -> LaterFuture {
        let later = Arc::new(Mutex::new(Later::default()));
        let giver = Arc::clone(&later);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let waker = {
                let mut later = giver.lock().unwrap();
                later.answer = Some(7);
                later.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });
        LaterFuture(later)
    }

    /// A bound only a wait that is never woken reaches.
    const NO_HURRY: Duration = Duration::from_mins(2);

    /// The wait parks until the answer's waker unparks it: it returns the
    /// answer well before its bound (in counted time, which a stopped or
    /// loaded machine does not run out: [`crate::test_time`]).
    #[test]
    fn a_wait_gets_an_answer_another_thread_gives() {
        let (answer, took) = crate::test_time::counted(|| {
            wait_on(answered_after(Duration::from_millis(20)), NO_HURRY)
        });
        assert_eq!(answer, Some(7));
        assert!(
            took < NO_HURRY / 2,
            "woken by the answer, not by the bound: {took:?} counted"
        );
    }

    /// An answer that does not come within the bound (the test gives it
    /// only after the wait): `None` once the bound has passed, and not far
    /// past it.
    #[test]
    fn a_wait_past_its_bound_gives_none() {
        let later = Arc::new(Mutex::new(Later::default()));
        let started = Instant::now();
        let (answer, counted) = crate::test_time::counted(|| {
            wait_on(LaterFuture(Arc::clone(&later)), Duration::from_millis(30))
        });
        assert_eq!(answer, None);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(30), "{took:?}");
        assert!(counted < Duration::from_secs(5), "{counted:?} counted");
        later.lock().unwrap().answer = Some(7);
    }

    /// At exit the main side has stopped: a main-thread request answers
    /// `Closed` at once and never runs, so the hook's wait does not hold
    /// the main thread for its bound.
    #[test]
    fn a_main_request_at_exit_answers_closed_at_once() {
        let ran = Rc::new(std::cell::Cell::new(0_u32));
        let counted = Rc::clone(&ran);
        let executor: Rc<ProcessExecutor> = ProcessExecutor::with_wake(
            Arc::new(Wakes::default()),
            Box::new(move |job: HostJob| {
                counted.set(counted.get() + 1);
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(|job: HostJob| {
                job.answer(Ok(HostReply::Done));
            }),
        );
        executor.stop_main();
        let handle = executor.handle();
        let mut cx = ExitCx::new(ExitReason::Signal, &handle, false);
        assert_eq!(
            (cx.reason(), cx.closed_cleanly()),
            (ExitReason::Signal, false)
        );
        let ((open, activate), took) = crate::test_time::counted(|| {
            let open = handle.request(OpenUrl::web("https://a.example"));
            let open = cx.wait(open, NO_HURRY);
            (open, cx.wait(handle.request(Activate), NO_HURRY))
        });
        assert_eq!(open, Some(Err(HostError::Closed)));
        assert_eq!(activate, Some(Err(HostError::Closed)));
        assert!(
            took < NO_HURRY / 2,
            "answered at once, not at the bound: {took:?} counted"
        );
        executor.drain();
        assert_eq!(ran.get(), 0, "nothing ran on the main side");
        assert!(executor.stop_worker(NO_HURRY));
    }

    /// The launch scope's identity is its handle's: a headless executor's
    /// scratch one, never the process's.
    #[test]
    fn the_launch_scope_carries_the_handle_s_identity() {
        let executor: Rc<ProcessExecutor> = ProcessExecutor::with_wake(
            Arc::new(Wakes::default()),
            Box::new(|job: HostJob| {
                job.answer(Ok(HostReply::Done));
            }),
            Box::new(|job: HostJob| {
                job.answer(Ok(HostReply::Done));
            }),
        );
        let handle = executor.handle();
        let cx = LaunchCx::new(&handle);
        assert!(std::ptr::eq(cx.identity(), handle.identity()));
        assert!(cx.identity().id().starts_with("dev.kui.test."));
        assert_ne!(
            cx.identity(),
            kui_host::app::identity::identity(),
            "the process's identity"
        );
        executor.stop_main();
        executor.drain();
        assert!(executor.stop_worker(NO_HURRY));
    }
}
