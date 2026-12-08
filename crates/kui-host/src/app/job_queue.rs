//! A queue of request jobs with a latch (host-seam note §3.2): the one
//! shape behind the window cell's job field, the process queue and the
//! worker's queue.
//!
//! A producer pushes under a short lock and learns whether it owes the
//! consumer a wake: only the push that turns the latch from clean to dirty
//! does. The consumer clears the latch before it locks and takes, so a push
//! its take missed sets the latch again and wakes it, and a push its take
//! saw finds the latch it cleared set again at worst (one spare wake that
//! takes nothing). A cancel whose request still waits is applied at the
//! push ([`HostJob::queue_into`]): the request leaves unanswered, the
//! cancel is not queued, and no wake is owed.
//!
//! The take swaps buffers: a consumer that passes back its emptied buffer
//! keeps both capacities, so a steady stream of requests allocates nothing
//! here.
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

use kui_types::host::HostJob;

/// Jobs waiting for their executor, and whether its wake is owed.
#[derive(Debug, Default)]
pub(crate) struct JobQueue {
    jobs: Mutex<Vec<HostJob>>,
    /// Set by the push that owes the wake, cleared by the take.
    queued: AtomicBool,
}

impl JobQueue {
    /// Lock the jobs. Nothing panics while it is held (a push, a remove, a
    /// swap), so a poisoned lock holds a whole queue.
    fn lock(&self) -> MutexGuard<'_, Vec<HostJob>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job` ([`HostJob::queue_into`]). Returns whether the caller
    /// owes the consumer its wake: the job was queued and the latch was
    /// clean. A request a cancel removed is dropped past the lock (it was
    /// forgotten, so it answers nothing).
    pub(crate) fn push(&self, job: HostJob) -> bool {
        // The guard drops at the end of this statement.
        let removed = job.queue_into(&mut self.lock());
        if removed.is_some() {
            drop(removed);
            return false;
        }
        // SeqCst, with the take's store: a take that missed this push is
        // ordered before the push by the lock, so this swap sees the latch
        // it cleared and the wake is owed.
        !self.queued.swap(true, Ordering::SeqCst)
    }

    /// Consumer: re-arm, then move every job queued so far, in order, to the
    /// end of `into`. Into an empty `into` it swaps the buffers. Returns how
    /// many it moved.
    pub(crate) fn take(&self, into: &mut Vec<HostJob>) -> usize {
        self.queued.store(false, Ordering::SeqCst);
        let mut jobs = self.lock();
        let moved = jobs.len();
        if into.is_empty() {
            std::mem::swap(&mut *jobs, into);
        } else {
            into.append(&mut jobs);
        }
        moved
    }

    /// Whether a wake is owed and not yet answered by a take. One load.
    pub(crate) fn is_queued(&self) -> bool {
        self.queued.load(Ordering::SeqCst)
    }
}
