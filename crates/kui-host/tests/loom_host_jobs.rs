//! loom models of the host seam's job queue (`src/app/job_queue.rs`): the
//! one shape behind a window cell's job field, the process queue and the
//! worker's queue. Producers push (a window's hand-off, a handle's
//! request) while the consumer (the process executor's pass, the worker)
//! takes. loom runs each model under every interleaving up to the
//! preemption bound. Its limits (loom's README): `SeqCst` is treated as
//! `AcqRel`, and load buffering is not explored. The queue's latch needs
//! no more than its lock's order: a take that missed a push released the
//! lock before the push took it, so the take's clear happens before the
//! push's swap.
//!
//! The crate compiles only under `cfg(loom)`. It includes the shipped
//! source by path, so `cfg(all(test, loom))` holds in it and it takes
//! loom's lock and atomics. From the workspace root:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-host --test loom_host_jobs
//! ```

#![cfg(loom)]

// The queue's own source, compiled into this crate against loom.
#[allow(dead_code)]
#[path = "../src/app/job_queue.rs"]
mod job_queue;

use job_queue::JobQueue;
use kui_types::host::{
    Activate, Executor, HostError, HostJob, HostReply, HostRequest, ReplySink, Ticket,
};
use loom::sync::Arc;
use loom::sync::atomic::{AtomicU32, Ordering};
use loom::thread;

/// Answers, by ticket, recorded outside loom's model of memory.
type Answers = std::sync::Arc<std::sync::Mutex<Vec<(Ticket, Result<(), HostError>)>>>;

struct Record(Ticket, Answers);

impl ReplySink for Record {
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
        self.1.lock().unwrap().push((self.0, result.map(drop)));
    }
}

fn request(answers: &Answers) -> HostJob {
    let mut job = HostJob::new(Activate.into(), None);
    job.reply = Some(Box::new(Record(job.ticket, std::sync::Arc::clone(answers))));
    job
}

fn cancel(ticket: Ticket) -> HostJob {
    HostJob::new(
        HostRequest::Cancel {
            ticket,
            on: Executor::Main,
        },
        None,
    )
}

/// Two producers each push a request, owing a wake on the latch's edge,
/// while the consumer takes once. However they interleave, no request is
/// left queued with the latch clear (a lost wake: nothing would take it),
/// every request is taken exactly once, and a wake is owed after every
/// take that missed one.
#[test]
fn a_push_racing_a_take_never_loses_its_wake() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let wakes = Arc::new(AtomicU32::new(0));
        let producers: Vec<_> = (0..2)
            .map(|_| {
                let (queue, wakes) = (Arc::clone(&queue), Arc::clone(&wakes));
                let job = request(&answers);
                thread::spawn(move || {
                    if queue.push(job) {
                        wakes.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let mut taken = Vec::new();
        queue.take(&mut taken);
        for producer in producers {
            producer.join().expect("producer");
        }
        let owed = queue.is_queued();
        let mut rest = Vec::new();
        queue.take(&mut rest);
        assert!(
            rest.is_empty() || owed,
            "{} left with no wake owed",
            rest.len()
        );
        assert_eq!(taken.len() + rest.len(), 2, "each taken once");
        let woken = wakes.load(Ordering::Relaxed);
        assert!((1..=2).contains(&woken), "{woken} wakes");
        for job in taken.into_iter().chain(rest) {
            job.answer(Ok(HostReply::Done));
        }
        assert_eq!(answers.lock().unwrap().len(), 2);
    });
}

/// A request waits; a cancel for it races the consumer's take. Either the
/// take got the request (it runs) and the cancel is queued behind it, or
/// the cancel removed it (it never runs, answers nothing) and is not
/// queued. Never both, never neither.
#[test]
fn a_cancel_racing_a_take_removes_or_follows_its_request() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let job = request(&answers);
        let ticket = job.ticket;
        assert!(queue.push(job), "the first push owes the wake");
        let canceller = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.push(cancel(ticket)))
        };
        let mut taken = Vec::new();
        queue.take(&mut taken);
        let cancel_owed = canceller.join().expect("canceller");
        let mut rest = Vec::new();
        queue.take(&mut rest);
        let ran = taken.iter().chain(&rest).any(|job| job.ticket == ticket);
        let cancels = taken
            .iter()
            .chain(&rest)
            .filter(|job| matches!(job.request, HostRequest::Cancel { .. }))
            .count();
        if ran {
            assert_eq!(cancels, 1, "the cancel follows the request it missed");
            assert!(
                taken.first().is_some_and(|job| job.ticket == ticket),
                "the request ahead of its cancel"
            );
        } else {
            assert_eq!(
                cancels, 0,
                "a cancel that removed its request is not queued"
            );
            assert!(!cancel_owed, "nor owes a wake");
        }
        for job in taken.into_iter().chain(rest) {
            job.answer(Ok(HostReply::Done));
        }
        let answered = answers.lock().unwrap().clone();
        if ran {
            assert_eq!(answered, [(ticket, Ok(()))]);
        } else {
            assert!(answered.is_empty(), "removed unanswered: {answered:?}");
        }
    });
}

/// The worker's park protocol (`src/app/host_worker.rs`'s `serve`): the
/// worker takes, and parks when it took nothing; a push unparks it only on
/// the latch's edge. However the push falls around the worker's take and
/// park, the worker wakes and takes the job: a lost wake would leave it
/// parked for ever, which loom reports as a deadlock.
#[test]
fn a_parked_worker_wakes_for_a_push() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut batch = Vec::new();
                loop {
                    if queue.take(&mut batch) > 0 {
                        return batch.len();
                    }
                    thread::park();
                }
            })
        };
        if queue.push(request(&answers)) {
            worker.thread().unpark();
        }
        assert_eq!(worker.join().expect("worker"), 1);
    });
}
