//! `RuntimeContext` and the `SpawnOnDrop` cleanup wrapper.
//!
//! Split out of `lifecycle/mod.rs` so the module entry point can focus on
//! the per-element context types (`MountContext`, `LifecycleContext`).
//! Public types are re-exported by `lifecycle/mod.rs`; external callers
//! reach them via `crate::lifecycle::RuntimeContext` / `SpawnOnDrop`.

use std::fmt::Display;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::CancellableTask;
use super::tasks::{TaskGroup, TaskHandle};

/// Cloneable access to KUI's shared async runtime.
///
/// `RuntimeContext` is the app/window service boundary for async work. It
/// carries the tokio handle KUI owns plus an app-shutdown cancellation token,
/// so services can share KUI's runtime without starting their own scheduler
/// and can shut down open transports such as WebSocket, MQTT, or gRPC streams.
#[derive(Clone)]
pub struct RuntimeContext {
    /// Handle to KUI's tokio runtime.
    runtime: tokio::runtime::Handle,
    /// Root shutdown token for work linked to this runtime context.
    shutdown_token: CancellationToken,
    /// Group used to supervise app and framework runtime tasks.
    task_group: TaskGroup,
    /// In-flight count of cleanup futures spawned via
    /// [`Self::spawn_detached_on_drop`] (and any future
    /// `queue_cleanup`-style helpers). The Harness's shutdown drain
    /// polls this counter to know when on-unmount cleanup has settled.
    cleanup_in_flight: Arc<AtomicUsize>,
}

