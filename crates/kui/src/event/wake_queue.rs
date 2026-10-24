//! Wake-only host commands (H01 cut 1, HOST-01).
//!
//! Every send enqueues, then wakes the winit host through its
//! `EventLoopProxy`, so a background task never waits for an unrelated OS
//! event before the host drains.
//!
//! Protocol (lost-wake safe):
//! - [`HostSender::send`] enqueues, then asks the wake latch for a wake. The
//!   latch lets one proxy wake through at a time; while one is pending,
//!   sends only enqueue.
//! - On each wake (`user_event`) the host calls [`HostReceiver::begin_drain`],
//!   which re-arms the latch, and only then drains with
//!   [`HostReceiver::try_next`].
//! - A command enqueued before the re-arm is drained by that drain. One
//!   enqueued after it finds the latch re-armed and wakes the host again.
//!   So the host never parks with a command queued and no wake pending.
//! - `about_to_wait` also drains, without touching the latch. A wake still
//!   pending then finds an empty queue, which is harmless.
//!
//! When the host exits, a command can still be admitted after its last
//! drain: a wake still pending holds later sends back from the closed
//! proxy, so they return `Ok`. Such commands are dropped with the host's
//! receiver, so a caller that awaits a reply learns at once that none will
//! come (`WindowError::ResponseDropped`), and every later send is refused.
//! Refusing admission from the moment the host decides to exit, and a reply
//! error of its own for it (HOST-14, cut 2), are out of scope.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::mpsc::error::TrySendError;

use super::channel::{BoundedEventReceiver, BoundedEventSender, plain_channel};

/// The host's event loop has exited, so no wake can be delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostClosed;

/// Wakes the host's event loop (implemented for winit's `EventLoopProxy`).
pub trait HostWaker: Send + Sync + 'static {
    /// Deliver one wake to the host.
    fn wake(&self) -> Result<(), HostClosed>;
}

/// Why a command was not admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSendError {
    /// The queue is full; the command was dropped.
    Full,
    /// The host has exited; nothing will drain the command.
    Closed,
}

struct WakeLatch {
    pending: AtomicBool,
    waker: Arc<dyn HostWaker>,
}

impl WakeLatch {
    fn request(&self) -> Result<(), HostClosed> {
        if self.pending.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.waker
            .wake()
            .inspect_err(|_| self.pending.store(false, Ordering::SeqCst))
    }

    fn rearm(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }
}

/// The sending half: admission plus a guaranteed host wake.
pub struct HostSender<T> {
    queue: BoundedEventSender<T>,
    latch: Arc<WakeLatch>,
}

impl<T> Clone for HostSender<T> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            latch: Arc::clone(&self.latch),
        }
    }
}

impl<T> std::fmt::Debug for HostSender<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSender")
            .field("queue", &self.queue)
            .finish_non_exhaustive()
    }
}

impl<T> HostSender<T> {
    /// Enqueue `command` and make sure the host will wake to drain it.
    pub fn send(&self, command: T) -> Result<(), HostSendError> {
        self.enqueue(command)?;
        self.wake()
    }

    /// The first half of [`Self::send`] (exposed for the protocol tests).
    #[doc(hidden)]
    pub fn enqueue(&self, command: T) -> Result<(), HostSendError> {
        self.queue.send(command).map_err(|error| match error {
            TrySendError::Full(_) => HostSendError::Full,
            TrySendError::Closed(_) => HostSendError::Closed,
        })
    }

    /// The second half of [`Self::send`]: a wake with nothing enqueued
    /// (exposed for the protocol tests). A window's UI thread also wakes the
    /// host with it as it ends.
    #[doc(hidden)]
    pub fn wake(&self) -> Result<(), HostSendError> {
        self.latch
            .request()
            .map_err(|HostClosed| HostSendError::Closed)
    }
}

/// The host's half.
pub struct HostReceiver<T> {
    queue: BoundedEventReceiver<T>,
    latch: Arc<WakeLatch>,
}

impl<T> HostReceiver<T> {
    /// Re-arm the wake latch; call on every host wake, before draining.
    pub fn begin_drain(&self) {
        self.latch.rearm();
    }

    /// The next queued command, if any.
    pub fn try_next(&mut self) -> Option<T> {
        self.queue.try_recv().ok()
    }
}

/// A bounded host command channel whose sends wake `waker`.
pub fn host_channel<T>(
    capacity: usize,
    waker: Arc<dyn HostWaker>,
) -> (HostSender<T>, HostReceiver<T>) {
    let (queue_tx, queue_rx) = plain_channel(capacity);
    let latch = Arc::new(WakeLatch {
        pending: AtomicBool::new(false),
        waker,
    });
    (
        HostSender {
            queue: queue_tx,
            latch: Arc::clone(&latch),
        },
        HostReceiver {
            queue: queue_rx,
            latch,
        },
    )
}

/// A waker for a channel that no winit host drains (test harnesses).
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHost;

#[cfg(feature = "testing")]
impl HostWaker for NoHost {
    fn wake(&self) -> Result<(), HostClosed> {
        Ok(())
    }
}
