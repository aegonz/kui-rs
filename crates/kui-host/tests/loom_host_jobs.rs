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
//! The last three models check the host worker's protocol (B6: its thread
//! made off every frame, its `OnceLock`, `holds_request`, its stop) on a
//! stand-in of `HostWorker` over the real queue (F-749).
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
            wakes: false,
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

/// A panel's cancel (marked to wake) races the consumer's pass over its
/// request. When the pass took the request first (its panel shows), the
/// cancel is queued and either owes the wake or lands before the pass's
/// empty pop, so the consumer always pops it; a lost wake would leave the
/// panel up, and the parked consumer shows it as a deadlock. When the
/// cancel took the request out first, nothing runs and no wake is owed.
#[test]
fn a_panels_cancel_reaches_a_parked_consumer_once_its_request_left() {
    loom::model(|| {
        let answers = Answers::default();
        let queue = Arc::new(JobQueue::default());
        let job = request(&answers);
        let ticket = job.ticket;
        assert!(queue.push(job), "the request's wake");
        let consumer = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut showed = false;
                loop {
                    while let Some(job) = queue.pop() {
                        if job.ticket == ticket {
                            // The panel shows; its answer waits.
                            showed = true;
                            let mut job = job;
                            job.forget();
                        } else if matches!(job.request, HostRequest::Cancel { .. }) {
                            return (showed, true);
                        }
                    }
                    if !showed {
                        // The cancel took the request out: nothing showed.
                        return (false, false);
                    }
                    thread::park();
                }
            })
        };
        let owed = queue.push(HostJob::new(
            HostRequest::Cancel {
                ticket,
                on: Executor::Main,
                wakes: true,
            },
            None,
        ));
        if owed {
            consumer.thread().unpark();
        }
        let (showed, cancelled) = consumer.join().expect("consumer");
        assert_eq!(showed, cancelled, "a panel that showed got its cancel");
        if !showed {
            assert!(!owed, "a cancel that removed its request owes no wake");
        }
        assert!(answers.lock().unwrap().is_empty(), "nothing answered");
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

/// The worker thread's park token, once made, and its join (taken by the
/// stop).
type Made = (Arc<Parker>, Option<thread::JoinHandle<()>>);

/// `thread::park` and `unpark`'s token, under a lock and a condvar: loom's
/// own `unpark` also wakes a thread blocked on a lock, which then fails
/// loom's lock check (a false failure, not the protocol's).
#[derive(Default)]
struct Parker {
    token: loom::sync::Mutex<bool>,
    turn: loom::sync::Condvar,
}

impl Parker {
    fn park(&self) {
        let mut token = self.token.lock().unwrap();
        while !*token {
            token = self.turn.wait(token).unwrap();
        }
        *token = false;
    }

    fn unpark(&self) {
        *self.token.lock().unwrap() = true;
        self.turn.notify_one();
    }
}

/// A stand-in for `HostWorker` (`src/app/host_worker.rs`, B6), whose file
/// is not included (parking_lot, `wake_defer`, `FramePath`, std's thread
/// builder): the real queue, its `push`, `make_owed_thread` and `stop`
/// step for step, and the thread's `OnceLock` as model 7 has it (`made`,
/// stored with `Release` once the init is in, read with `Acquire` as
/// `get`), with a blocking init: a lock held across it, as `get_or_init`
/// waits out a racing init. The thread parks on a [`Parker`].
///
/// Left out, covered by `host_worker`'s unit tests in sequence only: the
/// stop's bound (no job blocks here, so its timeout arm, the close racing
/// the thread's pop, never runs); a thread the OS refuses (`push` finding
/// it refused and answering what waits `Unsupported`, whose take can race
/// the stop's close); and `wake_defer`, which only delays a UI thread's
/// wake to its iteration's end.
struct Worker {
    queue: Arc<JobQueue>,
    made: AtomicBool,
    slot: loom::sync::Mutex<Option<Option<Made>>>,
    spawns: AtomicU32,
    /// The tickets of the jobs the thread ran, for a test that waits.
    ran: Arc<(loom::sync::Mutex<Vec<Ticket>>, loom::sync::Condvar)>,
}

