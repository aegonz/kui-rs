//! loom models of the host seam's job queue (`src/app/job_queue.rs`): the
//! one shape behind a window cell's job field, the process queue and the
//! worker's queue. Producers push (a window's hand-off, a handle's
//! request) while the consumer (the process executor's pass, the worker)
//! pops one job at a time, and a closer (the run's end, a window's)
//! closes it. loom runs each model under every interleaving up to the
//! preemption bound. Its limits (loom's README): `SeqCst` is treated as
//! `AcqRel`, and load buffering is not explored. The queue's latch changes
//! only under its lock, so it needs no more than the lock's order.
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
use loom::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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

/// The consumer's pass: pop and run until a pop finds the queue empty.
fn pass(queue: &JobQueue) -> Vec<HostJob> {
    let mut ran = Vec::new();
    while let Some(job) = queue.pop() {
        ran.push(job);
    }
    ran
}

/// Two producers each push a request, owing a wake on the latch's edge,
/// while the consumer runs one pass. However they interleave, no request is
/// left queued with the latch clear (a lost wake: nothing would pop it),
/// and every request is popped exactly once.
#[test]
fn a_push_racing_a_pass_never_loses_its_wake() {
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
        let ran = pass(&queue);
        for producer in producers {
            producer.join().expect("producer");
        }
        let owed = queue.is_queued();
        let rest = pass(&queue);
        assert!(
            rest.is_empty() || owed,
            "{} left with no wake owed",
            rest.len()
        );
        assert_eq!(ran.len() + rest.len(), 2, "each popped once");
        let woken = wakes.load(Ordering::Relaxed);
        assert!((1..=2).contains(&woken), "{woken} wakes");
        for job in ran.into_iter().chain(rest) {
            job.answer(Ok(HostReply::Done));
        }
        assert_eq!(answers.lock().unwrap().len(), 2);
        assert!(!queue.is_queued(), "the last pop cleared the latch");
    });
}

/// A request waits; a cancel for it races the consumer's pop. Either the
/// pop got the request (it runs) and the cancel is queued behind it, or
/// the cancel removed it (it never runs, answers nothing) and is not
/// queued. Never both, never neither.
#[test]
fn a_cancel_racing_a_pop_removes_or_follows_its_request() {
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
        let first = queue.pop();
        let cancel_owed = canceller.join().expect("canceller");
        let rest = pass(&queue);
        let ran = first.iter().chain(&rest).any(|job| job.ticket == ticket);
        let cancels = first
            .iter()
            .chain(&rest)
            .filter(|job| matches!(job.request, HostRequest::Cancel { .. }))
            .count();
        if ran {
            assert_eq!(cancels, 1, "the cancel follows the request it missed");
            assert!(
                first.as_ref().is_some_and(|job| job.ticket == ticket),
                "the request ahead of its cancel"
            );
        } else {
            assert_eq!(
                cancels, 0,
                "a cancel that removed its request is not queued"
            );
            assert!(!cancel_owed, "nor owes a wake");
        }
        for job in first.into_iter().chain(rest) {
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
/// worker pops, and parks when it found nothing; a push unparks it only on
/// the latch's edge. However the push falls around the worker's pop and
/// park, the worker wakes and pops the job: a lost wake would leave it
/// parked for ever, which loom reports as a deadlock.
#[test]
fn a_parked_worker_wakes_for_a_push() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                loop {
                    if let Some(job) = queue.pop() {
                        return job;
                    }
                    thread::park();
                }
            })
        };
        if queue.push(request(&answers)) {
            worker.thread().unpark();
        }
        worker.join().expect("worker").answer(Ok(HostReply::Done));
        assert_eq!(answers.lock().unwrap().len(), 1);
    });
}

