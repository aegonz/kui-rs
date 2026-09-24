use std::collections::VecDeque;
use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::stream::{FuturesUnordered, StreamExt};
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};

/// Tracked-task count at which a spawn first attempts opportunistic
/// compaction of finished tasks.
const COMPACT_THRESHOLD: usize = 32;

/// Maximum number of reports harvested from compacted finished tasks
/// that are retained for the shutdown summary. Oldest drop first.
const COMPLETED_REPORT_CAP: usize = 64;

/// A named group of runtime tasks that can be cancelled and drained together.
///
/// KUI attaches one task group to each app runtime. Consumers normally reach it
/// through [`RuntimeContext`](super::RuntimeContext), using
/// [`RuntimeContext::spawn_supervised`](super::RuntimeContext::spawn_supervised)
/// for long-lived services and
/// [`RuntimeContext::spawn_logged`](super::RuntimeContext::spawn_logged) for
/// fire-and-forget work whose errors should not disappear.
#[derive(Clone, Default)]
pub struct TaskGroup {
    inner: Arc<TaskGroupInner>,
}

#[derive(Default)]
struct TaskGroupInner {
    next_id: AtomicU64,
    tasks: Mutex<TaskTable>,
}

/// Live tracked tasks plus the bounded backlog of reports harvested
/// from finished tasks during opportunistic compaction.
#[derive(Default)]
struct TaskTable {
    tracked: Vec<TrackedTask>,
    completed: VecDeque<TaskReport>,
}

impl TaskTable {
    /// Drop finished tasks from `tracked`, harvesting their reports
    /// into the bounded `completed` buffer so shutdown summaries stay
    /// complete. Fire-and-forget spawns run against one app-lifetime
    /// group; without compaction every finished task's entry would
    /// accumulate until app exit.
    fn compact_finished(&mut self) {
        let mut index = 0;
        while index < self.tracked.len() {
            if self.tracked[index].join_handle.is_finished() {
                let task = self.tracked.swap_remove(index);
                let report = harvest_finished_task(task);
                self.push_completed(report);
            } else {
                index += 1;
            }
        }
    }

    fn push_completed(&mut self, report: TaskReport) {
        if self.completed.len() == COMPLETED_REPORT_CAP {
            self.completed.pop_front();
        }
        self.completed.push_back(report);
    }
}

struct TrackedTask {
    id: u64,
    name: Arc<str>,
    cancel_token: CancellationToken,
    join_handle: JoinHandle<TaskReport>,
}

impl TaskGroup {
    /// Create an empty task group.
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a named task linked to a parent shutdown token.
    ///
    /// The task receives a child cancellation token. The task group logs
    /// failures immediately and stores a report so app shutdown can summarize
    /// completed, failed, panicked, and timed-out tasks.
    pub fn spawn<N, F, Fut, E>(
        &self,
        runtime: &tokio::runtime::Handle,
        parent_token: &CancellationToken,
        name: N,
        factory: F,
    ) -> TaskHandle
    where
        N: Into<String>,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let name = Arc::<str>::from(name.into());
        let cancel_token = parent_token.child_token();
        let task_token = cancel_token.clone();
        let task_name = name.clone();

        let join_handle = runtime.spawn(async move {
            let report = match factory(task_token).await {
                Ok(()) => TaskReport::new(id, task_name.clone(), TaskOutcome::Completed),
                Err(error) => TaskReport::new(
                    id,
                    task_name.clone(),
                    TaskOutcome::Failed(error.to_string()),
                ),
            };

            report.log_completion();
            report
        });

        {
            let mut table = self.inner.tasks.lock();
            // Opportunistic compaction: fire-and-forget tasks finish on
            // their own, and nothing else ever removes them before app
            // shutdown. Sweep the finished backlog before growing it.
            // A steady state of >= COMPACT_THRESHOLD live tasks re-sweeps
            // on every spawn, but n stays that small and `is_finished` is
            // an atomic load, so the re-sweep is cheap.
            if table.tracked.len() >= COMPACT_THRESHOLD {
                table.compact_finished();
            }
            table.tracked.push(TrackedTask {
                id,
                name: name.clone(),
                cancel_token: cancel_token.clone(),
                join_handle,
            });
        }

