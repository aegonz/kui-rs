//! Wall-clock timer task: tokio task wrapper that aborts on drop.
//!
//! Element-internal timers (tooltip hover delay, scrollbar idle fade,
//! caret-blink wake schedule) back their wall-clock delays with a
//! `tokio::task::JoinHandle` instead of the frame-coordinated
//! [`SchedulerBinding`](super::SchedulerBinding). Dropping a
//! [`TimerTask`] aborts the underlying task, which gives us
//! cancel-on-element-state-change semantics for free.
//!
//! This is the analogue of Dart's `Timer` (used by Flutter's
//! `RawTooltip` for hover/dismiss delays) — separate from
//! `AnimationController` / `Ticker` which are frame-coordinated.

use std::future::Future;

use tokio::task::JoinHandle;

/// Spawned tokio task that auto-aborts on drop.
///
/// The wrapped task is paused-time-aware (in tests the harness drives
/// `tokio::time::advance` to fire the task's `tokio::time::sleep`
/// deterministically), and production execution rides whatever runtime
/// handle is captured at mount.
pub struct TimerTask(JoinHandle<()>);

impl TimerTask {
    /// Spawn a fire-and-forget task on `runtime`.
    pub fn spawn<F>(runtime: &tokio::runtime::Handle, future: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        Self(runtime.spawn(future))
    }

    /// Whether the underlying task has returned (or was cancelled).
    ///
    /// Owners that retain a completed one-shot in an `Option` use this to
    /// re-arm after a later state change instead of mistaking a dead handle for
    /// a live timer.
    #[inline]
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl Drop for TimerTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::TimerTask;

    #[tokio::test]
    async fn reports_when_one_shot_has_finished() {
        let task = TimerTask::spawn(&tokio::runtime::Handle::current(), async {});
        tokio::task::yield_now().await;
        assert!(task.is_finished());
    }
}