impl Worker {
    fn new() -> Self {
        Self {
            queue: Arc::new(JobQueue::default()),
            made: AtomicBool::new(false),
            slot: loom::sync::Mutex::new(None),
            spawns: AtomicU32::new(0),
            ran: Arc::default(),
        }
    }

    /// `OnceLock::get`: `Some` once the init is in.
    fn get(&self) -> Option<Option<Arc<Parker>>> {
        if !self.made.load(Ordering::Acquire) {
            return None;
        }
        let slot = self.slot.lock().unwrap();
        Some(
            slot.as_ref()
                .and_then(|made| made.as_ref().map(|m| Arc::clone(&m.0))),
        )
    }

    /// `OnceLock::get_or_init`, making the thread when `make` says so.
    fn get_or_init(&self, make: impl FnOnce() -> bool) -> Option<Arc<Parker>> {
        let mut slot = self.slot.lock().unwrap();
        if slot.is_none() {
            *slot = Some(make().then(|| self.spawn()));
            self.made.store(true, Ordering::Release);
        }
        slot.as_ref()
            .and_then(|made| made.as_ref().map(|m| Arc::clone(&m.0)))
    }

    fn spawn(&self) -> Made {
        self.spawns.fetch_add(1, Ordering::Relaxed);
        let (queue, ran) = (Arc::clone(&self.queue), Arc::clone(&self.ran));
        let parker = Arc::new(Parker::default());
        let park = Arc::clone(&parker);
        let run = move |job: HostJob| {
            let ticket = job.ticket;
            answer_done(job);
            ran.0.lock().unwrap().push(ticket);
            ran.1.notify_all();
        };
        let handle = thread::spawn(move || queue.serve(run, || park.park()));
        (parker, Some(handle))
    }

    /// `HostWorker::push`: whether a frame-path push owes main a signal.
    fn push(&self, job: HostJob, frame_path: bool) -> bool {
        let owed = self.queue.push(job);
        match self.get() {
            Some(made) => {
                if owed && let Some(thread) = made {
                    thread.unpark();
                }
                false
            }
            None if frame_path => owed,
            None => {
                self.make_owed_thread();
                false
            }
        }
    }

    /// `HostWorker::make_owed_thread`: the main pass, and an off-frame push.
    fn make_owed_thread(&self) {
        if self.get().is_some() || !self.queue.is_queued() || !self.queue.holds_request() {
            return;
        }
        if let Some(thread) = self.get_or_init(|| true) {
            thread.unpark();
        }
    }

    /// `HostWorker::stop`, waiting with no bound (no job blocks here).
    fn stop(&self) {
        let waiting = self.queue.seal();
        let Some(thread) = self.get_or_init(|| waiting) else {
            let mut rest = Vec::new();
            self.queue.close(&mut rest);
            for job in rest {
                if !job.is_cancel() {
                    job.answer(Err(HostError::Unsupported));
                }
            }
            return;
        };
        thread.unpark();
        let mut slot = self.slot.lock().unwrap();
        let join = slot
            .as_mut()
            .and_then(Option::as_mut)
            .and_then(|m| m.1.take());
        drop(slot);
        join.expect("joined once").join().expect("worker");
    }

    /// Wait until the thread has run every job `done` asks for.
    fn wait_ran(&self, done: impl Fn(&[Ticket]) -> bool) {
        let (ran, turn) = &*self.ran;
        let mut ran = ran.lock().unwrap();
        while !done(&ran) {
            ran = turn.wait(ran).unwrap();
        }
    }
}

/// Push one request from its own thread: a window's UI thread (on the
/// frame path), or a runtime's. Returns the push's owed signal.
fn pusher(worker: &Arc<Worker>, answers: &Answers, frame_path: bool) -> thread::JoinHandle<bool> {
    let (worker, job) = (Arc::clone(worker), request(answers));
    thread::spawn(move || worker.push(job, frame_path))
}

