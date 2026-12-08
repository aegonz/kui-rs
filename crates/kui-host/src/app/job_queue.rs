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
//! **A cancel that missed its request owes no wake** (amended 2026-12-08):
//! it is queued without setting the latch, since no B1b executor can end
//! work already running (an open URL is LaunchServices' once handed over).
//! It waits, inert, for the next pass that comes for a request, or for the
//! close. B5's panels, which a cancel can close while they show, wake for
//! their own cancels.
//!
//! **Closed** ([`JobQueue::close`], at the run's end or a window's): every
//! later push answers `Closed`, past the lock, and what waited is handed
//! to the closer. Nothing is left in a queue no consumer reads. A pop reads
//! the close under the same lock ([`JobQueue::serve`] ends on it), so a
//! consumer that pops after the close always sees it, with no flag of its
//! own to publish.
//!
//! The queue (a `VecDeque`: a pop takes the front in place) keeps its
//! buffer's capacity, so a steady stream of requests allocates nothing
//! here.
//!
//! The source is included by path in the loom models
//! (`tests/loom_host_jobs.rs`); under `cfg(all(test, loom))` it takes loom's
//! lock and atomics.

use std::collections::VecDeque;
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
    jobs: VecDeque<HostJob>,
    closed: bool,
}

/// What a consumer's pop found.
enum Next {
    /// The oldest job, out of the queue.
    Job(HostJob),
    /// Nothing waits; the latch is cleared.
    Empty,
    /// The queue has closed: nothing waits and nothing more comes.
    Closed,
}

impl JobQueue {
    /// Lock the jobs. Nothing panics while it is held (a push, a remove, a
    /// pop), so a poisoned lock holds a whole queue.
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `job` ([`HostJob::queue_into`]). Returns whether the caller
    /// owes the consumer its wake: the job was queued, it is not a cancel
    /// (a cancel that missed its request owes none), and the latch was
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
        let wakes = !job.is_cancel();
        let removed = job.queue_into(&mut waiting.jobs);
        let owed = wakes && !self.queued.swap(true, Ordering::SeqCst);
        drop(waiting);
        drop(removed);
        owed
    }

    /// The oldest job, or why there is none; an empty pop clears the
    /// latch.
    fn next(&self) -> Next {
        let mut waiting = self.lock();
        if let Some(job) = waiting.jobs.pop_front() {
            return Next::Job(job);
        }
        self.queued.store(false, Ordering::SeqCst);
        if waiting.closed {
            Next::Closed
        } else {
            Next::Empty
        }
    }

    /// Consumer: the oldest job, out of the queue as it is about to run.
    /// `None` when none waits (or the queue has closed), and then the latch
    /// is cleared: the next push owes the wake.
    pub(crate) fn pop(&self) -> Option<HostJob> {
        match self.next() {
            Next::Job(job) => Some(job),
            Next::Empty | Next::Closed => None,
        }
    }

    /// The worker's loop: pop the oldest job and `run` it; `park` when none
    /// waits (a push that owes the wake unparks), and return once the
    /// queue has closed, read under the pop's lock, so the close needs no
    /// flag of its own. A spurious unpark finds nothing and parks again.
    pub(crate) fn serve(&self, mut run: impl FnMut(HostJob), mut park: impl FnMut()) {
        loop {
            match self.next() {
                Next::Job(job) => run(job),
                Next::Empty => park(),
                Next::Closed => return,
            }
        }
    }

    /// Move every job waiting, in order, to the end of `into`, and clear
    /// the latch: for a consumer that answers them all at once (the fake
    /// host, a route with no services), or that moves them elsewhere.
    /// Returns how many it moved.
    pub(crate) fn take(&self, into: &mut Vec<HostJob>) -> usize {
        Self::move_out(&mut self.lock(), &self.queued, into)
    }

    /// Close the queue: every later push answers `Closed`, and a pop finds
    /// it closed. What waits moves to the end of `into`, in order, for the
    /// closer to answer or move past the lock. Returns how many moved.
    pub(crate) fn close(&self, into: &mut Vec<HostJob>) -> usize {
        let mut waiting = self.lock();
        waiting.closed = true;
        Self::move_out(&mut waiting, &self.queued, into)
    }

    fn move_out(waiting: &mut Waiting, queued: &AtomicBool, into: &mut Vec<HostJob>) -> usize {
        queued.store(false, Ordering::SeqCst);
        let moved = waiting.jobs.len();
        into.extend(waiting.jobs.drain(..));
        moved
    }

    /// Whether a wake is owed and no pop has yet found the queue empty.
    /// One load, no lock.
    pub(crate) fn is_queued(&self) -> bool {
        self.queued.load(Ordering::SeqCst)
    }
}
