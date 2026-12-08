//! A queue of request jobs with a latch (host-seam note §3.2): the one
//! shape behind the window cell's job field, the process queue and the
//! worker's queue.
//!
//! **A job leaves only to run.** The consumer pops one job at a time, as
//! it is about to run it, so a job waiting behind a running one is still
//! queued, and a cancel pushed meanwhile reaches it: a cancel whose request
//! still waits is applied at the push ([`HostJob::queue_into`]), the
//! request leaves unanswered, the cancel is not queued, and no wake is
//! owed. Only a cancel for a job already running goes on to its executor.
//!
//! **The latch** changes only under the lock. A push sets it and owes the
//! consumer a wake only when it was clear; the consumer clears it only
//! when a pop finds the queue empty. So while the consumer is still
//! popping, a push owes nothing (the consumer will reach it), and a push
//! after the pop that found the queue empty owes the wake. A lock-free
//! [`JobQueue::is_queued`] lets a consumer skip an idle queue: a push it
//! missed owes a wake of its own.
//!
//! **Closed** ([`JobQueue::close`], at the run's end or a window's): every
//! later push answers `Closed`, past the lock, and what waited is handed
//! to the closer. Nothing is left in a queue no consumer reads.
//!
//! The queue keeps its buffer's capacity, so a steady stream of requests
//! allocates nothing here.
//!
//! The source is included by path in the loom models
//! (`tests/loom_host_jobs.rs`); under `cfg(all(test, loom))` it takes loom's
//! lock and atomics.

use std::sync::PoisonError;

#[cfg(all(test, loom))]
use loom::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
#[cfg(not(all(test, loom)))]
use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};

use kui_types::host::{HostError, HostJob};

/// Jobs waiting for their executor, and whether its wake is owed.
#[derive(Debug, Default)]
pub(crate) struct JobQueue {
    waiting: Mutex<Waiting>,
    /// Set by the push that owes the wake, cleared by the pop that finds
    /// the queue empty; both under the lock.
    queued: AtomicBool,
}

/// What the lock guards.
#[derive(Debug, Default)]
struct Waiting {
    jobs: Vec<HostJob>,
    closed: bool,
}

impl JobQueue {
    /// Lock the jobs. Nothing panics while it is held (a push, a remove, a
    /// swap), so a poisoned lock holds a whole queue.
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job` ([`HostJob::queue_into`]). Returns whether the caller
    /// owes the consumer its wake: the job was queued and the latch was
    /// clear. A request a cancel removed is dropped past the lock (it was
    /// forgotten, so it answers nothing). Once the queue is closed, `job`
    /// answers `Closed`, past the lock.
    pub(crate) fn push(&self, job: HostJob) -> bool {
        let mut waiting = self.lock();
        if waiting.closed {
            drop(waiting);
            job.answer(Err(HostError::Closed));
            return false;
        }
        let removed = job.queue_into(&mut waiting.jobs);
        let owed = removed.is_none() && !self.queued.swap(true, Ordering::SeqCst);
        drop(waiting);
        drop(removed);
        owed
    }

    /// Consumer: the oldest job, out of the queue as it is about to run.
    /// `None` when none waits, and then the latch is cleared: the next
    /// push owes the wake.
    pub(crate) fn pop(&self) -> Option<HostJob> {
        let mut waiting = self.lock();
        if waiting.jobs.is_empty() {
            self.queued.store(false, Ordering::SeqCst);
            return None;
        }
        // A short queue: the front's shift is a few moves.
        Some(waiting.jobs.remove(0))
    }

    /// Move every job waiting, in order, to the end of `into`, and clear
    /// the latch: for a consumer that answers them all at once (the fake
    /// host, a route with no services), or that moves them elsewhere.
    /// Into an empty `into` it swaps the buffers. Returns how many it
    /// moved.
    pub(crate) fn take(&self, into: &mut Vec<HostJob>) -> usize {
        Self::move_out(&mut self.lock(), &self.queued, into)
    }

    /// Close the queue: every later push answers `Closed`. What waits
    /// moves to the end of `into`, in order, for the closer to answer or
    /// move past the lock. Returns how many moved.
    pub(crate) fn close(&self, into: &mut Vec<HostJob>) -> usize {
        let mut waiting = self.lock();
        waiting.closed = true;
        Self::move_out(&mut waiting, &self.queued, into)
    }

    fn move_out(waiting: &mut Waiting, queued: &AtomicBool, into: &mut Vec<HostJob>) -> usize {
        queued.store(false, Ordering::SeqCst);
        let moved = waiting.jobs.len();
        if into.is_empty() {
            std::mem::swap(&mut waiting.jobs, into);
        } else {
            into.append(&mut waiting.jobs);
        }
        moved
    }

    /// Whether a wake is owed and no pop has yet found the queue empty.
    /// One load, no lock.
    pub(crate) fn is_queued(&self) -> bool {
        self.queued.load(Ordering::SeqCst)
    }
}
