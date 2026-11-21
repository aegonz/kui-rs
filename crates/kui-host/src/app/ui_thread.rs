//! The window's frame thread (KUI v2 V2, MOD-01).
//!
//! Each window's frame loop ([`super::window_loop::WindowLoop`]) runs on a
//! `std::thread` of its own, named `kui-ui-<window id>`, at
//! user-interactive QoS: the class of the main thread and the link threads
//! (ADR-047 rule 6). The loop never awaits; it parks on its window's
//! `WakeSlot`.
//!
//! The host keeps one [`UiThreadHandle`] per window in [`UiThreads`].
//! winit's macOS `Window` drop closes the `NSWindow` on the main thread and
//! waits for it (`dispatch_sync` to the main queue), so the last
//! `Arc<Window>` must drop on the main thread: a UI thread that dropped it
//! after the event loop returned would wait forever (D4). Two rules follow.
//! - Closing a window releases its handle without waiting: `SHUTDOWN` is
//!   signalled and the host's dropped event sender disconnects the channel,
//!   so the loop ends on its own. The host hides the window at once and
//!   hands its `Arc<Window>` to [`UiThreads::release`], which keeps it until
//!   the thread has ended. The thread's last act wakes the host
//!   ([`UiThread::on_exit`]), and [`UiThreads::prune`] on that turn drops
//!   the `Arc` on the main thread, which closes the `NSWindow` at once, not
//!   at the next OS event.
//! - App exit signals every loop `SHUTDOWN` and joins every UI thread, of
//!   open windows and of windows still closing, within one
//!   [`UI_THREAD_EXIT_TIMEOUT`], before the host's handler drops its own
//!   `Arc`s. A thread still running then is detached.
//!
//! # Failure and profiling
//!
//! Recovery is fail-close, with no restart (H07). A panic on the UI thread
//! closes its window through the host ([`UiThread::on_death`]): the view's
//! state went down with the loop, and a restarted loop would likely panic
//! again, so the window closes and the app keeps its other windows. A build
//! with `panic = "abort"`, as KUI's own release profile sets, aborts
//! instead, so this holds in unwind builds only.
//!
//! KUI adds no profiler for the frame thread. The thread's name,
//! `kui-ui-<window id>`, lets Instruments and `sample` attribute its time
//! to its window, and under `metrics` a frame's `FrameTimings` stamps
//! separate its stages.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;

use crate::window::WindowId;

use super::wake::{WakeReason, WakeSlot};

/// How long app exit waits for every UI thread to end, in all (D4).
///
/// A thread still running then is detached and the process exits around
/// it. A loop ends within one iteration of `SHUTDOWN` (estimate: well
/// under one frame).
pub const UI_THREAD_EXIT_TIMEOUT: Duration = Duration::from_millis(250);

/// A UI thread to spawn.
pub struct UiThread {
    /// The thread's name: `kui-ui-<window id>`.
    pub name: String,
    /// Called once on the thread as its last act, when
    /// [`UiThreadHandle::has_finished`] already reads `true`: on return, and
    /// on unwind when [`Self::on_death`] is unset. It runs after the window
    /// loop dropped, so it cannot reach the loop. The host's notice wakes its event loop, whose
    /// turn then prunes the closed window ([`UiThreads::prune`]). It may run
    /// during an unwind, so it must not panic.
    pub on_exit: Option<Box<dyn FnOnce() + Send>>,
    /// Called in place of [`Self::on_exit`] when the thread unwinds, once,
    /// at the same point and under the same limits: the window task, with
    /// its event receiver and its render-thread join, has dropped, and the
    /// handle reads the thread as ended. Never called when the body
    /// returns. The host's notice asks the event loop to close the window
    /// (H07 cut 1), and that turn also prunes it. A build with
    /// `panic = "abort"`, as KUI's own release profile sets, aborts instead,
    /// so it runs in unwind builds only.
    pub on_death: Option<Box<dyn FnOnce() + Send>>,
}

/// Calls one of a UI thread's notices once, when it drops: the death notice
/// when the thread unwinds and one is set, the exit notice otherwise.
/// `spawn_with` declares it before the completion signal, so it drops after
/// it.
struct ExitGuard {
    on_exit: Option<Box<dyn FnOnce() + Send>>,
    on_death: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let death = if std::thread::panicking() {
            self.on_death.take()
        } else {
            None
        };
        if let Some(notice) = death.or_else(|| self.on_exit.take()) {
            notice();
        }
    }
}