/// The new latch rule under a parked consumer: two producers each unpark
/// the consumer only when their push owes the wake, and the consumer skips
/// the queue while its latch reads clear (the process executor's
/// lock-free check), else pops until a pop finds it empty, and parks. A
/// push during the consumer's popping owes nothing; one after the pop
/// that found the queue empty owes the wake. A lost wake leaves the
/// consumer parked for ever, which loom reports as a deadlock.
#[test]
fn a_parked_consumer_gets_both_pushes() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let consumer = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut got = Vec::new();
                loop {
                    if queue.is_queued() {
                        while let Some(job) = queue.pop() {
                            got.push(job);
                        }
                    }
                    if got.len() == 2 {
                        return got;
                    }
                    thread::park();
                }
            })
        };
        let producers: Vec<_> = (0..2)
            .map(|_| {
                let (queue, unpark) = (Arc::clone(&queue), consumer.thread().clone());
                let job = request(&answers);
                thread::spawn(move || {
                    if queue.push(job) {
                        unpark.unpark();
                    }
                })
            })
            .collect();
        for producer in producers {
            producer.join().expect("producer");
        }
        for job in consumer.join().expect("consumer") {
            job.answer(Ok(HostReply::Done));
        }
        assert_eq!(answers.lock().unwrap().len(), 2);
    });
}

/// A push races the queue's close (the run's end). Either the push came
/// first and the closer took the job (it answers `Lost` as it drops), or
/// the close came first and the push answered `Closed`. Nothing is left
/// in a queue nobody reads, and the job answers exactly once.
#[test]
fn a_push_racing_a_close_answers_once_and_strands_nothing() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let job = request(&answers);
        let ticket = job.ticket;
        let producer = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.push(job))
        };
        let mut taken = Vec::new();
        queue.close(&mut taken);
        drop(taken);
        let _owed = producer.join().expect("producer");
        assert!(queue.pop().is_none(), "nothing stranded");
        let answered = answers.lock().unwrap().clone();
        assert!(
            answered == [(ticket, Err(HostError::Lost))]
                || answered == [(ticket, Err(HostError::Closed))],
            "{answered:?}"
        );
    });
}

/// The worker's stop (`HostWorker::begin_stop`): close the queue, unpark.
/// The worker runs the shipped loop (`JobQueue::serve`), which ends when
/// its pop finds the queue closed. Against a push and the worker's loop,
/// the worker always ends (a lost wake or a stranded job would leave it
/// parked, a deadlock to loom), and the job answers exactly once: run
/// (`Done`), taken by the close (`Lost`), or refused (`Closed`).
#[test]
fn a_stopped_worker_ends_and_every_job_answers_once() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.serve(answer_done, thread::park))
        };
        let job = request(&answers);
        let ticket = job.ticket;
        let producer = {
            let (queue, unpark) = (Arc::clone(&queue), worker.thread().clone());
            thread::spawn(move || {
                if queue.push(job) {
                    unpark.unpark();
                }
            })
        };
        let mut taken = Vec::new();
        queue.close(&mut taken);
        drop(taken);
        worker.thread().unpark();
        producer.join().expect("producer");
        worker.join().expect("worker");
        let answered = answers.lock().unwrap().clone();
        assert_eq!(answered.len(), 1, "{answered:?}");
        assert_eq!(answered[0].0, ticket);
        assert!(matches!(
            answered[0].1,
            Ok(()) | Err(HostError::Lost | HostError::Closed)
        ));
    });
}

