//! The window's UI thread (KUI v2 V2, MOD-01).
//!
//! Each window's frame loop runs on a `std::thread` of its own, named
//! `kui-ui-<window id>`, at user-interactive QoS: the class of the main
//! thread, the render threads and the link threads (ADR-047 rule 6). The
//! thread enters the app's tokio runtime for its whole life, so code on it
//! that spawns or reads the ambient runtime (`tokio::spawn`,
//! `Handle::current`) finds it as it did on a worker. The loop itself never
//! awaits (`render_cadence_gate`); it parks on its window's `WakeSlot`.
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
//!   the thread has ended; [`UiThreads::prune`] (each host turn) then drops
//!   it on the main thread, which closes the `NSWindow`.
//! - App exit signals every loop `SHUTDOWN` and joins every UI thread, of
//!   open windows and of windows still closing, within one
//!   [`UI_THREAD_EXIT_TIMEOUT`], before the host's handler drops its own
//!   `Arc`s. A thread still running then is detached.

use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;

use crate::window::WindowId;

use super::wake::{WakeReason, WakeSlot};
use super::window_task::WindowTask;

/// How long app exit waits for every UI thread to end, in all (D4). A
/// thread still running then is detached and the process exits around it.
/// 250 ms is the runtime's own supervised-shutdown bound
/// (`SUPERVISED_SHUTDOWN_TIMEOUT`); a loop ends within one iteration of
/// `SHUTDOWN` (estimate: well under one frame).
pub(crate) const UI_THREAD_EXIT_TIMEOUT: Duration = Duration::from_millis(250);

/// A UI thread to spawn.
pub(crate) struct UiThread {
    /// The thread's name: `kui-ui-<window id>`.
    pub(crate) name: String,
    /// The app's runtime. The thread enters it for its whole life.
    pub(crate) runtime: tokio::runtime::Handle,
}

impl UiThread {
    /// Spawn the thread and run `task`'s frame loop on it. With `metrics`,
    /// the loop's first act records whether the thread got its QoS class
    /// (DLH-j).
    ///
    /// # Errors
    ///
    /// The OS refused to create the thread.
    pub(crate) fn spawn(self, task: WindowTask) -> std::io::Result<UiThreadHandle> {
        let wake = Arc::clone(task.wake());
        self.spawn_with(wake, move |qos_ok| {
            #[cfg(feature = "metrics")]
            task.note_ui_thread_qos(qos_ok);
            #[cfg(not(feature = "metrics"))]
            let _ = qos_ok;
            task.run();
        })
    }