        TaskHandle {
            id,
            name,
            cancel_token,
        }
    }

    /// Spawn a named task whose `Result` is logged and reported.
    ///
    /// This is the task-group equivalent of a fire-and-forget spawn. Use it
    /// when the caller does not need the result but failures should still be
    /// visible in logs and app-shutdown reporting.
    pub fn spawn_logged<N, Fut, E>(
        &self,
        runtime: &tokio::runtime::Handle,
        parent_token: &CancellationToken,
        name: N,
        future: Fut,
    ) -> TaskHandle
    where
        N: Into<String>,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.spawn(runtime, parent_token, name, move |_cancel| future)
    }

    /// Cancel every tracked task.
    ///
    /// Cancellation is cooperative. Tasks that need async cleanup should select
    /// on their token and return only after the protocol is closed cleanly.
    pub fn cancel_all(&self) {
        for task in self.inner.tasks.lock().tracked.iter() {
            task.cancel_token.cancel();
        }
    }

    /// Number of tasks currently tracked by this group.
    ///
    /// Finished tasks are compacted out opportunistically once the
    /// tracked list reaches a threshold; their reports move to a
    /// bounded buffer that [`Self::shutdown`] folds into its summary.
    pub fn tracked_task_count(&self) -> usize {
        self.inner.tasks.lock().tracked.len()
    }

    /// Test probe: `true` when every tracked task's join handle reports
    /// finished.
    #[cfg(test)]
    pub(crate) fn all_tracked_finished(&self) -> bool {
        self.inner
            .tasks
            .lock()
            .tracked
            .iter()
            .all(|task| task.join_handle.is_finished())
    }

    /// Returns `true` when no tasks are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.tracked_task_count() == 0
    }

    /// Cancel and join all tracked tasks, aborting tasks that miss `timeout`.
    ///
    /// The report covers live tasks joined here AND finished tasks that
    /// opportunistic compaction already harvested (bounded backlog). Long
    /// sessions can age the oldest compacted reports out past
    /// `COMPLETED_REPORT_CAP`; every evicted failure was already logged
    /// at completion (successes are silent by design), so logs — not this
    /// summary — are the durable record.
    pub async fn shutdown(&self, timeout: Duration) -> TaskShutdownReport {
        let (tasks, mut reports) = {
            let mut table = self.inner.tasks.lock();
            for task in table.tracked.iter() {
                task.cancel_token.cancel();
            }
            let tasks = std::mem::take(&mut table.tracked);
            let reports = Vec::from(std::mem::take(&mut table.completed));
            (tasks, reports)
        };

        if tasks.is_empty() {
            return TaskShutdownReport { reports };
        }

        let deadline = Instant::now() + timeout;
        reports.reserve(tasks.len());
        let mut pending = tasks
            .into_iter()
            .map(|task| join_tracked_task(task, deadline))
            .collect::<FuturesUnordered<_>>();

        while let Some(report) = pending.next().await {
            reports.push(report);
        }

        TaskShutdownReport { reports }
    }
}

/// Resolve a finished task's join handle into its report without
/// awaiting. The caller must have observed `is_finished()`; a finished
/// handle resolves on first poll.
fn harvest_finished_task(task: TrackedTask) -> TaskReport {
    let TrackedTask {
        id,
        name,
        join_handle,
        ..
    } = task;

    match join_handle.now_or_never() {
        Some(Ok(report)) => report,
        Some(Err(error)) => {
            // The wrapper future never produced a report — panic (or an
            // external abort). Log here, mirroring `join_tracked_task`.
            let outcome = if error.is_panic() {
                TaskOutcome::Panicked(error.to_string())
            } else {
                TaskOutcome::Cancelled
            };
            let report = TaskReport::new(id, name, outcome);
            report.log_completion();
            report
        }
        // Unreachable when `is_finished()` returned true; tolerate it
        // in a spawn path rather than panicking.
        None => TaskReport::new(id, name, TaskOutcome::Cancelled),
    }
}

async fn join_tracked_task(task: TrackedTask, deadline: Instant) -> TaskReport {
    let TrackedTask {
        id,
        name,
        mut join_handle,
        ..
    } = task;

    if Instant::now() >= deadline {
        join_handle.abort();
        let report = TaskReport::new(id, name, TaskOutcome::TimedOut);
        report.log_shutdown_failure();
        return report;
    }

    tokio::select! {
        result = &mut join_handle => match result {
            Ok(report) => report,
            Err(error) => {
                let outcome = if error.is_panic() {
                    TaskOutcome::Panicked(error.to_string())
                } else {
                    TaskOutcome::Cancelled
                };
                let report = TaskReport::new(id, name, outcome);
                report.log_completion();
                report
            }
        },
        () = tokio::time::sleep_until(deadline) => {
            join_handle.abort();
            let report = TaskReport::new(id, name, TaskOutcome::TimedOut);
            report.log_shutdown_failure();
            report
        }
    }
}

