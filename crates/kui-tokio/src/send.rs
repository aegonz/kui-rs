//! `Sender`: a task's async send into a window's inbox (k-design §2.2, R5).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use kui_core::inbox::{Closed, InboxTx, Merge, Never, TryPushError};

/// A task's end of one window inbox: the inbox's non-blocking pushes, and
/// an async send that parks the task, never a thread, while the inbox is
/// full.
///
/// One producer task an inbox: then at most one waker waits on it, within
/// the inbox's preallocated waiters.
///
/// A send never calls the inbox's blocking `push`: a full inbox parks the
/// task through the inbox's space waker, which the window's next drain
/// wakes (on the UI thread, past the inbox's lock), or the inbox's drop
/// (then the send gets its event back as [`Closed`]).
pub struct Sender<T, M = Never> {
    tx: InboxTx<T, M>,
    /// Whether the inbox's spare holds an event a `*_with` send had refused
    /// (the spare is otherwise an applied payload, which [`Self::retry`]
    /// must not push again).
    refused: bool,
}

impl<T: Send, M: Merge<T>> Sender<T, M> {
    /// Wrap a window inbox's producer end.
    pub const fn new(tx: InboxTx<T, M>) -> Self {
        Self { tx, refused: false }
    }

    /// Push `event` without waiting (the inbox's `try_push`).
    pub fn try_send(&self, event: T) -> Result<(), TryPushError<T>> {
        self.tx.try_push(event)
    }

    /// Push an event filled in place without waiting (the inbox's
    /// `try_push_with`). On a refusal the filled event stays this sender's
    /// spare, for [`Self::retry`]; a later `*_with` send fills it again. A
    /// fill that panics leaves nothing refused.
    pub fn try_send_with(&mut self, fill: impl FnOnce(&mut T)) -> Result<(), TryPushError<()>>
    where
        T: Default,
    {
        // Cleared before the fill: a fill that panics has used up the
        // refused event, and a retry must not push the default in its place.
        self.refused = false;
        let pushed = self.tx.try_push_with(fill);
        self.refused = pushed.is_err();
        pushed
    }

    /// Push again, unchanged, the event the last refused `*_with` send kept.
    /// With no refused event, nothing is pushed and this returns `Ok`.
    pub fn retry(&mut self) -> Result<(), TryPushError<()>>
    where
        T: Default,
    {
        if !self.refused {
            return Ok(());
        }
        self.try_send_with(|_| {})
    }

    /// Ready once the inbox has a free slot or has closed (`Err`); `Pending`
    /// registers the task, which the next drain wakes. Ready means a slot
    /// was free at the call: push with a `try_*` send, and poll again on a
    /// refusal. Call it after a `Full`: a merge may still take an event into
    /// a full inbox.
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<Result<(), Closed<()>>> {
        crate::off_frame_path();
        self.tx.poll_space(cx)
    }

    /// [`Self::poll_ready`] as a future. Cancel-safe: it takes nothing. It
    /// holds `&mut self`, so it is `Send` when `T` is (a `&Sender` would
    /// need `T: Sync`).
    pub const fn ready(&mut self) -> Ready<'_, T, M> {
        Ready { sender: self }
    }

    /// Push `event`, waiting while the inbox is full. Each try spends the
    /// task's tokio budget first, so a producer that pushes flat out yields
    /// its worker, and a send cancelled at that yield has delivered nothing.
    ///
    /// Not cancel-safe: dropped while it waits, the event drops with it.
    /// Inside a `select!`, wait with [`Self::ready`], then push with a
    /// `try_*` send.
    pub async fn send(&mut self, event: T) -> Result<(), Closed<T>> {
        crate::off_frame_path();
        let mut event = event;
        loop {
            tokio::task::coop::consume_budget().await;
            match self.tx.try_push(event) {
                Ok(()) => return Ok(()),
                Err(TryPushError::Closed(back)) => return Err(Closed(back)),
                Err(TryPushError::Full(back)) => {
                    event = back;
                    if self.ready().await.is_err() {
                        return Err(Closed(event));
                    }
                }
            }
        }
    }

    /// Push an event filled in place, waiting while the inbox is full; as
    /// [`Self::send`]. Cancel-safe once it has filled: dropped while it
    /// waits for space, the filled event stays this sender's spare, and
    /// [`Self::retry`] pushes it. `fill` runs at the first try, after the
    /// budget's yield, so a `send_with` dropped before that (unpolled, or at
    /// the yield) never runs it. Inside a `select!`, wait with
    /// [`Self::ready`], then push with [`Self::try_send_with`] and
    /// [`Self::retry`].
    pub async fn send_with(&mut self, fill: impl FnOnce(&mut T) + Send) -> Result<(), Closed<()>>
    where
        T: Default,
    {
        crate::off_frame_path();
        tokio::task::coop::consume_budget().await;
        let mut pushed = self.try_send_with(fill);
        loop {
            match pushed {
                Ok(()) => return Ok(()),
                Err(TryPushError::Closed(())) => return Err(Closed(())),
                Err(TryPushError::Full(())) => {
                    self.ready().await?;
                    tokio::task::coop::consume_budget().await;
                    pushed = self.retry();
                }
            }
        }
    }
}

impl<T, M> fmt::Debug for Sender<T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender").finish_non_exhaustive()
    }
}

/// [`Sender::ready`]'s future.
#[must_use = "futures do nothing unless polled"]
pub struct Ready<'a, T, M> {
    sender: &'a mut Sender<T, M>,
}

impl<T: Send, M: Merge<T>> Future for Ready<'_, T, M> {
    type Output = Result<(), Closed<()>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.sender.poll_ready(cx)
    }
}

impl<T, M> fmt::Debug for Ready<'_, T, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ready").finish_non_exhaustive()
    }
}
