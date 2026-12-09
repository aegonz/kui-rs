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
//! consumer a wake only when it was clear; the consumer clears it when a
//! pop finds the queue empty (or takes every job), and a consumer not yet
//! started when [`JobQueue::holds_request`] finds no request (a cancel
//! took it out). So while the consumer is still
//! popping, a push owes nothing (the consumer will reach it), and a push
//! after the pop that found the queue empty owes the wake. A lock-free
//! [`JobQueue::is_queued`] lets a consumer skip an idle queue: a push it
//! missed owes a wake of its own.
//!
//! **A cancel that missed its request owes no wake** (amended 2026-12-08):
//! it is queued without setting the latch, since no executor can end most
//! work already running (an open URL is LaunchServices' once handed over).
//! It waits, inert, for the next pass that comes for a request, or for the
//! close. A panel's cancel is the exception: the process executor closes
//! a panel as it shows, so that cancel is marked (`Cancel`'s `wakes`) and
//! owes the wake like a request.
//!
//! **Closed** ([`JobQueue::close`], at the run's end or a window's): every
//! later push answers `Closed`, past the lock, and what waited is handed
//! to the closer. Nothing is left in a queue no consumer reads. A pop reads
//! the close under the same lock ([`JobQueue::serve`] ends on it), so a
//! consumer that pops after the close always sees it, with no flag of its
//! own to publish.
//!
//! **Sealed** ([`JobQueue::seal`], the worker's drain at exit): pushes are
//! refused as on a closed queue, but what waits stays for the consumer,
//! whose serve ends once a pop finds the queue empty. A cancel still takes
//! its request out of a sealed queue (and goes no further), so a request
//! its requester gave up on during the drain does not run. A close after
//! the seal hands the rest to the closer.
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

use kui_types::host::{HostError, HostJob, HostRequest};

/// Jobs waiting for their executor, and whether its wake is owed.
#[derive(Debug, Default)]
pub(crate) struct JobQueue {
    waiting: Mutex<Waiting>,
    /// Set by the push that owes the wake; cleared by the pop that finds
    /// the queue empty, by a take or a close, and by `holds_request` when
    /// no request waits; all under the lock.
    queued: AtomicBool,
}

