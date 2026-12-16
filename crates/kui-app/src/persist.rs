//! kui-persist's stores at the run's edges (design 1.12 §3.5-3.6).
//!
//! With the `session` feature: the exit flush, the early saves, and the
//! save thread's scheduling class. Without it each step does nothing, and
//! kui-app reaches no kui-persist.

#[cfg(feature = "session")]
use std::time::{Duration, Instant};

/// The most the end of a run waits for kui-persist's stores: 500 ms.
///
/// Every store in the process is saved and made durable within it, all
/// stores together. Typical: no wait at all when every store is clean,
/// about 30 ms otherwise.
///
/// The wait takes no store's lock: a thread stuck inside a store's `update`
/// cannot hold the exit past it. Past the bound the run ends, and each file
/// holds its last good save (with the stores' default ceiling, at most
/// about one second old), with the save before it in its `.bak`.
#[cfg(feature = "session")]
pub const PERSIST_FLUSH_BOUND: Duration = Duration::from_millis(500);

/// The exit flush: every store in the process, the app's own and KUI's,
/// saved now and made durable, within `PERSIST_FLUSH_BOUND`. The run's
/// last steps call it once, on every route, after the window's close
/// handlers and the app's exit hook (whether the hook returned or
/// panicked), and before the host worker stops. Logs what did not save,
/// and how long the flush waited (two clock reads, at exit only).
pub(crate) fn flush_at_exit() {
    #[cfg(feature = "session")]
    {
        let started = Instant::now();
        let flushed = kui_persist::flush_all(PERSIST_FLUSH_BOUND);
        let took = started.elapsed();
        probe!(
            "exit-flush took_ns={} result={flushed:?} bound_ns={}",
            took.as_nanos(),
            PERSIST_FLUSH_BOUND.as_nanos()
        );
        // The exit's lines are written before anything can end the process.
        #[cfg(feature = "probe-placement")]
        crate::probe::flush(Duration::from_millis(200));
        #[cfg(test)]
        tests::record(flushed, took);
        match flushed {
            kui_persist::Flushed::Clean => {}
            kui_persist::Flushed::Saved => {
                tracing::debug!(?took, "the stores were saved at exit");
            }
            kui_persist::Flushed::TimedOut => tracing::warn!(
                ?took,
                bound = ?PERSIST_FLUSH_BOUND,
                "the stores were not all saved within the exit's bound: each file holds its \
                 last good save"
            ),
            kui_persist::Flushed::Failed(error) => tracing::warn!(
                %error,
                ?took,
                "a store was not saved at exit: its file holds its last good save"
            ),
        }
    }
}

/// Whether the window event `event` starts every pending save now
/// (`save_soon`): the window was covered (minimized, on another space,
/// wholly behind other windows, the screen locked). The app going to the
/// background starts them too ([`watch_background`]). A window losing the
/// keyboard does not: a sheet, a panel or another of the app's windows
/// taking it leaves the app active and in front, and the app's resigning
/// active is its own notification.
///
/// Each narrows what a force quit would lose, and keeps App Nap from
/// stretching a hidden app's pending save. One that was not needed costs
/// only the nudge: it skips the quiet period of a save that is pending
/// anyway, and starts none that is not.
pub(crate) const fn saves_soon(event: &winit::event::WindowEvent) -> bool {
    matches!(event, winit::event::WindowEvent::Occluded(true))
}

/// Starts every pending save now, skipping the quiet period, not the
/// write. With no unsaved change, one atomic load: no lock, and no wake of
/// the save thread; with one, a short lock and one unpark. Main thread, on
/// a window event or the app going to the background: never on the frame
/// path.
pub(crate) fn save_soon() {
    #[cfg(feature = "session")]
    kui_persist::save_all_soon();
}

/// Starts every pending save each time the app resigns active or hides,
/// for as long as the returned watch is kept. The run keeps it from launch
/// until its close begins. `None` without the `session` feature (no
/// observer at all) and off macOS.
///
/// Several nudges for one gesture (a hide also resigns active, and covers
/// the window) fold into one more pass of the save thread, and none wakes
/// it while every store is saved.
#[must_use = "the watch observes only while it is kept"]
pub(crate) fn watch_background() -> Option<kui_host::app::background::BackgroundWatch> {
    if cfg!(feature = "session") {
        kui_host::app::background::BackgroundWatch::install(|cause| {
            probe!("save-soon cause={cause:?}");
            let _ = cause;
            save_soon();
        })
    } else {
        None
    }
}

/// Gives kui-persist's save thread kui-host's scheduling class
/// (user-initiated, the host worker's), before the app's scope can open a
/// store and so make the thread. A process that opened a store before the
/// run keeps that thread's default class (logged at debug level): an app
/// opens its stores in the scope or later.
pub(crate) fn install_thread_hook() {
    #[cfg(feature = "session")]
    if !kui_persist::set_thread_hook(save_thread_class) {
        tracing::debug!("kui-persist's save thread already runs: its scheduling class stays");
    }
}

/// The save thread's first step: user-initiated QoS. A thread the OS
/// refuses it to runs at its default class.
#[cfg(feature = "session")]
fn save_thread_class() {
    let _ = kui_frame::qos::set_current_thread_user_initiated();
}

#[cfg(all(test, feature = "session"))]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use kui_persist::Flushed;

    /// The exit flushes run in this process, and the last one's answer and
    /// wait.
    static FLUSHES: AtomicU32 = AtomicU32::new(0);
    static LAST: Mutex<Option<(Flushed, Duration)>> = Mutex::new(None);

    pub(super) fn record(flushed: Flushed, took: Duration) {
        FLUSHES.fetch_add(1, Ordering::SeqCst);
        *LAST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((flushed, took));
    }

    /// How many exit flushes this process ran.
    pub(crate) fn flushes() -> u32 {
        FLUSHES.load(Ordering::SeqCst)
    }

    /// The last exit flush's answer.
    pub(crate) fn last() -> Option<Flushed> {
        LAST.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(flushed, _)| flushed)
    }

    /// How long the last exit flush waited, the flush alone (the design's
    /// row `exit/flush_bound`).
    pub(crate) fn last_wait() -> Option<Duration> {
        LAST.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .map(|(_, took)| took)
    }

    /// The window event that starts the pending saves: being covered.
    /// Losing the keyboard to a sheet, a panel or another of the app's
    /// windows does not, nor do the opposites and the rest.
    #[test]
    fn being_covered_saves_soon_and_losing_the_keyboard_does_not() {
        use winit::event::WindowEvent;

        use super::saves_soon;

        assert!(saves_soon(&WindowEvent::Occluded(true)));
        for event in [
            WindowEvent::Focused(false),
            WindowEvent::Focused(true),
            WindowEvent::Occluded(false),
            WindowEvent::CloseRequested,
            WindowEvent::Destroyed,
        ] {
            assert!(!saves_soon(&event), "{event:?}");
        }
    }
}
