//! The window's frame thread (KUI v2 V2, MOD-01).
//!
//! Each window's frame loop ([`super::window_loop::WindowLoop`]) runs on a
//! `std::thread` of its own, named `kui-ui-<window id>`, at
//! user-interactive QoS: the class of the main thread and the link threads
//! (ADR-047 rule 6). The loop never awaits; it parks on its window's
//! `WakeSlot`.
//!
//! Layout runs on this thread, so its stack is [`UI_THREAD_STACK`], 8 MB:
//! enough for kui-core's nesting cap in a dev build, where Rust's default
//! 2 MB for a spawned thread is not (F-169).
//!
//! winit's macOS `Window` drop closes the `NSWindow` on the main thread and
//! waits for it (`dispatch_sync` to the main queue), so the last
//! `Arc<Window>` must drop on the main thread: a UI thread that dropped it
//! after the event loop returned would wait forever (D4). The host keeps
//! its `Arc<Window>` until the thread has ended. The thread's last act
//! wakes the host ([`UiThread::on_exit`]) once the handle reads the thread
//! as ended, so the join on that turn ([`UiThreadHandle::join_within`])
//! waits only for the notice to return. At app exit the runner that owns
//! the windows signals every loop `SHUTDOWN` and joins each UI thread
//! within [`UI_THREAD_EXIT_TIMEOUT`], detaching one still running then;
//! this crate keeps no set of threads for it.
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
use std::time::Duration;

use super::wake::{WakeReason, WakeSlot};

