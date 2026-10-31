//! Async runtime management.
//!
//! This module provides the bridge between the synchronous winit event loop
//! and the asynchronous tokio runtime: a runtime KUI builds and stops, or the
//! app's own (`App::with_tokio_handle`), which KUI never stops.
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

use tokio::runtime::{Handle, Runtime, RuntimeFlavor};
use tokio_util::sync::CancellationToken;

use crate::event::AppControlEvent;
use crate::event::channel::ControlChannelsRx;
use crate::lifecycle::{RuntimeContext, TaskGroup, TaskShutdownReport};

const SUPERVISED_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
const FINAL_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(50);

/// Where an [`AsyncRuntime`]'s tokio runtime comes from.
enum Source {
    /// `App::run` built it; `shutdown` stops it.
    Owned(Runtime),
    /// The app's runtime (`App::with_tokio_handle`); KUI never stops it.
    Borrowed(Handle),
}

/// Manages the tokio async runtime and event processing.
///
/// `AsyncRuntime` holds the tokio multi-thread runtime KUI runs on: one it
/// built ([`AsyncRuntime::new`]), or the app's own, borrowed through its
/// handle ([`AsyncRuntime::for_app`]). It provides methods for spawning async
/// tasks and bridging between sync and async code.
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
/// [`App::run()`](crate::App::run) creates it, and it lives for the duration
/// of the application. At exit KUI drains its own supervised tasks; a runtime
/// KUI built is then shut down, and a borrowed one keeps running.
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
    /// The tokio runtime: built by KUI with the default multi-threaded
    /// scheduler (one worker per CPU core), or the app's own.
    source: Source,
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
        Self::with_source(Source::Owned(runtime))
    }

    fn with_source(source: Source) -> Self {
        Self {
            source,
            shutdown_token: CancellationToken::new(),
            task_group: TaskGroup::new(),
        }
    }

    /// The runtime `App::run` uses. Panics with a message an app can act on.
    ///
    /// With a handle, the app's runtime is borrowed: it must be a
    /// multi-thread runtime's, because only there can `block_in_place` leave
    /// the runtime's context for KUI's blocking startup and shutdown, and
    /// `App::run` must not run inside a different runtime. Without one, KUI
    /// builds its own, and refuses to inside any tokio runtime (an `enter`
    /// guard included): a runtime's `block_on` panics inside another's
    /// context, and in debug builds KUI's runtime context checks that the
    /// ambient runtime is its own.
    pub(crate) fn for_app(handle: Option<Handle>) -> Self {
        let ambient = Handle::try_current().ok();
        match handle {
            Some(handle) => {
                assert!(
                    handle.runtime_flavor() == RuntimeFlavor::MultiThread,
                    "App::with_tokio_handle needs a multi-thread runtime's handle \
                     (#[tokio::main] or Builder::new_multi_thread); a current-thread \
                     runtime cannot host KUI's blocking startup and shutdown"
                );
                if let Some(ambient) = ambient {
                    assert!(
                        ambient.id() == handle.id(),
                        "App::run runs inside a different tokio runtime than the handle \
                         given to App::with_tokio_handle"
                    );
                }
                Self::with_source(Source::Borrowed(handle))
            }
            None => {
                assert!(
                    ambient.is_none(),
                    "App::run was called inside a tokio runtime; pass it with \
                     App::with_tokio_handle(tokio::runtime::Handle::current())"
                );
                Self::new()
            }
        }
    }

    /// Whether this is the app's runtime (`App::with_tokio_handle`), which
    /// KUI blocks on only from outside its context and never stops.
    pub(crate) const fn is_borrowed(&self) -> bool {
        matches!(self.source, Source::Borrowed(_))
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
        match &self.source {
            Source::Owned(runtime) => runtime.block_on(future),
            // Panics inside a runtime's context; `App::run` calls it from
            // inside `block_in_place`, which leaves that context.
            Source::Borrowed(handle) => handle.block_on(future),
        }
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
    pub fn handle(&self) -> Handle {
        match &self.source {
            Source::Owned(runtime) => runtime.handle().clone(),
            Source::Borrowed(handle) => handle.clone(),
        }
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
    /// final shutdown window. A borrowed runtime (the app's) is drained of
    /// KUI's supervised tasks only and keeps running.
    ///
    /// # Timeout
    ///
    /// Supervised tasks get a short global timeout to finish cooperatively.
    /// Remaining Tokio tasks of a runtime KUI built get an additional final
    /// shutdown timeout.
    pub fn shutdown(self) {
        let _ = self.shutdown_with_report();
    }

    /// Shuts down the runtime and returns a report for supervised tasks.
    pub fn shutdown_with_report(self) -> TaskShutdownReport {
        self.shutdown_token.cancel();
        let report = self.block_on(self.task_group.shutdown(SUPERVISED_SHUTDOWN_TIMEOUT));
        report.log_summary();
        // KUI never stops a runtime it does not own: KUI's unsupervised tasks
        // on the app's runtime end when the app's runtime ends.
        if let Source::Owned(runtime) = self.source {
            runtime.shutdown_timeout(FINAL_RUNTIME_SHUTDOWN_TIMEOUT);
        }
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

    /// A runtime as `#[tokio::main]` builds it, with one worker.
    fn multi_thread() -> Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("multi-thread runtime")
    }

    #[test]
    fn outside_a_runtime_without_a_handle_owns_one() {
        let runtime = AsyncRuntime::for_app(None);
        assert!(!runtime.is_borrowed());
        assert_eq!(runtime.block_on(async { 1 }), 1);
    }

    #[test]
    #[should_panic(expected = "App::with_tokio_handle(tokio::runtime::Handle::current())")]
    fn a_nested_run_without_a_handle_names_with_tokio_handle() {
        multi_thread().block_on(async {
            let _ = AsyncRuntime::for_app(None);
        });
    }

    #[test]
    #[should_panic(expected = "multi-thread runtime")]
    fn a_current_thread_handle_is_refused() {
        let app = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        let _ = AsyncRuntime::for_app(Some(app.handle().clone()));
    }

    #[test]
    #[should_panic(expected = "different tokio runtime")]
    fn a_handle_from_another_runtime_is_refused() {
        let app = multi_thread();
        let other = multi_thread();
        let given = other.handle().clone();
        app.block_on(async move {
            let _ = AsyncRuntime::for_app(Some(given));
        });
    }

    /// The shape `App::run` takes under `#[tokio::main]`: on the thread inside
    /// the app's `block_on`, `block_in_place` leaves the runtime's context, so
    /// KUI's own `block_on` on the app's handle works there.
    #[test]
    fn a_borrowed_runtime_blocks_on_inside_the_apps_block_on() {
        let app = multi_thread();
        let app_id = app.handle().id();
        let (value, ran_on) = app.block_on(async {
            tokio::task::block_in_place(|| {
                AsyncRuntime::for_app(Some(Handle::current())).block_on(async {
                    tokio::spawn(async { (7, Handle::current().id()) })
                        .await
                        .expect("joined")
                })
            })
        });
        assert_eq!(value, 7);
        assert_eq!(ran_on, app_id, "the task ran on the app's runtime");
    }

    #[test]
    fn a_borrowed_shutdown_drains_kui_tasks_and_leaves_the_runtime_running() {
        let app = multi_thread();
        let runtime = AsyncRuntime::for_app(Some(app.handle().clone()));
        assert!(runtime.is_borrowed());
        let (ran_on_tx, ran_on) = std::sync::mpsc::channel();
        runtime
            .context()
            .spawn_logged("borrowed-failure", async move {
                let _ = ran_on_tx.send(Handle::current().id());
                Err::<(), _>("borrowed failure")
            });

        let report = runtime.shutdown_with_report();

        assert_eq!(report.task_count(), 1);
        assert_eq!(report.failure_count(), 1);
        assert_eq!(
            ran_on.recv().expect("the task ran"),
            app.handle().id(),
            "KUI's task ran on the app's runtime"
        );
        let after = app
            .block_on(async { tokio::spawn(async { 5 }).await })
            .expect("the app's runtime still runs a task");
        assert_eq!(after, 5);
    }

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