impl UiThread {
    /// Spawn the thread and run `body` on it, at user-interactive QoS,
    /// marked as a [`FramePath::Ui`](kui_types::FramePath) thread. `body`
    /// receives whether the QoS class
    /// was set.
    /// `wake` is the slot `body`'s loop parks on: the handle signals
    /// `SHUTDOWN` there.
    ///
    /// # Errors
    ///
    /// The OS refused to create the thread.
    pub fn spawn_with(
        self,
        wake: Arc<WakeSlot>,
        body: impl FnOnce(bool) + Send + 'static,
    ) -> std::io::Result<UiThreadHandle> {
        let Self {
            name,
            on_exit,
            on_death,
        } = self;
        // Nothing is sent: the thread drops the only sender as it ends, by
        // return or by unwind, so the handle sees a disconnect.
        let (done, finished) = mpsc::sync_channel::<()>(0);
        let join = std::thread::Builder::new().name(name).spawn(move || {
            // Declared first, so it drops after every other local: the
            // notice fires once the handle reads the thread as ended, so the
            // host turn it wakes prunes, and after an unwind also closes the
            // window.
            let _exit = ExitGuard { on_exit, on_death };
            // Dropped after the body and the window loop it consumed.
            let _done = done;
            // macOS applies the class to the calling thread only, so the
            // thread sets it before anything else runs.
            let qos = kui_frame::qos::set_current_thread_user_interactive();
            if let Err(error) = qos
                && error != kui_frame::qos::QosError::Unsupported
            {
                tracing::warn!(%error, "the window's UI thread keeps its default QoS class");
            }
            // A compile or a font-match scan on this thread is a frame-path
            // one (ADR-047 rule 5).
            kui_types::FramePath::Ui.mark_current_thread();
            body(qos.is_ok());
        })?;
        Ok(UiThreadHandle {
            wake,
            join: Some(join),
            finished,
        })
    }
}

/// How a UI thread ended, for [`UiThreadHandle::join_within`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiThreadExit {
    /// The loop returned.
    Returned,
    /// The loop panicked and the unwind reached the thread's top.
    Panicked,
    /// The thread had not ended within the timeout. It was detached.
    Detached,
}

/// The host's handle on one window's UI thread. Dropping it signals
/// `SHUTDOWN` and detaches the thread.
#[derive(Debug)]
pub struct UiThreadHandle {
    wake: Arc<WakeSlot>,
    join: Option<JoinHandle<()>>,
    finished: mpsc::Receiver<()>,
}

impl UiThreadHandle {
    /// Ask the loop to end at the top of its next iteration (`SHUTDOWN`,
    /// which stays set).
    pub fn request_shutdown(&self) {
        self.wake.signal(WakeReason::SHUTDOWN);
    }

    /// Whether the thread has ended: its body returned or unwound, and the
    /// window task it owned has dropped. Never waits.
    pub fn has_finished(&self) -> bool {
        // Nothing is ever sent, so only the dropped sender ends `Empty`.
        !matches!(self.finished.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    /// Wait up to `timeout` for the thread to end, then join it. A thread
    /// still running is detached. It does not signal `SHUTDOWN` first.
    pub fn join_within(mut self, timeout: Duration) -> UiThreadExit {
        match self.finished.recv_timeout(timeout) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!(
                    ?timeout,
                    "a window's UI thread did not end in time; detached"
                );
                UiThreadExit::Detached
            }
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                match self.join.take().map(JoinHandle::join) {
                    Some(Err(_)) => UiThreadExit::Panicked,
                    Some(Ok(())) | None => UiThreadExit::Returned,
                }
            }
        }
    }
}

impl Drop for UiThreadHandle {
    fn drop(&mut self) {
        // A released window's loop ends at its disconnect or here; a joined
        // one has ended already, and the bit is harmless.
        self.request_shutdown();
    }
}

/// A closed window whose UI thread may still be running, with what the
/// host keeps alive for it until then (its `Arc<Window>`, D4).
struct Closing {
    handle: UiThreadHandle,
    /// Dropped on the host's thread once the thread ended, never read.
    _keep: Box<dyn Send>,
}