/// B6's protocol (F-749): a UI thread's and a runtime's first requests,
/// against main's pass anywhere and the pass the UI thread's signal brings.
/// One thread is made, never on the frame path, and both are served
/// before any stop: a lost wake (a frame-path push that sees no thread
/// while another's init is in flight, and whose signal's pass then finds
/// it made) leaves the wait below for ever, a deadlock to loom.
#[test]
fn the_worker_protocol_serves_both_first_requests_before_a_stop() {
    loom::model(|| {
        let answers = Answers::default();
        let worker = Arc::new(Worker::new());
        let (ui, runtime) = (
            pusher(&worker, &answers, true),
            pusher(&worker, &answers, false),
        );
        worker.make_owed_thread();
        let signalled = ui.join().expect("ui");
        assert!(
            !runtime.join().expect("runtime"),
            "off the frame: no signal"
        );
        if signalled {
            worker.make_owed_thread();
        }
        worker.wait_ran(|ran| ran.len() == 2);
        worker.stop();
        assert_eq!(worker.spawns.load(Ordering::Relaxed), 1);
        assert!(answers.lock().unwrap().iter().all(|(_, r)| r.is_ok()));
    });
}

/// The same two pushes racing `stop` (its seal, and its `get_or_init`,
/// which joins a racing push's init): each request is served or refused
/// `Closed`, once, never `Lost` or `Unsupported` (a stop that missed a
/// thread in the making, or a request waiting with none); at most one
/// thread is made, and the stop joins it.
#[test]
fn the_worker_protocol_against_a_racing_stop() {
    loom::model(|| {
        let answers = Answers::default();
        let worker = Arc::new(Worker::new());
        let (ui, runtime) = (
            pusher(&worker, &answers, true),
            pusher(&worker, &answers, false),
        );
        worker.stop();
        if ui.join().expect("ui") {
            worker.make_owed_thread();
        }
        let _ = runtime.join().expect("runtime");
        let answered = answers.lock().unwrap().clone();
        assert_eq!(answered.len(), 2, "{answered:?}");
        assert!(
            answered
                .iter()
                .all(|(_, r)| matches!(r, Ok(()) | Err(HostError::Closed))),
            "{answered:?}"
        );
        let ran = worker.ran.0.lock().unwrap().len();
        let served = answered.iter().filter(|(_, r)| r.is_ok()).count();
        assert_eq!(ran, served, "every job the thread ran, before its join");
        assert!(worker.spawns.load(Ordering::Relaxed) <= 1);
    });
}

/// `holds_request`'s clearing branch racing a push (F-749): a UI thread
/// asks, cancels, and asks again, all on the frame path, against main's
/// pass and the pass its signals bring. A cancel that took out the one
/// request leaves the latch set; the pass's `holds_request` then clears
/// it, under the queue's lock, so the second request either is seen there
/// or finds the latch clear and owes its own signal. It is served before
/// any stop (a request left with the latch set and no signal waits for
/// ever, a deadlock to loom); the first is served or taken out unanswered;
/// one thread is made.
#[test]
fn a_cancel_then_a_request_against_the_pass_is_served() {
    loom::model(|| {
        let answers = Answers::default();
        let worker = Arc::new(Worker::new());
        let (first, second) = (request(&answers), request(&answers));
        let (t1, t2) = (first.ticket, second.ticket);
        let ui = {
            let worker = Arc::clone(&worker);
            thread::spawn(move || {
                let mut owed = worker.push(first, true);
                owed |= worker.push(cancel(t1), true);
                owed | worker.push(second, true)
            })
        };
        worker.make_owed_thread();
        if ui.join().expect("ui") {
            worker.make_owed_thread();
        }
        worker.wait_ran(|ran| ran.contains(&t2));
        worker.stop();
        let answered = answers.lock().unwrap().clone();
        assert!(answered.contains(&(t2, Ok(()))), "{answered:?}");
        assert!(
            answered
                .iter()
                .all(|(t, r)| r.is_ok() && [t1, t2].contains(t)),
            "{answered:?}"
        );
        assert_eq!(worker.spawns.load(Ordering::Relaxed), 1);
    });
}