impl std::fmt::Debug for RuntimeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeContext")
            .field("runtime_id", &self.runtime.id())
            .field("shutdown_cancelled", &self.shutdown_token.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl RuntimeContext {
    /// Create an independent runtime context from a tokio handle.
    ///
    /// This is mostly useful for tests and standalone containers. App-created
    /// contexts are linked to KUI's application shutdown token.
    #[inline]
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self::with_shutdown_token(runtime, CancellationToken::new())
    }

    #[inline]
    pub(crate) fn with_shutdown_token(
        runtime: tokio::runtime::Handle,
        shutdown_token: CancellationToken,
    ) -> Self {
        Self::with_shutdown_token_and_task_group(runtime, shutdown_token, TaskGroup::new())
    }

    #[inline]
    pub(crate) fn with_shutdown_token_and_task_group(
        runtime: tokio::runtime::Handle,
        shutdown_token: CancellationToken,
        task_group: TaskGroup,
    ) -> Self {
        Self {
            runtime,
            shutdown_token,
            task_group,
            cleanup_in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Number of cleanup futures spawned through this runtime that have
    /// not yet completed.
    ///
    /// Cleanup futures are those created via
    /// [`Self::spawn_detached_on_drop`] (and any future
    /// `queue_cleanup`-style helpers). Bare [`Self::spawn`] does not
    /// increment this counter — callers there opted out of tracking.
    /// Used by `kui-test`'s `Harness::Drop` to drain on-unmount tasks
    /// before tearing down the runtime.
    #[inline]
    pub fn in_flight_cleanup_count(&self) -> usize {
        self.cleanup_in_flight.load(Ordering::Acquire)
    }

    /// In debug builds, panic if the ambient tokio runtime (if any)
    /// does not match the runtime this context was constructed with.
    ///
    /// This guards against cross-runtime use that would otherwise
    /// silently target the wrong runtime — e.g., a consumer cloning the
    /// context across a window / isolate boundary, or accidentally
    /// using `tokio::runtime::Handle::current()` while inside a
    /// different ambient runtime. Production releases compile this
    /// helper out so per-spawn overhead stays at zero.
    #[cfg(debug_assertions)]
    #[inline]
    fn debug_assert_matches_ambient(&self) {
        if let Ok(current) = tokio::runtime::Handle::try_current()
            && current.id() != self.runtime.id()
        {
            panic!(
                "RuntimeContext used from a different tokio runtime than the one it \
                 was constructed with. Consumer probably cloned the context across a \
                 window / isolate boundary; use the framework-provided RuntimeContext \
                 for the current scope."
            );
        }
    }

    #[cfg(not(debug_assertions))]
    #[inline]
    fn debug_assert_matches_ambient(&self) {}

    /// Get the underlying tokio runtime handle.
    #[inline]
    pub fn handle(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }

    /// Clone the app-shutdown token.
    ///
    /// Long-lived services can select on this token to close network
    /// connections cleanly when the app exits.
    #[inline]
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }

    /// Create a child cancellation token linked to app shutdown.
    #[inline]
    pub fn child_token(&self) -> CancellationToken {
        self.shutdown_token.child_token()
    }

    /// Clone the runtime task group.
    #[inline]
    pub fn task_group(&self) -> TaskGroup {
        self.task_group.clone()
    }

    /// Spawn a fire-and-forget task on KUI's runtime.
    ///
    /// Use this when the caller will await or otherwise handle the returned
    /// [`JoinHandle`]. If errors should be logged even when the handle is
    /// ignored, use [`Self::spawn_logged`]. For app-wide long-lived services,
    /// prefer [`Self::spawn_supervised`].
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.debug_assert_matches_ambient();
        self.runtime.spawn(future)
    }

    /// Spawn blocking or CPU-heavy work on Tokio's blocking pool.
    ///
    /// Use this for bounded work that would otherwise block async worker
    /// threads. Long-running CPU loops should still live in a consumer-owned
    /// compute service that has its own cancellation and backpressure policy.
    pub fn spawn_blocking<F, R>(&self, function: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.debug_assert_matches_ambient();
        self.runtime.spawn_blocking(function)
    }

    /// Spawn blocking work whose `Result` is logged and included in task-group
    /// shutdown reporting.
    ///
    /// The blocking closure must be bounded. Once Tokio starts a blocking
    /// closure, aborting the surrounding async task cannot stop the closure in
    /// the middle of CPU work.
    pub fn spawn_blocking_logged<N, F, E>(&self, name: N, function: F) -> TaskHandle
    where
        N: Into<String>,
        F: FnOnce() -> Result<(), E> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.debug_assert_matches_ambient();
        let runtime = self.runtime.clone();
        self.spawn_logged(name, async move {
            match runtime.spawn_blocking(function).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            }
        })
    }

    /// Spawn a named task whose `Result` is logged and supervised.
    ///
    /// Use this instead of ignoring a raw [`JoinHandle`] when a background
    /// failure should be visible in logs and app-shutdown reports.
    pub fn spawn_logged<N, F, E>(&self, name: N, future: F) -> TaskHandle
    where
        N: Into<String>,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.debug_assert_matches_ambient();
        self.task_group
            .spawn_logged(&self.runtime, &self.shutdown_token, name, future)
    }

    /// Spawn a named long-lived service task.
    ///
    /// The task receives a child shutdown token linked to the app. Select on
    /// that token to close WebSocket, MQTT, gRPC, or other open transports
    /// cleanly.
    pub fn spawn_supervised<N, F, Fut, E>(&self, name: N, factory: F) -> TaskHandle
    where
        N: Into<String>,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Display + Send + 'static,
    {
        self.debug_assert_matches_ambient();
        self.task_group
            .spawn(&self.runtime, &self.shutdown_token, name, factory)
    }

    /// Spawn a task that is cancelled when either the handle is cancelled or
    /// the app shuts down.
    ///
    /// This preserves the original `CancellableTask` behavior: cancellation
    /// stops the future by dropping it. For protocols that need async cleanup,
    /// use [`Self::spawn_cancellable_with_token`].
    pub fn spawn_cancellable<F>(&self, future: F) -> CancellableTask<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.debug_assert_matches_ambient();
        CancellableTask::spawn_linked(&self.runtime, &self.shutdown_token, future)
    }

    /// Spawn a long-lived task and pass it a cancellation token.
    ///
    /// The returned token is a child of the app-shutdown token. Cancelling the
    /// task handle or exiting the app signals the token; the future decides how
    /// to finish, which lets transports send graceful close frames or drain
    /// in-flight messages.
    pub fn spawn_cancellable_with_token<F, Fut>(&self, factory: F) -> CancellableTask<Fut::Output>
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future + Send + 'static,
        Fut::Output: Send + 'static,
    {
        self.debug_assert_matches_ambient();
        CancellableTask::spawn_linked_with_token(&self.runtime, &self.shutdown_token, factory)
    }

    /// Set the ambient tokio runtime context for the calling thread until the
    /// returned guard is dropped.
    ///
    /// Use this inside synchronous code (lifecycle callbacks, reconciler
    /// dispatch, test-harness pumps) that wants bare `tokio::spawn` or other
    /// runtime-aware tokio APIs to find a runtime. Nested enters stack LIFO and
    /// restore the prior context on drop.
    #[inline]
    pub fn enter(&self) -> tokio::runtime::EnterGuard<'_> {
        self.runtime.enter()
    }
}