/// Handle for a supervised task.
///
/// Dropping the handle does not cancel the task. This matches Tokio's
/// fire-and-forget ergonomics while still allowing app shutdown to cancel and
/// report the task through its task group.
#[derive(Clone)]
pub struct TaskHandle {
    id: u64,
    name: Arc<str>,
    cancel_token: CancellationToken,
}

impl TaskHandle {
    /// Numeric identifier assigned by the task group.
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Human-readable task name used in logs and reports.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Signal cooperative cancellation for this task.
    pub fn cancel(&self) {
        self.cancel_token.cancel();
    }

    /// Returns `true` if this task's token has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Clone this task's cancellation token.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }
}

/// Final outcome for a supervised task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskOutcome {
    /// The task returned `Ok(())`.
    Completed,
    /// The task returned `Err`.
    Failed(String),
    /// Tokio reported that the task panicked.
    Panicked(String),
    /// The task was cancelled by aborting its join handle.
    Cancelled,
    /// The task did not finish before the shutdown timeout.
    TimedOut,
}

impl TaskOutcome {
    /// Returns `true` for failed, panicked, cancelled, or timed-out tasks.
    pub fn is_failure(&self) -> bool {
        !matches!(self, Self::Completed)
    }
}

/// Shutdown or completion report for one supervised task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskReport {
    id: u64,
    name: Arc<str>,
    outcome: TaskOutcome,
}

impl TaskReport {
    fn new(id: u64, name: Arc<str>, outcome: TaskOutcome) -> Self {
        Self { id, name, outcome }
    }

    /// Numeric task identifier.
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Human-readable task name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Final task outcome.
    pub const fn outcome(&self) -> &TaskOutcome {
        &self.outcome
    }

    /// Returns `true` if this report represents a failure.
    pub fn is_failure(&self) -> bool {
        self.outcome.is_failure()
    }

    fn log_completion(&self) {
        match &self.outcome {
            TaskOutcome::Completed => {}
            TaskOutcome::Failed(error) => {
                error!(
                    task.id = self.id,
                    task.name = self.name(),
                    error = %error,
                    "supervised task failed",
                );
            }
            TaskOutcome::Panicked(error) => {
                error!(
                    task.id = self.id,
                    task.name = self.name(),
                    error = %error,
                    "supervised task panicked",
                );
            }
            TaskOutcome::Cancelled => {
                warn!(
                    task.id = self.id,
                    task.name = self.name(),
                    "supervised task was cancelled"
                );
            }
            TaskOutcome::TimedOut => self.log_shutdown_failure(),
        }
    }

    fn log_shutdown_failure(&self) {
        warn!(
            task.id = self.id,
            task.name = self.name(),
            "supervised task timed out during shutdown",
        );
    }
}

/// Report produced after a task group shutdown.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskShutdownReport {
    reports: Vec<TaskReport>,
}

impl TaskShutdownReport {
    /// Returns all task reports.
    pub fn reports(&self) -> &[TaskReport] {
        &self.reports
    }

    /// Number of tasks included in this report.
    pub fn task_count(&self) -> usize {
        self.reports.len()
    }

    /// Number of task reports whose outcome is a failure.
    pub fn failure_count(&self) -> usize {
        self.reports
            .iter()
            .filter(|report| report.is_failure())
            .count()
    }

    /// Returns `true` when every reported task completed cleanly.
    pub fn is_clean(&self) -> bool {
        self.failure_count() == 0
    }

    /// Iterate over task reports whose outcome is a failure.
    pub fn failures(&self) -> impl Iterator<Item = &TaskReport> {
        self.reports.iter().filter(|report| report.is_failure())
    }

    pub(crate) fn log_summary(&self) {
        if !self.reports.is_empty() && !self.is_clean() {
            warn!(
                tasks = self.task_count(),
                failures = self.failure_count(),
                "supervised runtime tasks finished with shutdown failures",
            );
        }
    }
}