/// What the lock guards.
#[derive(Debug, Default)]
struct Waiting {
    jobs: VecDeque<HostJob>,
    /// Sealed or closed: no push is queued, and a pop that finds no job
    /// finds the end.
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
    /// owes the consumer its wake: the job was queued, it owes one
    /// ([`HostJob::owes_wake`]: a request, or a panel's cancel; any other
    /// cancel that missed its request owes none), and the latch was
    /// clear. A request a cancel removed is dropped past the lock (it was
    /// forgotten, so it answers nothing). Once the queue is sealed or
    /// closed, `job` answers `Closed`, past the lock, unless it is a cancel:
    /// a cancel still takes its request out, if it waits, and is dropped.
    pub(crate) fn push(&self, job: HostJob) -> bool {
        let mut waiting = self.lock();
        if waiting.closed {
            let removed = match job.request {
                HostRequest::Cancel { ticket, .. } => {
                    let at = waiting.jobs.iter().position(|held| held.ticket == ticket);
                    at.and_then(|at| waiting.jobs.remove(at))
                }
                _ => None,
            };
            drop(waiting);
            if let Some(mut removed) = removed {
                removed.forget();
            }
            job.answer(Err(HostError::Closed));
            return false;
        }
        let wakes = job.owes_wake();
        let removed = job.queue_into(&mut waiting.jobs);
        // A cancel that took its request out finds the latch that request
        // set (only an empty pop or a take clears it, under this lock), so
        // it owes no wake: nothing of it was queued.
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

    /// Seal the queue: every later push answers `Closed` (a cancel still
    /// takes its request out), and what waits stays for the consumer, whose
    /// serve ends once a pop finds the queue empty. Returns whether a
    /// request (not a cancel) waits: the consumer's last pop may still be
    /// running, and a cancel may have emptied the queue with its latch set,
    /// so the latch does not tell.
    pub(crate) fn seal(&self) -> bool {
        let mut waiting = self.lock();
        waiting.closed = true;
        Self::any_request(&waiting)
    }

    /// Whether a request (not a cancel) waits, read under the lock; when
    /// none does, clear the latch, as a pop that found the queue empty
    /// would: a cancel took out the request that set it. For a consumer
    /// that starts only for a request (the worker's thread, made when one
    /// waits). A push after this owes the wake again.
    pub(crate) fn holds_request(&self) -> bool {
        let waiting = self.lock();
        let holds = Self::any_request(&waiting);
        if !holds {
            self.queued.store(false, Ordering::SeqCst);
        }
        holds
    }

    fn any_request(waiting: &Waiting) -> bool {
        waiting.jobs.iter().any(|job| !job.is_cancel())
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

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::{Arc, Mutex};

    use kui_types::host::{Activate, Executor, HostReply, ReplySink, Ticket};

    use super::*;

    type Log = Arc<Mutex<Vec<(Ticket, Result<(), HostError>)>>>;

    struct Record(Ticket, Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.1.lock().unwrap().push((self.0, result.map(drop)));
        }
    }

    fn request(log: &Log) -> HostJob {
        let mut job = HostJob::new(Activate.into(), None);
        job.reply = Some(Box::new(Record(job.ticket, Arc::clone(log))));
        job
    }

    fn cancel(ticket: Ticket) -> HostJob {
        HostJob::new(
            HostRequest::Cancel {
                ticket,
                on: Executor::Worker,
                wakes: false,
            },
            None,
        )
    }

    /// A panel's cancel ([`HostRequest::ends_while_running`]).
    fn waking_cancel(ticket: Ticket) -> HostJob {
        HostJob::new(
            HostRequest::Cancel {
                ticket,
                on: Executor::Main,
                wakes: true,
            },
            None,
        )
    }

    /// A panel's cancel that missed its request owes the wake, as a request
    /// does (the executor closes the panel showing); one that took its
    /// request out of the queue owes none (nothing was queued), and with
    /// the latch already set no push owes it again.
    #[test]
    fn a_panels_cancel_wakes_unless_it_took_its_request_out() {
        let log = Log::default();
        let queue = JobQueue::default();
        let shown = Ticket::next();
        assert!(queue.push(waking_cancel(shown)), "the panel shows: wake");
        assert!(queue.is_queued());
        assert!(queue.pop().is_some_and(|job| job.is_cancel()));
        assert!(queue.pop().is_none(), "the empty pop clears the latch");
        let waiting = request(&log);
        let ticket = waiting.ticket;
        assert!(queue.push(waiting));
        assert!(
            !queue.push(waking_cancel(ticket)),
            "it took its request out"
        );
        assert!(queue.pop().is_none(), "nothing queued");
        assert!(
            log.lock().unwrap().is_empty(),
            "the request answered nothing"
        );
        assert!(!queue.push(cancel(shown)), "an unmarked cancel owes none");
        assert!(queue.pop().is_some_and(|job| job.is_cancel()));
        assert!(queue.push(waking_cancel(shown)), "latch clear again: wake");
        assert!(
            !queue.push(waking_cancel(shown)),
            "latch set: no second wake"
        );
    }

    /// A sealed queue refuses a push (`Closed`), keeps what waits for the
    /// consumer, lets a cancel take its request out, and ends the serve
    /// once a pop finds it empty: no park.
    #[test]
    fn a_sealed_queue_serves_what_waits_then_ends() {
        let log = Log::default();
        let queue = JobQueue::default();
        let (a, b) = (request(&log), request(&log));
        let (ta, tb) = (a.ticket, b.ticket);
        assert!(queue.push(a), "a wake owed");
        assert!(!queue.push(b));
        assert!(queue.seal(), "a request waits");
        let late = request(&log);
        let tl = late.ticket;
        assert!(!queue.push(late));
        assert!(!queue.push(cancel(tb)), "a cancel owes nothing");
        let mut ran = Vec::new();
        queue.serve(
            |job| {
                ran.push(job.ticket);
                job.answer(Ok(HostReply::Done));
            },
            || panic!("a sealed queue never parks its consumer"),
        );
        assert_eq!(ran, [ta], "b was cancelled; the serve ended");
        assert_eq!(
            *log.lock().unwrap(),
            [(tl, Err(HostError::Closed)), (ta, Ok(()))],
            "the late push answered Closed; b answered nothing"
        );
        assert!(!queue.seal(), "nothing waits any more");
    }

    /// A close after a seal hands the rest to the closer.
    #[test]
    fn a_close_after_a_seal_takes_the_rest() {
        let log = Log::default();
        let queue = JobQueue::default();
        assert!(queue.push(request(&log)));
        assert!(queue.seal());
        let mut rest = Vec::new();
        assert_eq!(queue.close(&mut rest), 1);
        assert!(queue.pop().is_none());
        drop(rest);
        assert_eq!(log.lock().unwrap()[0].1, Err(HostError::Lost));
    }

    /// A cancel that takes out the one request waiting leaves the latch set
    /// (a consumer already woken still pops, and finds nothing); the
    /// queue then holds no request: `holds_request` clears the latch, so
    /// the next request owes its wake again, and a seal reports that no
    /// request waits. An inert cancel left behind is no request either.
    #[test]
    fn a_cancelled_request_leaves_no_request_held() {
        let log = Log::default();
        let queue = JobQueue::default();
        let a = request(&log);
        let ta = a.ticket;
        assert!(queue.push(a));
        assert!(!queue.push(cancel(ta)), "a cancel owes nothing");
        assert!(queue.is_queued(), "the latch is still set");
        assert!(!queue.push(cancel(Ticket::next())), "an inert cancel");
        assert!(!queue.holds_request(), "only a cancel waits");
        assert!(!queue.is_queued(), "cleared");
        let b = request(&log);
        assert!(queue.push(b), "the next request owes its wake");
        assert!(queue.holds_request());
        assert!(queue.is_queued(), "kept while a request waits");
        let mut taken = Vec::new();
        queue.take(&mut taken);
        drop(taken);
        assert!(!queue.push(cancel(Ticket::next())));
        assert!(!queue.seal(), "a cancel is no request");
        assert!(log.lock().unwrap().iter().all(|(ticket, _)| *ticket != ta));
    }
}