impl std::fmt::Debug for Closing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Closing")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

/// Every window's UI thread, owned by the host: open windows by id, closed
/// ones until their thread ended.
#[derive(Debug, Default)]
pub struct UiThreads {
    threads: FxHashMap<WindowId, UiThreadHandle>,
    closing: Vec<Closing>,
}

impl UiThreads {
    /// Keep `handle` for window `id` until it closes or the app exits.
    pub fn insert(&mut self, id: WindowId, handle: UiThreadHandle) {
        self.prune();
        let replaced = self.threads.insert(id, handle);
        debug_assert!(replaced.is_none(), "window ids are unique");
    }

    /// The window closed: ask its loop to end and return without waiting.
    /// `keep` (the window's `Arc<Window>`) stays with the handle until the
    /// thread ended, so the window's last `Arc` drops on the caller's
    /// thread, the main thread, in [`Self::prune`] or [`Self::shutdown_all`],
    /// never on the UI thread (D4).
    pub fn release(&mut self, id: WindowId, keep: impl Send + 'static) {
        self.prune();
        if let Some(handle) = self.threads.remove(&id) {
            handle.request_shutdown();
            self.closing.push(Closing {
                handle,
                _keep: Box::new(keep),
            });
        }
    }

    /// Signal `reason` on every open window's slot. Never waits and takes no
    /// lock (`WakeSlot::signal`). A closed window's loop is ending and is
    /// not signalled. The host signals `EVENT` after it publishes new OS
    /// activity flags, which every loop reads at the top of its next
    /// iteration (DLH-i).
    pub fn signal_all(&self, reason: WakeReason) {
        for handle in self.threads.values() {
            handle.wake.signal(reason);
        }
    }

    /// Drop every closed window whose thread has ended, with what the host
    /// kept for it, on the calling thread. Never waits; the host calls it
    /// on each turn of its event loop.
    pub fn prune(&mut self) {
        self.closing
            .retain(|closing| !closing.handle.has_finished());
    }

    /// App exit: signal every loop `SHUTDOWN`, then join each thread, open
    /// windows' and closing ones', within one shared `timeout`, and drop
    /// what the host kept for a closing window after its join. Returns how
    /// many were detached.
    pub fn shutdown_all(&mut self, timeout: Duration) -> usize {
        for handle in self.threads.values() {
            handle.request_shutdown();
        }
        let deadline = Instant::now() + timeout;
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut detached = 0;
        for (_, handle) in self.threads.drain() {
            detached += usize::from(handle.join_within(left()) == UiThreadExit::Detached);
        }
        for closing in std::mem::take(&mut self.closing) {
            detached += usize::from(closing.handle.join_within(left()) == UiThreadExit::Detached);
            // `closing._keep` drops here, after the join.
        }
        detached
    }
}

/// The calling thread's CPU time (user and system), or `None` where it
/// cannot be read (off macOS): for a frame thread's CPU reports. One
/// system call; no lock, no allocation.
pub fn thread_cpu_time() -> Option<Duration> {
    cpu_clock::read(cpu_clock::THREAD)
}

/// The process's CPU time (user and system, every thread), or `None` where
/// it cannot be read (off macOS); as [`thread_cpu_time`].
pub fn process_cpu_time() -> Option<Duration> {
    cpu_clock::read(cpu_clock::PROCESS)
}

mod cpu_clock {
    use std::time::Duration;

