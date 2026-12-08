//! A window's host outbox (host-seam note §3.2): the requests its app code
//! started, until the window's hand-off takes them.
//!
//! On `crate::cells::sync`, so `tests/loom_cells.rs` compiles this file
//! against loom's lock and atomics and models it as the producer of the
//! hand-off's take (F-701). It names nothing else of the crate.

use std::fmt;
use std::sync::PoisonError;

use kui_types::host::{Ask, HostError, HostJob, HostRequest, Ticket};

use crate::cells::sync::{AtomicBool, Mutex, MutexGuard, Ordering};

/// A window's queue of the requests its app code started, until the
/// window's hand-off takes them. See [`crate::host`].
///
/// A short lock that only the window's own thread takes in practice,
/// plus a relaxed flag set while jobs wait. A cancel whose request still
/// waits here removes it ([`HostJob::queue_into`]), so a request started
/// and superseded, cancelled or dropped within one step never leaves.
pub struct HostOutbox {
    queue: Mutex<Queue>,
    /// Whether jobs wait: stored under the lock by every push and take,
    /// read without it by the hand-off's check.
    waiting: AtomicBool,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<HostJob>,
    closed: bool,
}

impl Default for HostOutbox {
    fn default() -> Self {
        Self::new()
    }
}

impl HostOutbox {
    /// An open, empty outbox. It allocates nothing until its first job.
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            waiting: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `push` on the queue, unless the outbox has closed: then `push`
    /// is not called (no job is made, so no sink answers), and false.
    /// `push` returns a job a cancel took out ([`HostJob::queue_into`]),
    /// which drops here, past the lock.
    pub(crate) fn push_with(
        &self,
        push: impl FnOnce(&mut Vec<HostJob>) -> Option<HostJob>,
    ) -> bool {
        let removed = {
            let mut queue = self.lock();
            if queue.closed {
                return false;
            }
            let removed = push(&mut queue.jobs);
            self.waiting
                .store(!queue.jobs.is_empty(), Ordering::Relaxed);
            removed
        };
        drop(removed);
        true
    }

    /// Queue `request` with no reply: nobody waits for its answer, and
    /// an error is the executor's to log. Returns its ticket, or `None`
    /// once the outbox has closed (the request drops here).
    pub fn send<A: Ask>(&self, request: A) -> Option<Ticket> {
        let job = HostJob::new(HostRequest::from_ask(request), None);
        let ticket = job.ticket;
        self.push_with(|jobs| job.queue_into(jobs))
            .then_some(ticket)
    }

    /// Whether jobs wait: the hand-off's check, one relaxed load. A push
    /// from another thread may be seen a hand-off late; the window's own
    /// pushes never are.
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::Relaxed)
    }

    /// The hand-off's take: move every waiting job, in order, to the end
    /// of `jobs`. Into an empty `jobs` it swaps the two buffers, so a
    /// hand-off that passes back the buffer of its last take, emptied,
    /// keeps both capacities and allocates nothing once warm. Returns how
    /// many it moved.
    pub fn take_into(&self, jobs: &mut Vec<HostJob>) -> usize {
        let mut queue = self.lock();
        self.waiting.store(false, Ordering::Relaxed);
        let moved = queue.jobs.len();
        if jobs.is_empty() {
            std::mem::swap(&mut queue.jobs, jobs);
        } else {
            jobs.append(&mut queue.jobs);
        }
        moved
    }

    /// Close the outbox, as its window's host ends (after its last
    /// hand-off, or as its `Phases` drop): later starts are refused
    /// `HostRefused::Closed`, and each job still waiting answers
    /// [`HostError::Closed`] (it was never sent), past the lock.
    pub fn close(&self) {
        let jobs = {
            let mut queue = self.lock();
            queue.closed = true;
            self.waiting.store(false, Ordering::Relaxed);
            std::mem::take(&mut queue.jobs)
        };
        answer_closed(jobs);
    }

    /// Whether it has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

/// Answer each of `jobs` [`HostError::Closed`]: they were never sent.
fn answer_closed(jobs: Vec<HostJob>) {
    for job in jobs {
        job.answer(Err(HostError::Closed));
    }
}

impl Drop for HostOutbox {
    /// The last holder has gone (the window and its calls): the jobs left
    /// were never sent, and answer `Closed`.
    fn drop(&mut self) {
        let queue = self.queue.get_mut().unwrap_or_else(PoisonError::into_inner);
        answer_closed(std::mem::take(&mut queue.jobs));
    }
}

impl fmt::Debug for HostOutbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostOutbox")
            .field("waiting", &self.is_waiting())
            .finish_non_exhaustive()
    }
}
