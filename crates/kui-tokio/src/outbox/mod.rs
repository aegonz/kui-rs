//! The outbox: the UI sends to a task without waiting, in two modes
//! (k-design §2.3, R2, R6, R13).
//!
//! - **Queue mode** ([`queue`]): bounded and in order, for orders and
//!   commands. A full, paused or closed queue refuses a send at once and
//!   gives its item back ([`Rejected`]), in the caller's own frame.
//! - **Newest mode** ([`newest`]): one slot where the newest value wins, for
//!   a subscription set, a chart's visible range or a map's viewport.
//!
//! The UI's ends have no `async` method and take no lock: a send is a few
//! atomics on memory the queue made once. The task's ends wait with poll
//! forms ([`QueueRx::poll_recv`], [`NewestRx::poll_changed`]) and their
//! futures, each of which asserts in debug that it is not polled on a
//! frame-path thread.
//!
//! | Edge | When full or busy | Drops | Blocks |
//! |---|---|---|---|
//! | `Queue` | [`Rejected::Full`] at once, counted | never: the item comes back | never |
//! | `Queue`, paused | [`Rejected::Paused`] at once | never | never |
//! | `Queue`, closed | [`Rejected::Closed`] at once | never | never |
//! | `Newest` | a set overwrites an unread value, counted | the older value, by design | never |
//!
//! **Waking the task.** A send publishes, then makes one read-modify-write of
//! the consumer's waker word. Only the first send after the consumer parks
//! wakes it, so a frame's sends need at most one tokio wake per consumer. That
//! wake is tokio's injection lock, plus an unpark syscall when the worker
//! sleeps. On the UI thread, while the host's loop is in a frame, the send
//! does not make it. It hands the waker to the thread's deferral
//! (`kui_types::wake_defer`, F-497), and the loop wakes it off the frame:
//! inside the paced present's hold when there is room, else after the
//! present call. So a send takes no lock and makes no syscall, and the
//! consumer starts later by the rest of the frame's work. A handle made with
//! `direct_wake` ([`Queue::direct_wake`], [`Newest::direct_wake`]) wakes at
//! once instead, for a request whose start is the latency that matters (an
//! order, a cancel). On a quiet machine that costs its frame p99 3.5 to
//! 5.3 µs and at most 48.5 µs. Elsewhere (a runtime's worker, a thread with no
//! loop) every wake is made at once.

mod newest;
mod queue;
mod waker;

pub use newest::{Changed, Newest, NewestRx, newest};
pub use queue::{Queue, QueueRx, queue};

use std::fmt;

/// Why a [`Queue`] send did not land: the item comes back.
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected<T> {
    /// Every slot holds an item the task has not taken.
    Full(T),
    /// The task paused the queue (a link that is not live).
    Paused(T),
    /// The task's end has closed.
    Closed(T),
}

impl<T> Rejected<T> {
    /// The item the send gave back.
    pub fn into_inner(self) -> T {
        match self {
            Self::Full(item) | Self::Paused(item) | Self::Closed(item) => item,
        }
    }
}

impl<T> fmt::Display for Rejected<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full(_) => "the queue is full",
            Self::Paused(_) => "the queue is paused",
            Self::Closed(_) => "the task's end of the queue has closed",
        })
    }
}

impl<T: fmt::Debug> std::error::Error for Rejected<T> {}

/// The reader's end of a [`Newest`] slot has closed: the value comes back.
#[derive(Debug, PartialEq, Eq)]
pub struct Closed<T>(pub T);

impl<T> fmt::Display for Closed<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the task's end has closed")
    }
}

impl<T: fmt::Debug> std::error::Error for Closed<T> {}