    /// `CLOCK_THREAD_CPUTIME_ID` (`<time.h>`).
    pub(super) const THREAD: u32 = 16;
    /// `CLOCK_PROCESS_CPUTIME_ID` (`<time.h>`).
    pub(super) const PROCESS: u32 = 12;

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: u32) -> u64;
    }

    #[cfg(target_os = "macos")]
    pub(super) fn read(clock: u32) -> Option<Duration> {
        // SAFETY: a plain call on a clock id; it returns 0 on failure.
        let ns = unsafe { clock_gettime_nsec_np(clock) };
        (ns > 0).then(|| Duration::from_nanos(ns))
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) const fn read(_clock: u32) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc as std_mpsc;

    use super::*;

    fn ui_thread(name: &str) -> UiThread {
        UiThread {
            name: name.to_owned(),
            on_exit: None,
            on_death: None,
        }
    }

    /// MOD-01: the loop runs on a thread named for its window.
    #[test]
    fn a_ui_thread_is_named() {
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-test")
            .spawn_with(WakeSlot::new(), move |_| {
                let name = std::thread::current().name().map(str::to_owned);
                tx.send(name).expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Returned
        );
        assert_eq!(rx.recv().expect("reported"), Some("kui-ui-test".to_owned()));
    }

    /// ADR-047 rule 6: the UI thread sets user-interactive QoS itself,
    /// before its body runs, and tells the body it did.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_ui_thread_runs_at_user_interactive_qos() {
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-qos-test")
            .spawn_with(WakeSlot::new(), move |qos_ok| {
                tx.send((qos_ok, kui_frame::qos::current_thread_is_user_interactive()))
                    .expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Returned
        );
        assert_eq!(rx.recv().expect("reported"), (true, true));
    }

    /// ADR-047 rule 5: the window's UI thread is a frame-path thread for its
    /// whole life.
    #[test]
    fn a_ui_thread_is_marked_as_the_ui_frame_path() {
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-mark-test")
            .spawn_with(WakeSlot::new(), move |_| {
                tx.send(kui_types::FramePath::current())
                    .expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Returned
        );
        assert_eq!(rx.recv().expect("reported"), Some(kui_types::FramePath::Ui));
    }

    #[test]
    fn a_panicking_body_joins_as_panicked() {
        let handle = ui_thread("kui-ui-panic-test")
            .spawn_with(WakeSlot::new(), |_| {
                panic!("intentional UI-thread panic for join coverage")
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Panicked
        );
    }

    /// D4: app exit never waits on a UI thread past its bound.
    #[test]
    fn join_within_detaches_a_thread_that_does_not_stop() {
        let (release, released) = std_mpsc::channel::<()>();
        let handle = ui_thread("kui-ui-stuck-test")
            .spawn_with(WakeSlot::new(), move |_| {
                let _ = released.recv();
            })
            .expect("spawn");
        let started = Instant::now();
        assert_eq!(
            handle.join_within(Duration::from_millis(50)),
            UiThreadExit::Detached
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "join_within waited past its bound: {:?}",
            started.elapsed()
        );
        drop(release);
    }

    /// App exit signals every loop `SHUTDOWN`, then joins each thread.
    #[test]
    fn shutdown_all_signals_every_loop_and_joins_it() {
        assert_eq!(
            UI_THREAD_EXIT_TIMEOUT,
            Duration::from_millis(250),
            "D4: app exit waits for the UI threads 250 ms in all"
        );
        let mut threads = UiThreads::default();
        for n in 0..3 {
            let wake = WakeSlot::new();
            let observed = Arc::clone(&wake);
            let handle = ui_thread(&format!("kui-ui-exit-test-{n}"))
                .spawn_with(wake, move |_| {
                    while !observed.take_channels().contains(WakeReason::SHUTDOWN) {
                        observed.wait();
                    }
                })
                .expect("spawn");
            threads.insert(WindowId::next(), handle);
        }
        assert_eq!(
            threads.shutdown_all(Duration::from_secs(2)),
            0,
            "no thread was detached"
        );
        assert!(threads.threads.is_empty());
    }

    /// DLH-i: the host's one call reaches every open window's slot. The
    /// bodies block on a channel of their own, not on their slot, so no loop
    /// takes the bit before the check.
    #[test]
    fn signal_all_reaches_every_window() {
        let mut threads = UiThreads::default();
        let mut gates = Vec::new();
        let mut slots = Vec::new();
        for n in 0..3 {
            let wake = WakeSlot::new();
            let (release, released) = std_mpsc::channel::<()>();
            let handle = ui_thread(&format!("kui-ui-signal-all-test-{n}"))
                .spawn_with(Arc::clone(&wake), move |_| {
                    let _ = released.recv();
                })
                .expect("spawn");
            threads.insert(WindowId::next(), handle);
            gates.push(release);
            slots.push(wake);
        }
        threads.signal_all(WakeReason::EVENT);
        for wake in &slots {
            assert!(
                wake.pending().contains(WakeReason::EVENT),
                "every open window's slot is signalled: {:?}",
                wake.pending()
            );
        }
        drop(gates);
        assert_eq!(
            threads.shutdown_all(Duration::from_secs(2)),
            0,
            "no thread was detached"
        );
    }

    /// Closing a window never waits on its UI thread, and asks its loop to
    /// end. The handle moves to the closing list.
    #[test]
    fn release_signals_shutdown_without_waiting() {
        let wake = WakeSlot::new();
        let (release, released) = std_mpsc::channel::<()>();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-release-test")
            .spawn_with(Arc::clone(&wake), move |_| {
                let _ = released.recv();
            })
            .expect("spawn");
        threads.insert(id, handle);
        let (done, returned) = std_mpsc::channel();
        let host = std::thread::spawn(move || {
            threads.release(id, ());
            let _ = done.send((threads.threads.len(), threads.closing.len()));
        });
        assert_eq!(
            returned.recv_timeout(Duration::from_secs(2)),
            Ok((0, 1)),
            "release returned without waiting for the thread"
        );
        assert!(
            wake.pending().contains(WakeReason::SHUTDOWN),
            "the released loop is asked to end"
        );
        host.join().expect("host thread");
        drop(release);
    }

    /// Stands in for a closing window's `Arc<Window>`: reports the thread
    /// it dropped on and when.
    struct DropProbe(std_mpsc::Sender<(std::thread::ThreadId, Instant)>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            let _ = self.0.send((std::thread::current().id(), Instant::now()));
        }
    }

    /// D4: what the host keeps for a closing window stays while the window's
    /// UI thread runs, and drops in `prune` on the host's thread once that
    /// thread ended. The UI thread never drops the window's last `Arc`.
    #[test]
    fn prune_drops_a_closing_window_on_the_host_once_its_thread_ended() {
        let (release, released) = std_mpsc::channel::<()>();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-prune-test")
            .spawn_with(WakeSlot::new(), move |_| {
                let _ = released.recv();
            })
            .expect("spawn");
        threads.insert(id, handle);
        let (dropped_tx, dropped) = std_mpsc::channel();
        threads.release(id, DropProbe(dropped_tx));
        threads.prune();
        assert!(dropped.try_recv().is_err(), "kept while the thread runs");
        drop(release);
        let end = Instant::now() + Duration::from_secs(2);
        while !threads.closing.is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
            threads.prune();
        }
        assert!(threads.closing.is_empty(), "pruned once the thread ended");
        assert_eq!(
            dropped.try_recv().map(|(thread, _)| thread),
            Ok(std::thread::current().id()),
            "dropped by prune, on the host's thread"
        );
    }

    /// Which of a UI thread's two notices a test installs.
    #[derive(Clone, Copy)]
    enum Notice {
        Exit,
        Death,
    }

    /// Spawn a UI thread whose `notice` reads, as it fires, whether the
    /// handle sees the thread as ended, and run `body` on it once the
    /// handle is stored. Returns that reading and how the thread ended.
    fn finished_at_notice(
        name: &str,
        notice: Notice,
        body: impl FnOnce() + Send + 'static,
    ) -> (bool, UiThreadExit) {
        let stored: Arc<parking_lot::Mutex<Option<UiThreadHandle>>> = Arc::default();
        let (seen_tx, seen) = std_mpsc::channel();
        let (start, started) = std_mpsc::channel::<()>();
        let mut thread = ui_thread(name);
        let reading: Box<dyn FnOnce() + Send> = Box::new({
            let stored = Arc::clone(&stored);
            move || {
                let finished = stored.lock().as_ref().map(UiThreadHandle::has_finished);
                let _ = seen_tx.send(finished);
            }
        });
        match notice {
            Notice::Exit => thread.on_exit = Some(reading),
            Notice::Death => thread.on_death = Some(reading),
        }
        let handle = thread
            .spawn_with(WakeSlot::new(), move |_| {
                // The notice reads the handle, so the body waits until it
                // is stored.
                let _ = started.recv();
                body();
            })
            .expect("spawn");
        *stored.lock() = Some(handle);
        drop(start);
        let finished = seen
            .recv_timeout(Duration::from_secs(2))
            .expect("the notice fired")
            .expect("the notice read the stored handle");
        let handle = stored.lock().take().expect("the stored handle");
        let exit = handle.join_within(Duration::from_secs(2));
        assert_eq!(
            seen.try_recv(),
            Err(std_mpsc::TryRecvError::Disconnected),
            "the notice fired once"
        );
        (finished, exit)
    }

    /// A returning thread's exit notice fires once, when the handle already
    /// reads the thread as ended, so the host turn it wakes prunes the
    /// closed window.
    #[test]
    fn the_exit_notice_fires_after_a_returning_thread_reads_as_ended() {
        assert_eq!(
            finished_at_notice("kui-ui-exit-notice-test", Notice::Exit, || {}),
            (true, UiThreadExit::Returned)
        );
    }

    /// The same on an unwind: the notice fires during the unwind, after
    /// the thread reads as ended, and the join
    /// still reports the panic.
    #[test]
    fn the_exit_notice_fires_after_a_panicking_thread_reads_as_ended() {
        assert_eq!(
            finished_at_notice("kui-ui-exit-notice-panic-test", Notice::Exit, || {
                panic!("intentional UI-thread panic for exit-notice coverage")
            }),
            (true, UiThreadExit::Panicked)
        );
    }

    /// The death notice fires from the exit notice's guard: once the
    /// handle reads the thread as ended, so the
    /// host turn it wakes both closes the window and prunes it.
    #[test]
    fn the_death_notice_fires_after_the_thread_reads_as_ended() {
        assert_eq!(
            finished_at_notice("kui-ui-death-notice-ended-test", Notice::Death, || {
                panic!("intentional UI-thread panic for death-notice coverage")
            }),
            (true, UiThreadExit::Panicked)
        );
    }

    /// Spawn a UI thread with counting exit and death notices, run `body`
    /// on it and join it. Returns how it ended, then how many times the
    /// exit notice and the death notice ran.
    fn notices_after(name: &str, body: impl FnOnce() + Send + 'static) -> (UiThreadExit, u32, u32) {
        let counting = |count: &Arc<AtomicU32>| -> Box<dyn FnOnce() + Send> {
            let count = Arc::clone(count);
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        let exits = Arc::new(AtomicU32::new(0));
        let deaths = Arc::new(AtomicU32::new(0));
        let mut thread = ui_thread(name);
        thread.on_exit = Some(counting(&exits));
        thread.on_death = Some(counting(&deaths));
        let exit = thread
            .spawn_with(WakeSlot::new(), move |_| body())
            .expect("spawn")
            .join_within(Duration::from_secs(2));
        (
            exit,
            exits.load(Ordering::SeqCst),
            deaths.load(Ordering::SeqCst),
        )
    }

    /// H07 cut 1: an unwind on the UI thread runs its death notice once,
    /// in place of its exit notice, and the join still reports the panic.
    #[test]
    fn a_panicking_body_sends_one_death_notice() {
        assert_eq!(
            notices_after("kui-ui-death-test", || {
                panic!("intentional UI-thread panic for death-notice coverage")
            }),
            (UiThreadExit::Panicked, 0, 1)
        );
    }

    /// A body that returns never runs the death notice; its exit notice
    /// runs once.
    #[test]
    fn a_returning_body_sends_no_death_notice() {
        assert_eq!(
            notices_after("kui-ui-no-death-test", || {}),
            (UiThreadExit::Returned, 1, 0)
        );
    }

    /// The death notice runs after what the body owned has dropped: the
    /// host learns of the death only once the window task's state, its
    /// event receiver among it, is gone.
    #[test]
    fn the_death_notice_runs_after_the_body_state_dropped() {
        struct State(Arc<parking_lot::Mutex<Vec<&'static str>>>);

        impl Drop for State {
            fn drop(&mut self) {
                self.0.lock().push("state");
            }
        }

        let log: Arc<parking_lot::Mutex<Vec<&'static str>>> = Arc::default();
        let mut thread = ui_thread("kui-ui-death-order-test");
        thread.on_death = Some(Box::new({
            let log = Arc::clone(&log);
            move || log.lock().push("notice")
        }));
        let state = State(Arc::clone(&log));
        let handle = thread
            .spawn_with(WakeSlot::new(), move |_| {
                let _state = state;
                panic!("intentional UI-thread panic for death-order coverage")
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Panicked
        );
        assert_eq!(*log.lock(), ["state", "notice"]);
    }

    /// The host's turn that the exit notice wakes may run while the UI
    /// thread is still inside the notice; one `prune` then drops the
    /// closed window, with no later turn needed.
    #[test]
    fn one_prune_on_the_exit_notice_drops_the_closing_window() {
        let (release, released) = std_mpsc::channel::<()>();
        let (notice_tx, notice) = std_mpsc::channel();
        let (resume, resumed) = std_mpsc::channel::<()>();
        let mut thread = ui_thread("kui-ui-notice-prune-test");
        thread.on_exit = Some(Box::new(move || {
            let _ = notice_tx.send(());
            // Stays inside the notice until the host's prune ran.
            let _ = resumed.recv();
        }));
        let handle = thread
            .spawn_with(WakeSlot::new(), move |_| {
                let _ = released.recv();
            })
            .expect("spawn");
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        threads.insert(id, handle);
        let (dropped_tx, dropped) = std_mpsc::channel();
        threads.release(id, DropProbe(dropped_tx));
        drop(release);
        notice
            .recv_timeout(Duration::from_secs(2))
            .expect("the exit notice fired");
        threads.prune();
        let pruned = threads.closing.is_empty();
        drop(resume);
        assert!(
            pruned,
            "the prune on the notice's wake found the thread ended"
        );
        assert_eq!(
            dropped.try_recv().map(|(thread, _)| thread),
            Ok(std::thread::current().id()),
            "the window dropped in that prune, on the host's thread"
        );
    }

    /// D4: app exit joins a window that is still closing, then drops what
    /// the host kept for it on the host's thread, after the thread ended.
    #[test]
    fn shutdown_all_joins_a_closing_thread_before_its_window_drops() {
        let (ended_tx, ended) = std_mpsc::channel();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-closing-test")
            .spawn_with(WakeSlot::new(), move |_| {
                // Still tearing down when the app exits.
                std::thread::sleep(Duration::from_millis(50));
                let _ = ended_tx.send(Instant::now());
            })
            .expect("spawn");
        threads.insert(id, handle);
        let (dropped_tx, dropped) = std_mpsc::channel();
        threads.release(id, DropProbe(dropped_tx));
        assert_eq!(
            threads.shutdown_all(Duration::from_secs(2)),
            0,
            "the closing thread was joined, not detached"
        );
        assert!(threads.closing.is_empty());
        let ended = ended
            .try_recv()
            .expect("the body ended before shutdown_all returned");
        let (thread, at) = dropped.try_recv().expect("shutdown_all dropped the keep");
        assert_eq!(thread, std::thread::current().id(), "on the host's thread");
        assert!(at >= ended, "after the thread ended");
    }

    /// The thread's and the process's CPU time read on macOS: the thread's
    /// grows with its own work only, the process's with another thread's
    /// too. Each thread spins until its own CPU time grew 5 ms, not for a
    /// wall time: a loaded machine stretches the wall time a spin takes,
    /// not its CPU time. A thread clock that read the process's time, or
    /// the wall's, would put the other thread's spin, or the waits, in the
    /// first thread's time, and fail the process bound when the test runs
    /// alone (`--exact`); beside other tests, their CPU time in the
    /// process's figure can cover the gap, as it could before.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_cpu_times_grow_with_the_threads_work() {
        const SPIN: Duration = Duration::from_millis(5);
        /// Spin until this thread's CPU time grew `SPIN`, or 10 s passed.
        fn spin() -> Duration {
            let from = thread_cpu_time().expect("a CPU time");
            let give_up = Instant::now() + Duration::from_secs(10);
            loop {
                let grown = thread_cpu_time().expect("a CPU time") - from;
                if grown >= SPIN || Instant::now() >= give_up {
                    return grown;
                }
                std::hint::spin_loop();
            }
        }
        let (thread, process) = (thread_cpu_time(), process_cpu_time());
        let own = spin();
        let other = std::thread::spawn(spin).join().expect("the spinner");
        assert!(own >= SPIN && other >= SPIN, "{own:?}, {other:?}");
        let spent = |before: Option<Duration>, after: Option<Duration>| {
            after.expect("a CPU time") - before.expect("a CPU time")
        };
        let thread = spent(thread, thread_cpu_time());
        let process = spent(process, process_cpu_time());
        assert!(thread >= own, "{thread:?} against {own:?}");
        assert!(
            process + Duration::from_millis(1) >= thread + other,
            "the other thread's work counts: {process:?} against {thread:?} and {other:?}"
        );
    }
}