/// The UI thread's stack size: 8 MB, what macOS gives its main thread.
///
/// Layout's nested runs take this thread's stack, about 0.7 KB a level in
/// a release build and 2.4 KB in a dev build, so kui-core's cap of 1,024
/// levels takes up to about 2.5 MB: more than Rust's default 2 MB for a
/// spawned thread (F-169). It is address space: the OS backs only the
/// pages the thread touches.
pub const UI_THREAD_STACK: usize = 8 << 20;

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
    /// Called once on the thread as its last act, when the handle already
    /// reads the thread as ended: on return, and on unwind when
    /// [`Self::on_death`] is unset. It runs after the window loop dropped,
    /// so it cannot reach the loop. The host's notice wakes its event loop,
    /// whose turn then joins the thread ([`UiThreadHandle::join_within`]).
    /// It may run during an unwind, so it must not panic.
    pub on_exit: Option<Box<dyn FnOnce() + Send>>,
    /// Called in place of [`Self::on_exit`] when the thread unwinds, once,
    /// at the same point and under the same limits: the window loop, with
    /// its event receiver, has dropped, and the handle reads the thread as
    /// ended. Never called when the body
    /// returns. The host's notice asks the event loop to close the window
    /// (H07 cut 1), and that turn also joins the thread. A build with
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
    /// Spawn the thread, with a [`UI_THREAD_STACK`] stack, and run `body` on
    /// it, at user-interactive QoS, marked as a
    /// [`FramePath::Ui`](kui_types::FramePath) thread; a QoS class the OS
    /// refuses is logged once and the body runs anyway. `wake` is the slot
    /// `body`'s loop parks on: the handle signals `SHUTDOWN` there.
    ///
    /// # Errors
    ///
    /// The OS refused to create the thread.
    pub fn spawn_with(
        self,
        wake: Arc<WakeSlot>,
        body: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<UiThreadHandle> {
        let Self {
            name,
            on_exit,
            on_death,
        } = self;
        // Nothing is sent: the thread drops the only sender as it ends, by
        // return or by unwind, so the handle sees a disconnect.
        let (done, finished) = mpsc::sync_channel::<()>(0);
        let thread = std::thread::Builder::new()
            .name(name)
            .stack_size(UI_THREAD_STACK);
        let join = thread.spawn(move || {
            // Declared first, so it drops after every other local: the
            // notice fires once the handle reads the thread as ended, so the
            // host turn it wakes joins at once, and after an unwind also
            // closes the window.
            let _exit = ExitGuard { on_exit, on_death };
            // Dropped after the body and the window loop it consumed.
            let _done = done;
            // macOS applies the class to the calling thread only, so the
            // thread sets it before anything else runs.
            if let Err(error) = kui_frame::qos::set_current_thread_user_interactive()
                && error != kui_frame::qos::QosError::Unsupported
            {
                tracing::warn!(%error, "the window's UI thread keeps its default QoS class");
            }
            // A compile or a font-match scan on this thread is a frame-path
            // one (ADR-047 rule 5).
            kui_types::FramePath::Ui.mark_current_thread();
            body();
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

    use kui_frame::counted;

    use super::*;

    /// The bound of a join that must end: wall time, as the join waits on
    /// its own clock, so a minute, which a stop of the test process rarely
    /// outlasts; only a failing run waits it out.
    const JOIN: Duration = Duration::from_mins(1);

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
            .spawn_with(WakeSlot::new(), move || {
                let name = std::thread::current().name().map(str::to_owned);
                tx.send(name).expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Returned);
        assert_eq!(rx.recv().expect("reported"), Some("kui-ui-test".to_owned()));
    }

    /// ADR-047 rule 6: the UI thread sets user-interactive QoS itself,
    /// before its body runs.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_ui_thread_runs_at_user_interactive_qos() {
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-qos-test")
            .spawn_with(WakeSlot::new(), move || {
                tx.send(kui_frame::qos::current_thread_is_user_interactive())
                    .expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Returned);
        assert!(rx.recv().expect("reported"));
    }

    /// ADR-047 rule 5: the window's UI thread is a frame-path thread for its
    /// whole life.
    #[test]
    fn a_ui_thread_is_marked_as_the_ui_frame_path() {
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-mark-test")
            .spawn_with(WakeSlot::new(), move || {
                tx.send(kui_types::FramePath::current())
                    .expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Returned);
        assert_eq!(rx.recv().expect("reported"), Some(kui_types::FramePath::Ui));
    }

    #[test]
    fn a_panicking_body_joins_as_panicked() {
        let handle = ui_thread("kui-ui-panic-test")
            .spawn_with(WakeSlot::new(), || {
                panic!("intentional UI-thread panic for join coverage")
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Panicked);
    }

    /// D4: app exit never waits on a UI thread past its bound.
    #[test]
    fn join_within_detaches_a_thread_that_does_not_stop() {
        /// Far past the 50 ms bound, in counted time ([`counted`]): the
        /// 2 s the test held on the wall before it counted. A stop of the
        /// test process inside the call counts at most a poll gap's cap,
        /// and a try a stop spoiled is made again.
        const PAST: Duration = Duration::from_secs(2);
        counted::unspoiled(|| {
            let (release, released) = std_mpsc::channel::<()>();
            let handle = ui_thread("kui-ui-stuck-test")
                .spawn_with(WakeSlot::new(), move || {
                    let _ = released.recv();
                })
                .expect("spawn");
            let (exit, took) =
                counted::while_running(|| handle.join_within(Duration::from_millis(50)));
            drop(release);
            if took.spoiled(PAST) {
                return None;
            }
            assert_eq!(exit, UiThreadExit::Detached);
            assert!(
                took.counted < PAST,
                "join_within waited past its bound: {took:?}"
            );
            Some(())
        });
    }

    /// F-169: the thread has the named 8 MB stack that layout's nesting cap
    /// needs, not Rust's default 2 MB.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_ui_thread_has_the_layout_stack() {
        unsafe extern "C" {
            fn pthread_self() -> *mut std::ffi::c_void;
            fn pthread_get_stacksize_np(thread: *mut std::ffi::c_void) -> usize;
        }
        assert_eq!(UI_THREAD_STACK, 8 << 20);
        let (tx, rx) = std_mpsc::channel();
        let handle = ui_thread("kui-ui-stack-test")
            .spawn_with(WakeSlot::new(), move || {
                // SAFETY: both calls read the calling thread's own
                // attributes, and the thread is alive.
                let size = unsafe { pthread_get_stacksize_np(pthread_self()) };
                tx.send(size).expect("receiver alive");
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Returned);
        let size = rx.recv().expect("reported");
        assert!(size >= UI_THREAD_STACK, "a {size}-byte stack");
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
                // Nothing is ever sent, so only the dropped sender ends
                // `Empty`.
                let finished = stored.lock().as_ref().map(|handle| {
                    !matches!(
                        handle.finished.try_recv(),
                        Err(std_mpsc::TryRecvError::Empty)
                    )
                });
                let _ = seen_tx.send(finished);
            }
        });
        match notice {
            Notice::Exit => thread.on_exit = Some(reading),
            Notice::Death => thread.on_death = Some(reading),
        }
        let handle = thread
            .spawn_with(WakeSlot::new(), move || {
                // The notice reads the handle, so the body waits until it
                // is stored.
                let _ = started.recv();
                body();
            })
            .expect("spawn");
        *stored.lock() = Some(handle);
        drop(start);
        let finished = seen
            .recv_timeout(JOIN)
            .expect("the notice fired")
            .expect("the notice read the stored handle");
        let handle = stored.lock().take().expect("the stored handle");
        let exit = handle.join_within(JOIN);
        assert_eq!(
            seen.try_recv(),
            Err(std_mpsc::TryRecvError::Disconnected),
            "the notice fired once"
        );
        (finished, exit)
    }

    /// A returning thread's exit notice fires once, when the handle already
    /// reads the thread as ended, so the join on the host turn it wakes
    /// waits only for the notice.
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
    /// handle reads the thread as ended, so the host turn it wakes both
    /// closes the window and joins its thread.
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
            .spawn_with(WakeSlot::new(), body)
            .expect("spawn")
            .join_within(JOIN);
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
    /// host learns of the death only once the window loop's state, its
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
            .spawn_with(WakeSlot::new(), move || {
                let _state = state;
                panic!("intentional UI-thread panic for death-order coverage")
            })
            .expect("spawn");
        assert_eq!(handle.join_within(JOIN), UiThreadExit::Panicked);
        assert_eq!(*log.lock(), ["state", "notice"]);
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
        /// Spin until this thread's CPU time grew `SPIN`, or 10 s of
        /// counted time ([`counted`]) passed.
        fn spin() -> Duration {
            let from = thread_cpu_time().expect("a CPU time");
            let mut spun = counted::Counted::start();
            loop {
                let grown = thread_cpu_time().expect("a CPU time") - from;
                if grown >= SPIN || spun.read() >= Duration::from_secs(10) {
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

    /// The thread's CPU time leaves out its waits: a raster thread's timed
    /// colour decode (kui-text's `DecodeClock`, F-783) strikes a face by
    /// what the decode cost, not by how long its thread waited to run.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_thread_cpu_time_leaves_out_a_sleep() {
        let then = thread_cpu_time().expect("a CPU time");
        std::thread::sleep(Duration::from_millis(50));
        let slept = thread_cpu_time().expect("a CPU time") - then;
        assert!(slept < Duration::from_millis(10), "{slept:?} while asleep");
    }
}
