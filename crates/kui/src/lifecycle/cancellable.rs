//! `CancellableTask` — a spawned task with cooperative cancellation.
//!
//! Split out of `lifecycle/mod.rs`. Public type re-exported by
//! `lifecycle/mod.rs`; external callers reach it via
//! `crate::lifecycle::CancellableTask`.

use std::future::Future;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// A spawned task with cancellation support.
///
/// `CancellableTask` wraps a tokio task with a [`CancellationToken`].
/// [`Self::spawn`] preserves KUI's fast cancellation behavior by dropping the
/// future when cancelled. [`Self::spawn_with_token`] passes the token into the
/// future so long-lived work can close gracefully.
///
/// # Cooperative Cancellation
///
/// For graceful cleanup, spawn with a token and select on it:
///
/// ```ignore
/// ctx.spawn_cancellable_with_token(|cancel| async move {
///     loop {
///         tokio::select! {
///             result = do_work() => { /* handle result */ }
///             _ = cancel.cancelled() => {
///                 close_transport().await;
///                 break;
///             }
///         }
///     }
/// });
/// ```
///
/// # Automatic Cleanup
///
/// When `CancellableTask` is dropped, it automatically signals cancellation.
/// Token-aware tasks can then complete gracefully when they next check the
/// cancellation state.
pub struct CancellableTask<T> {
    join_handle: Option<JoinHandle<Option<T>>>,
    cancel_token: CancellationToken,
}

impl<T: Send + 'static> CancellableTask<T> {
    /// Spawn a new cancellable task.
    ///
    /// The future is wrapped with cancellation support. When cancelled,
    /// the task returns `None` instead of the result.
    pub fn spawn<F>(runtime: &tokio::runtime::Handle, future: F) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        Self::spawn_raced_with_cancel_token(runtime, CancellationToken::new(), future)
    }

    /// Spawn a new cancellable task linked to a parent token.
    ///
    /// Cancelling the parent also cancels this task. This keeps mounted view
    /// tasks tied to app shutdown.
    pub fn spawn_linked<F>(
        runtime: &tokio::runtime::Handle,
        parent_token: &CancellationToken,
        future: F,
    ) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        Self::spawn_raced_with_cancel_token(runtime, parent_token.child_token(), future)
    }

    /// Spawn a new task and pass it a cancellation token.
    ///
    /// Unlike [`Self::spawn`], this does not race the future against the token.
    /// Cancellation only signals the token; the future controls how it shuts
    /// down. Use this for long-lived transports that need async cleanup.
    pub fn spawn_with_token<F, Fut>(runtime: &tokio::runtime::Handle, factory: F) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        Self::spawn_token_aware_with_cancel_token(runtime, CancellationToken::new(), factory)
    }

    /// Spawn a token-aware task linked to a parent token.
    pub fn spawn_linked_with_token<F, Fut>(
        runtime: &tokio::runtime::Handle,
        parent_token: &CancellationToken,
        factory: F,
    ) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        Self::spawn_token_aware_with_cancel_token(runtime, parent_token.child_token(), factory)
    }

    fn spawn_raced_with_cancel_token<F>(
        runtime: &tokio::runtime::Handle,
        cancel_token: CancellationToken,
        future: F,
    ) -> Self
    where
        F: Future<Output = T> + Send + 'static,
    {
        let token_for_task = cancel_token.clone();

        let join_handle = runtime.spawn(async move {
            tokio::select! {
                biased;
                _ = token_for_task.cancelled() => None,
                result = future => Some(result),
            }
        });

        Self {
            join_handle: Some(join_handle),
            cancel_token,
        }
    }

    fn spawn_token_aware_with_cancel_token<F, Fut>(
        runtime: &tokio::runtime::Handle,
        cancel_token: CancellationToken,
        factory: F,
    ) -> Self
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        let future = factory(cancel_token.clone());
        let join_handle = runtime.spawn(async move { Some(future.await) });

        Self {
            join_handle: Some(join_handle),
            cancel_token,
        }
    }

    /// Signal cancellation (non-blocking, cooperative).
    ///
    /// The task will complete when it next checks the cancellation state.
    /// This is idempotent - calling multiple times has no additional effect.
    #[inline]
    pub fn cancel(&self) {
        self.cancel_token.cancel();
    }

    /// Check if the task has been cancelled.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Check if the task has finished (either completed or cancelled).
    #[inline]
    pub fn is_finished(&self) -> bool {
        self.join_handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// Get the cancellation token for use in async code.
    ///
    /// Useful when you need to pass the token to nested tasks or
    /// check cancellation in complex async flows.
    #[inline]
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel_token.clone()
    }

    /// Wait for the task to complete, returning the result.
    ///
    /// Returns `Some(result)` if the task completed normally,
    /// or `None` if it was cancelled or already joined.
    pub async fn join(&mut self) -> Option<T> {
        let handle = self.join_handle.take()?;
        handle.await.unwrap_or_default()
    }

    /// Cancel the task and wait for clean shutdown with timeout.
    ///
    /// This is the recommended way to ensure tasks clean up properly.
    /// Returns the result if the task completed before timeout, or `None`.
    ///
    /// # Arguments
    ///
    /// * `timeout` - Maximum time to wait for the task to finish
    pub async fn shutdown(&mut self, timeout: Duration) -> Option<T> {
        self.cancel_token.cancel();
        let mut handle = self.join_handle.take()?;
        tokio::select! {
            result = &mut handle => result.unwrap_or_default(),
            _ = tokio::time::sleep(timeout) => {
                handle.abort();
                let _ = handle.await;
                None
            }
        }
    }
}

impl<T> Drop for CancellableTask<T> {
    fn drop(&mut self) {
        // Signal cancellation on drop. Token-aware tasks can use this to run
        // protocol cleanup before finishing.
        self.cancel_token.cancel();
        // Note: JoinHandle drop doesn't abort; token-aware tasks that ignore
        // cancellation will continue until runtime shutdown.
    }
}