/// The worker's lazy start racing its stop (`HostWorker::push` and
/// `begin_stop`). A push that owes the wake makes the thread, publishes
/// it (the `OnceLock`: `made`, stored with `Release` once the handle is
/// in, and read with `Acquire` as `OnceLock::get` reads it, so a stop that
/// looks before then finds no thread and wakes none), then wakes it. The
/// stop closes the queue, then wakes the thread if it sees one. The thread
/// runs the shipped loop (`JobQueue::serve`). However they interleave, the
/// thread ends, since it learns of the close from its own pop, under the
/// queue's lock (a close it missed leaves it parked for ever, a deadlock
/// to loom), and the job answers exactly once. Left out: `wake_defer`,
/// which only delays the pusher's wake to its iteration's end, and the
/// stop's wait for the thread (since B6 the stop takes the thread's
/// `OnceLock` through `get_or_init`, which waits out a racing push's init,
/// so a thread made during a stop is woken and joined: the `OnceLock`'s own
/// guarantee, not modelled here). The old protocol (a stop flag stored
/// after the close) fails this model only through a stale load of that
/// flag, which loom explores.
#[test]
fn a_worker_made_by_a_push_racing_the_stop_ends() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let made = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(loom::sync::Mutex::new(None::<thread::Thread>));
        let job = request(&answers);
        let ticket = job.ticket;
        let pusher = {
            let (queue, made, slot) = (Arc::clone(&queue), Arc::clone(&made), Arc::clone(&slot));
            thread::spawn(move || {
                if !queue.push(job) {
                    return None;
                }
                let worker = {
                    let queue = Arc::clone(&queue);
                    thread::spawn(move || queue.serve(answer_done, thread::park))
                };
                *slot.lock().unwrap() = Some(worker.thread().clone());
                made.store(true, Ordering::Release);
                worker.thread().unpark();
                Some(worker)
            })
        };
        let mut taken = Vec::new();
        queue.close(&mut taken);
        drop(taken);
        if made.load(Ordering::Acquire)
            && let Some(worker) = slot.lock().unwrap().as_ref()
        {
            worker.unpark();
        }
        if let Some(worker) = pusher.join().expect("pusher") {
            worker.join().expect("worker");
        }
        let answered = answers.lock().unwrap().clone();
        assert_eq!(answered.len(), 1, "{answered:?}");
        assert_eq!(answered[0].0, ticket);
        assert!(matches!(
            answered[0].1,
            Ok(()) | Err(HostError::Lost | HostError::Closed)
        ));
    });
}

/// The exit's drain (B6, `HostWorker::stop`): the stop seals the queue and
/// wakes the worker, which serves what is queued and ends. A push racing
/// the seal is served or refused `Closed`, once; the job queued before the
/// seal is served; and the worker always ends (a lost wake, or a serve
/// that missed the seal, would leave it parked: a deadlock to loom).
#[test]
fn a_sealed_worker_serves_what_waits_and_ends() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.serve(answer_done, thread::park))
        };
        let before = request(&answers);
        let tb = before.ticket;
        if queue.push(before) {
            worker.thread().unpark();
        }
        let racing = request(&answers);
        let tr = racing.ticket;
        let producer = {
            let (queue, unpark) = (Arc::clone(&queue), worker.thread().clone());
            thread::spawn(move || {
                if queue.push(racing) {
                    unpark.unpark();
                }
            })
        };
        let _ = queue.seal();
        worker.thread().unpark();
        producer.join().expect("producer");
        worker.join().expect("worker");
        let answered = answers.lock().unwrap().clone();
        assert_eq!(answered.len(), 2, "{answered:?}");
        assert!(answered.contains(&(tb, Ok(()))), "served: {answered:?}");
        assert!(
            answered
                .iter()
                .any(|(t, r)| *t == tr && matches!(r, Ok(()) | Err(HostError::Closed))),
            "{answered:?}"
        );
    });
}

/// A cancel racing the seal (a requester giving up during the drain): its
/// request either ran before the cancel came, or is taken out unanswered,
/// sealed queue or not; it never answers `Closed` or `Lost`, and the worker
/// ends. This model checks the interleavings, not that a sealed queue
/// applies a cancel: a copy whose sealed push ignores cancels still passes
/// here (the request then runs, which it accepts); the unit test
/// `a_sealed_queue_serves_what_waits_then_ends` catches that copy.
#[test]
fn a_cancel_racing_the_seal_removes_or_follows_its_request() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let job = request(&answers);
        let ticket = job.ticket;
        assert!(queue.push(job));
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.serve(answer_done, thread::park))
        };
        let canceller = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let _ = queue.push(cancel(ticket));
            })
        };
        let _ = queue.seal();
        worker.thread().unpark();
        canceller.join().expect("canceller");
        worker.join().expect("worker");
        let answered = answers.lock().unwrap().clone();
        assert!(
            answered.is_empty() || answered == [(ticket, Ok(()))],
            "{answered:?}"
        );
    });
}

/// The worker's job: answered `Done`.
fn answer_done(job: HostJob) {
    job.answer(Ok(HostReply::Done));
}