/// A future that gets spawned on the held runtime when this wrapper is
/// dropped.
///
/// Use this to express "fire async cleanup at teardown" as an owned value
/// rather than logic inside `Lifecycle::on_unmount`. Dropping the wrapper —
/// whether via `on_unmount` clearing it or via `&mut self` mutation that
/// replaces it — spawns the stored future on the captured handle. The future
/// is detached: there is no `JoinHandle`, no cancellation hook.
///
/// # Example
///
/// ```ignore
/// // At mount:
/// self.close_on_drop = Some(ctx.runtime_context()
///     .spawn_detached_on_drop({
///         let ds = self.data_source.clone();
///         let session_id = session_id.clone();
///         async move {
///             let _ = ds.close_session(&session_id).await;
///         }
///     }));
///
/// // At unmount (or on `&mut self` mutation):
/// self.close_on_drop = None; // spawns the close-session future
/// ```
pub struct SpawnOnDrop {
    runtime: tokio::runtime::Handle,
    future: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'static>>>,
    /// Cloned from [`RuntimeContext::cleanup_in_flight`]. The counter is
    /// incremented when the future is spawned (in `Drop`) and decremented
    /// when the spawned task completes, so test harness drains can
    /// observe quiescence.
    cleanup_in_flight: Arc<AtomicUsize>,
}

impl SpawnOnDrop {
    /// Disarm the wrapper without spawning. Use this when the cleanup is no
    /// longer needed (e.g., the resource was already torn down synchronously).
    #[inline]
    pub fn disarm(mut self) {
        self.future = None;
    }
}

impl Drop for SpawnOnDrop {
    fn drop(&mut self) {
        if let Some(future) = self.future.take() {
            let counter = self.cleanup_in_flight.clone();
            counter.fetch_add(1, Ordering::Release);
            self.runtime.spawn(async move {
                future.await;
                counter.fetch_sub(1, Ordering::Release);
            });
        }
    }
}

impl RuntimeContext {
    /// Wrap a future in a [`SpawnOnDrop`] that spawns it on this runtime's
    /// handle when the wrapper drops. Useful for graceful protocol close at
    /// element teardown without writing logic in `on_unmount`.
    ///
    /// The spawned future participates in
    /// [`Self::in_flight_cleanup_count`] tracking so test harness drains
    /// can wait for it to complete.
    #[inline]
    pub fn spawn_detached_on_drop<F>(&self, future: F) -> SpawnOnDrop
    where
        F: Future<Output = ()> + Send + 'static,
    {
        // Identity check happens at the actual spawn moment (in
        // `SpawnOnDrop::drop`) rather than here — the wrapper may move
        // between threads / contexts before it drops, and that's
        // legitimate.
        SpawnOnDrop {
            runtime: self.runtime.clone(),
            future: Some(Box::pin(future)),
            cleanup_in_flight: self.cleanup_in_flight.clone(),
        }
    }
}
