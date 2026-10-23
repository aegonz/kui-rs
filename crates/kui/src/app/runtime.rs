//! Async runtime management.
//!
//! This module provides the bridge between the synchronous winit event loop
//! and the asynchronous tokio runtime.
//!
//! # Supervised Runtime Architecture
//!
//! The main thread creates windows. KUI tracks named framework and app
//! tasks in a runtime task group so shutdown can cancel them, drain them,
//! and report failures.
//!
//! ```text
//! Async Runtime (tokio)
//!   TaskGroup
//!     kui-control-task
//!     app service tasks from RuntimeContext::spawn_supervised
//!     one-shot tasks from RuntimeContext::spawn_logged
//! ```
//!
//! Window frame loops do not run here: each runs on its window's UI thread
//! (`app::ui_thread`), which enters this runtime so view code can spawn
//! onto it.

use std::time::Duration;

use tokio::runtime::Runtime;
use tokio_util::sync::CancellationToken;

use crate::event::AppControlEvent;
use crate::event::channel::ControlChannelsRx;
use crate::lifecycle::{RuntimeContext, TaskGroup, TaskShutdownReport};

const SUPERVISED_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const FINAL_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(50);

/// Manages the tokio async runtime and event processing.
///
/// `AsyncRuntime` encapsulates a tokio multi-threaded runtime and provides
/// methods for spawning async tasks and bridging between sync and async code.
///
/// # Thread Pool
///
/// By default, tokio creates one worker thread per CPU core. This is suitable
/// for most UI applications where the async runtime handles:
///
/// - Event processing and routing (per-window parallel)
/// - Inter-window communication
/// - Network I/O and data fetching
/// - Background computations
///
/// # Lifecycle
///
/// The runtime is created during [`App::run()`](crate::App::run) and lives
/// for the duration of the application. It is automatically shut down when
/// the application exits.
///
/// # Example
///
/// ```ignore
/// let runtime = AsyncRuntime::new();
///
/// // Block on async initialization
/// let result = runtime.block_on(async {
///     initialize_something().await
/// });
///
/// // Spawn control task
/// runtime.spawn(control_channels);
/// ```
pub struct AsyncRuntime {
    /// The underlying tokio runtime.
    ///
    /// Uses the default multi-threaded scheduler with one worker per CPU core.
    runtime: Runtime,
    /// Root cancellation token for app-owned runtime work.
    shutdown_token: CancellationToken,
    /// Supervisor for named framework and app tasks.
    task_group: TaskGroup,
}

impl AsyncRuntime {
    /// Creates a new async runtime with default configuration.
    ///
    /// The runtime uses tokio's multi-threaded scheduler with:
    /// - Worker threads: One per CPU core
    /// - I/O driver: Enabled for async networking
    /// - Time driver: Enabled for timeouts and intervals
    ///
    /// # Panics
    ///
    /// Panics if the tokio runtime cannot be created (rare, usually indicates
    /// a system resource issue).
    ///
    /// # Example
    ///
    /// ```ignore
    /// let runtime = AsyncRuntime::new();
    /// ```
    pub fn new() -> Self {
        let runtime = Runtime::new().expect("Failed to create tokio runtime");
        Self {
            runtime,
            shutdown_token: CancellationToken::new(),
            task_group: TaskGroup::new(),
        }
    }

    /// Spawns the control task in the async runtime.
    ///
    /// The control task handles app-level lifecycle events for logging and
    /// coordination. It is supervised by the runtime task group so panics or
    /// shutdown stalls are reported.
    ///
    /// The task:
    /// 1. Listens for `AppControlEvent` messages
    /// 2. Logs window lifecycle events (informational)
    /// 3. Terminates when `Exiting` is received
    ///
    /// # Arguments
    ///
    /// * `channels` - The control plane channel endpoints
    ///
    /// # Example
    ///
    /// ```ignore
    /// let runtime = AsyncRuntime::new();
    /// let (control_tx, control_rx) = create_control_channels(Arc::new(event_loop.create_proxy()));
    /// runtime.spawn(control_rx);
    /// ```
    pub fn spawn(&self, mut channels: ControlChannelsRx) {
        let context = self.context();
        context.spawn_logged("kui-control-task", async move {
            // Process control events until channel closes
            while let Some(event) = channels.control_rx.recv().await {
                match event {
                    // Window created (task already spawned by the main thread)
                    // / closed (task terminates when its channel closes) — no
                    // control-thread action needed.
                    AppControlEvent::WindowCreated { .. }
                    | AppControlEvent::WindowClosed { .. } => {}

                    // Application exiting
                    AppControlEvent::Exiting => {
                        break;
                    }
                }
            }
            Ok::<(), String>(())
        });
    }

    /// Blocks the current thread on an async operation.
    ///
    /// This is used during initialization to run async code from a
    /// synchronous context. It should only be called before the winit
    /// event loop starts, as blocking the main thread during event
    /// processing would freeze the UI.
    ///
    /// # Arguments
    ///
    /// * `future` - The async operation to execute
    ///
    /// # Returns
    ///
    /// The result of the async operation.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let runtime = AsyncRuntime::new();
    ///
    /// // Block on GPU initialization
    /// let graphics = runtime.block_on(GraphicsContext::new());
    /// ```
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Returns a handle to the tokio runtime.
    ///
    /// The handle can be used to spawn tasks from outside the runtime.
    /// It is cloneable and can be passed to other threads.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let runtime = AsyncRuntime::new();
    /// let handle = runtime.handle();
    /// handle.spawn(async { /* ... */ });
    /// ```
    pub fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    /// Returns KUI's public runtime context.
    ///
    /// The context carries both the tokio handle and the app-shutdown token
    /// used by long-lived services.
    pub fn context(&self) -> RuntimeContext {
        RuntimeContext::with_shutdown_token_and_task_group(
            self.handle(),
            self.shutdown_token.clone(),
            self.task_group.clone(),
        )
    }

    /// Signal app shutdown to linked runtime work.
    pub fn request_shutdown(&self) {
        self.shutdown_token.cancel();
    }

    /// Shuts down the runtime, waiting for all tasks to complete.
    ///
    /// This method consumes the runtime, cancels the app shutdown token, drains
    /// supervised tasks, then gives remaining unsupervised Tokio work a brief
    /// final shutdown window.
    ///
    /// # Timeout
    ///
    /// Supervised tasks get a short global timeout to finish cooperatively.
    /// Remaining Tokio tasks get an additional final shutdown timeout.
    pub fn shutdown(self) {
        let _ = self.shutdown_with_report();
    }

    /// Shuts down the runtime and returns a report for supervised tasks.
    pub fn shutdown_with_report(self) -> TaskShutdownReport {
        self.shutdown_token.cancel();
        let report = self
            .runtime
            .block_on(self.task_group.shutdown(SUPERVISED_SHUTDOWN_TIMEOUT));
        report.log_summary();
        self.runtime
            .shutdown_timeout(FINAL_RUNTIME_SHUTDOWN_TIMEOUT);
        report
    }
}

impl Default for AsyncRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::TaskOutcome;

    #[test]
    fn shutdown_with_report_drains_supervised_context_tasks() {
        let runtime = AsyncRuntime::new();
        let context = runtime.context();

        context.spawn_logged("startup-sync", async { Err::<(), _>("sync failed") });

        let report = runtime.shutdown_with_report();

        assert_eq!(report.task_count(), 1);
        assert_eq!(report.failure_count(), 1);
        assert_eq!(
            report.reports()[0].outcome(),
            &TaskOutcome::Failed("sync failed".to_string())
        );
    }
}