    /// Spawn the thread and run `body` on it, at user-interactive QoS and
    /// inside the runtime. `body` receives whether the QoS class was set.
    /// `wake` is the slot `body`'s loop parks on: the handle signals
    /// `SHUTDOWN` there.
    ///
    /// # Errors
    ///
    /// The OS refused to create the thread.
    pub(crate) fn spawn_with(
        self,
        wake: Arc<WakeSlot>,
        body: impl FnOnce(bool) + Send + 'static,
    ) -> std::io::Result<UiThreadHandle> {
        let Self { name, runtime } = self;
        // Nothing is sent: the thread drops the only sender as it ends, by
        // return or by unwind, so the handle sees a disconnect.
        let (done, finished) = mpsc::sync_channel::<()>(0);
        let join = std::thread::Builder::new().name(name).spawn(move || {
            // Declared first, dropped last: after the body, the window task
            // it consumed and the runtime guard.
            let _done = done;
            // macOS applies the class to the calling thread only, so the
            // thread sets it before anything else runs.
            let qos = kui_frame::qos::set_current_thread_user_interactive();
            if let Err(error) = qos
                && error != kui_frame::qos::QosError::Unsupported
            {
                tracing::warn!(%error, "the window's UI thread keeps its default QoS class");
            }
            let _runtime = runtime.enter();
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
pub(crate) enum UiThreadExit {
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
pub(crate) struct UiThreadHandle {
    wake: Arc<WakeSlot>,
    join: Option<JoinHandle<()>>,
    finished: mpsc::Receiver<()>,
}

impl UiThreadHandle {
    /// Ask the loop to end at the top of its next iteration (`SHUTDOWN`,
    /// which stays set).
    pub(crate) fn request_shutdown(&self) {
        self.wake.signal(WakeReason::SHUTDOWN);
    }

    /// Whether the thread has ended: its body returned or unwound, and the
    /// window task it owned has dropped. Never waits.
    pub(crate) fn has_finished(&self) -> bool {
        // Nothing is ever sent, so only the dropped sender ends `Empty`.
        !matches!(self.finished.try_recv(), Err(mpsc::TryRecvError::Empty))
    }

    /// Wait up to `timeout` for the thread to end, then join it. A thread
    /// still running is detached. It does not signal `SHUTDOWN` first.
    pub(crate) fn join_within(mut self, timeout: Duration) -> UiThreadExit {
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
pub(crate) struct UiThreads {
    threads: FxHashMap<WindowId, UiThreadHandle>,
    closing: Vec<Closing>,
}

impl UiThreads {
    /// Keep `handle` for window `id` until it closes or the app exits.
    pub(crate) fn insert(&mut self, id: WindowId, handle: UiThreadHandle) {
        self.prune();
        let replaced = self.threads.insert(id, handle);
        debug_assert!(replaced.is_none(), "window ids are unique");
    }

    /// The window closed: ask its loop to end and return without waiting.
    /// `keep` (the window's `Arc<Window>`) stays with the handle until the
    /// thread ended, so the window's last `Arc` drops on the caller's
    /// thread, the main thread, in [`Self::prune`] or [`Self::shutdown_all`],
    /// never on the UI thread (D4).
    pub(crate) fn release(&mut self, id: WindowId, keep: impl Send + 'static) {
        self.prune();
        if let Some(handle) = self.threads.remove(&id) {
            handle.request_shutdown();
            self.closing.push(Closing {
                handle,
                _keep: Box::new(keep),
            });
        }
    }

    /// Drop every closed window whose thread has ended, with what the host
    /// kept for it, on the calling thread. Never waits; the host calls it
    /// on each turn of its event loop.
    pub(crate) fn prune(&mut self) {
        self.closing
            .retain(|closing| !closing.handle.has_finished());
    }

    /// App exit: signal every loop `SHUTDOWN`, then join each thread, open
    /// windows' and closing ones', within one shared `timeout`, and drop
    /// what the host kept for a closing window after its join. Returns how
    /// many were detached.
    pub(crate) fn shutdown_all(&mut self, timeout: Duration) -> usize {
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc as std_mpsc;

    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime")
    }

    fn ui_thread(name: &str, runtime: &tokio::runtime::Runtime) -> UiThread {
        UiThread {
            name: name.to_owned(),
            runtime: runtime.handle().clone(),
        }
    }

    /// MOD-01: the loop runs on a thread named for its window, inside the
    /// app's runtime.
    #[test]
    fn a_ui_thread_is_named_and_enters_the_runtime() {
        let runtime = runtime();
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-test", &runtime)
            .spawn_with(WakeSlot::new(), move |_| {
                let name = std::thread::current().name().map(str::to_owned);
                let entered = tokio::runtime::Handle::try_current().is_ok();
                tx.send((name, entered)).expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(
            handle.join_within(Duration::from_secs(2)),
            UiThreadExit::Returned
        );
        assert_eq!(
            rx.recv().expect("reported"),
            (Some("kui-ui-test".to_owned()), true)
        );
    }

    /// ADR-047 rule 6: the UI thread sets user-interactive QoS itself,
    /// before its body runs, and tells the body it did.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_ui_thread_runs_at_user_interactive_qos() {
        let runtime = runtime();
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-qos-test", &runtime)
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

    #[test]
    fn a_panicking_body_joins_as_panicked() {
        let runtime = runtime();
        let handle = ui_thread("kui-ui-panic-test", &runtime)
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
        let runtime = runtime();
        let (release, released) = std_mpsc::channel::<()>();
        let handle = ui_thread("kui-ui-stuck-test", &runtime)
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
        let runtime = runtime();
        let mut threads = UiThreads::default();
        for n in 0..3 {
            let wake = WakeSlot::new();
            let observed = Arc::clone(&wake);
            let handle = ui_thread(&format!("kui-ui-exit-test-{n}"), &runtime)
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

    /// Closing a window never waits on its UI thread, and asks its loop to
    /// end. The handle moves to the closing list.
    #[test]
    fn release_signals_shutdown_without_waiting() {
        let runtime = runtime();
        let wake = WakeSlot::new();
        let (release, released) = std_mpsc::channel::<()>();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-release-test", &runtime)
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
        let runtime = runtime();
        let (release, released) = std_mpsc::channel::<()>();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-prune-test", &runtime)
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

    /// D4: app exit joins a window that is still closing, then drops what
    /// the host kept for it on the host's thread, after the thread ended.
    #[test]
    fn shutdown_all_joins_a_closing_thread_before_its_window_drops() {
        let runtime = runtime();
        let (ended_tx, ended) = std_mpsc::channel();
        let mut threads = UiThreads::default();
        let id = WindowId::next();
        let handle = ui_thread("kui-ui-closing-test", &runtime)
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
}
