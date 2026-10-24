//! A pause point for real tile completions that internal benchmarks reuse for
//! every publication.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use tokio::sync::Notify;

use super::TableDataError;

/// Nothing is gated; the benchmark may arm the gate.
const IDLE: u8 = 0;
/// The next completion that reaches validation pauses there.
const ARMED: u8 = 1;
/// The worker claimed a completion and pauses before its next turn.
const TRIGGERED: u8 = 2;
/// The worker is paused immediately before completion validation.
const ENTERED: u8 = 3;
/// The benchmark released the paused completion.
const RELEASED: u8 = 4;
/// The released completion finished its production transaction.
const COMPLETED: u8 = 5;
/// The gated completion ended before it finished its transaction.
const ABANDONED: u8 = 6;
/// The worker exited. Terminal.
const CLOSED: u8 = 7;

struct GateState {
    phase: AtomicU8,
    /// Wakes the benchmark after the worker enters, completes, abandons or
    /// exits.
    to_bench: Notify,
    /// Wakes the paused worker after the benchmark releases it.
    to_worker: Notify,
}

impl GateState {
    fn settle(&self, phase: u8) {
        self.phase.store(phase, Ordering::Release);
        self.to_bench.notify_waiters();
    }

    async fn wait_while(&self, pending: fn(u8) -> bool) -> u8 {
        loop {
            let changed = self.to_bench.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let phase = self.phase.load(Ordering::Acquire);
            if !pending(phase) {
                return phase;
            }
            changed.await;
        }
    }
}

/// Allocate a source's gate, with the benchmark's and the worker's handles.
pub(super) fn completion_gate() -> (TileCompletionGate, WorkerCompletionGate) {
    let state = Arc::new(GateState {
        phase: AtomicU8::new(IDLE),
        to_bench: Notify::new(),
        to_worker: Notify::new(),
    });
    (
        TileCompletionGate {
            state: Arc::clone(&state),
        },
        WorkerCompletionGate { state },
    )
}

/// A pause point for real tiled-loader completions, allocated once with its
/// source and reused by every completion it holds.
///
/// This type exists only for internal benchmarks. Like
/// [`PreparedTileCompletion`](super::PreparedTileCompletion), it holds the
/// worker immediately before completion validation and, once released, lets
/// the unchanged production transaction run. Unlike it, it makes no channel
/// per completion: a channel's last reference drops on whichever of the
/// waiting thread and the tile worker finishes with it last, so a thread that
/// measured its own frees would count that free in some runs and not others.
#[derive(Clone)]
pub struct TileCompletionGate {
    state: Arc<GateState>,
}

impl TileCompletionGate {
    /// Hold the next real loader completion that reaches validation.
    ///
    /// Arm the gate before the loader may respond. One completion is held at a
    /// time: arming again before the held one completes is `WouldBlock`.
    pub fn arm(&self) -> Result<(), TableDataError> {
        let mut phase = self.state.phase.load(Ordering::Acquire);
        loop {
            match phase {
                IDLE | COMPLETED | ABANDONED => {}
                CLOSED => return Err(TableDataError::invalid("tiled source worker is closed")),
                _ => {
                    return Err(TableDataError::would_block(
                        "the tile completion gate already holds a completion",
                    ));
                }
            }
            match self.state.phase.compare_exchange(
                phase,
                ARMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(current) => phase = current,
            }
        }
    }

    /// Wait until the worker holds the armed completion before validation.
    pub async fn wait_until_prepared(&self) -> Result<(), TableDataError> {
        match self
            .state
            .wait_while(|phase| matches!(phase, ARMED | TRIGGERED))
            .await
        {
            ENTERED => Ok(()),
            CLOSED => Err(TableDataError::invalid("tiled source worker is closed")),
            ABANDONED => Err(TableDataError::invalid(
                "gated tiled completion ended before validation",
            )),
            _ => Err(TableDataError::invalid(
                "the tile completion gate is not armed",
            )),
        }
    }

    /// Release the held completion into the unchanged production transaction
    /// and wait until the worker completes it.
    pub async fn publish_and_wait(&self) -> Result<(), TableDataError> {
        self.state
            .phase
            .compare_exchange(ENTERED, RELEASED, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                TableDataError::invalid("the tile completion gate holds no prepared completion")
            })?;
        self.state.to_worker.notify_waiters();
        match self.state.wait_while(|phase| phase == RELEASED).await {
            COMPLETED => Ok(()),
            CLOSED => Err(TableDataError::invalid("tiled source worker is closed")),
            _ => Err(TableDataError::invalid(
                "gated tiled completion ended before publication",
            )),
        }
    }
}

/// The tile worker's handle to its source's gate.
///
/// Dropped with the worker, it closes the gate, so a benchmark never waits on
/// a worker that has exited.
pub(super) struct WorkerCompletionGate {
    state: Arc<GateState>,
}

impl WorkerCompletionGate {
    /// Claim the armed gate for a completion that reached validation.
    pub(super) fn trigger(&self) -> Option<GateCompletionSignal> {
        if self.state.phase.load(Ordering::Relaxed) != ARMED {
            return None;
        }
        self.state
            .phase
            .compare_exchange(ARMED, TRIGGERED, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| GateCompletionSignal {
                state: Some(Arc::clone(&self.state)),
            })
    }

    /// Whether a claimed completion waits to pause before the worker's next
    /// turn. Only this worker leaves `TRIGGERED`, so it reads its own store.
    pub(super) fn is_triggered(&self) -> bool {
        self.state.phase.load(Ordering::Relaxed) == TRIGGERED
    }

    /// Pause the worker until the benchmark releases the claimed completion.
    pub(super) async fn enter_and_wait_for_release(&self) {
        if self
            .state
            .phase
            .compare_exchange(TRIGGERED, ENTERED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.state.to_bench.notify_waiters();
        loop {
            let released = self.state.to_worker.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self.state.phase.load(Ordering::Acquire) != ENTERED {
                return;
            }
            released.await;
        }
    }
}

impl Drop for WorkerCompletionGate {
    fn drop(&mut self) {
        self.state.settle(CLOSED);
    }
}

/// Carried by the completion that passed the gate, to report its end: finished
/// through [`Self::complete`], or abandoned when dropped unfinished.
pub(super) struct GateCompletionSignal {
    state: Option<Arc<GateState>>,
}

impl GateCompletionSignal {
    pub(super) fn complete(mut self) {
        if let Some(state) = self.state.take() {
            state.settle(COMPLETED);
        }
    }
}

impl Drop for GateCompletionSignal {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            state.settle(ABANDONED);
        }
    }
}
