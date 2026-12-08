//! The host worker (host-seam note §3.2, "The worker"): the thread that
//! runs the jobs that may block, off the main thread and off every frame.
//!
//! The pattern is the alert sound's (`alert`): the thread is made by the
//! first job, parks with no timeout between jobs, and runs at
//! user-initiated QoS, below the main and frame threads. Jobs run one at a
//! time, in arrival order, each popped from the queue just before it runs
//! (so a cancel reaches every job behind a running one), each in its own
//! autorelease pool on macOS, so what a system call autoreleases is freed
//! after its job. A job that panics answers `Lost` (its drop), and the jobs
//! after it still run.
//!
//! **Wakes.** A push wakes the thread only on its queue's clean-to-dirty
//! edge ([`JobQueue`]), and through `kui_types::wake_defer`: a UI thread's
//! hand-off runs inside its iteration's held-wake scope, so the unpark (a
//! system call of the class F-497 measured) goes when the iteration ends,
//! after the frame's present call. Anywhere else (a runtime worker, the
//! main thread) it goes at once. No worker service is latency-bound.
//!
//! **No thread.** When the OS refuses the thread, every job queued answers
//! `Unsupported` on the caller: running it there would block a frame.
//!
//! **At exit** ([`HostWorker::stop`]): the queue closes, so the jobs still
//! queued answer `Lost` and every later push answers `Closed`; the thread
//! stops after its current job. It learns of the close from its own pop,
//! under the queue's lock ([`JobQueue::serve`]), so a thread made by a
//! push racing the stop sees it too: no flag is published apart from the
//! lock. The caller waits for it within a bound and detaches it when it
//! is still blocked (a prompt the user never answers).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock, mpsc};
use std::task::{Wake, Waker};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;

use kui_types::host::{HostError, HostJob};
use kui_types::wake_defer;
use parking_lot::Mutex;

use crate::app::host_seam::RunWorker;
use crate::app::job_queue::JobQueue;

/// The worker's queue and thread. Any thread pushes; one thread runs.
pub(crate) struct HostWorker {
    shared: Arc<Shared>,
    /// The thread, made by the first job; `None` when the OS refused it.
    thread: OnceLock<Option<Running>>,
}

/// What the worker's thread shares with its pushers.
struct Shared {
    /// Closed by [`HostWorker::begin_stop`]: the thread ends when its pop
    /// finds it closed.
    queue: JobQueue,
    run: RunWorker,
}

/// The worker's thread, once made.
struct Running {
    /// Unparks the thread: a `Waker`, so a UI thread's push can hold it
    /// in its iteration's scope (`wake_defer`). Cloning it counts a
    /// reference; it allocates nothing.
    waker: Waker,
    /// Its handle and its end: the sender drops as the thread returns (or
    /// unwinds). Taken by the first stop.
    end: Mutex<Option<(JoinHandle<()>, mpsc::Receiver<()>)>>,
}

/// Unparks one thread.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

impl std::fmt::Debug for HostWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostWorker")
            .field("queued", &self.shared.queue.is_queued())
            .finish_non_exhaustive()
    }
}

impl HostWorker {
    /// A worker that runs each job with `run`, on a thread made by the
    /// first job.
    pub(crate) fn new(run: RunWorker) -> Self {
        Self {
            shared: Arc::new(Shared {
                queue: JobQueue::default(),
                run,
            }),
            thread: OnceLock::new(),
        }
    }

    /// Any thread: queue `job` for the worker ([`JobQueue::push`]: a cancel
    /// whose request still waits removes it), and wake the thread when the
    /// queue was clean. After [`Self::stop`] the job answers `Closed` (the
    /// queue is closed, under its lock, before the thread is told).
    pub(crate) fn push(&self, job: HostJob) {
        if !self.shared.queue.push(job) {
            return;
        }
        match self.thread.get_or_init(|| self.spawn()) {
            Some(running) => wake_defer::wake(running.waker.clone()),
            None => self.refuse_queued(),
        }
    }

    /// The thread, parked; `None` (logged) when the OS refuses it.
    fn spawn(&self) -> Option<Running> {
        let shared = Arc::clone(&self.shared);
        let (ended, end) = mpsc::channel::<()>();
        let spawned = thread::Builder::new()
            .name("kui-host-worker".to_owned())
            .spawn(move || {
                // Dropped as the thread returns or unwinds.
                let _ended = ended;
                serve(&shared);
            });
        match spawned {
            Ok(handle) => {
                // A UI thread's later pushes hold their wake in the
                // iteration's scope, which its loop opens only once
                // something defers.
                wake_defer::enable();
                Some(Running {
                    waker: Waker::from(Arc::new(Unpark(handle.thread().clone()))),
                    end: Mutex::new(Some((handle, end))),
                })
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "no host worker thread: its requests answer Unsupported"
                );
                None
            }
        }
    }

    /// Whether the thread has been made (tests).
    #[cfg(test)]
    pub(crate) fn has_thread(&self) -> bool {
        self.thread.get().is_some_and(Option::is_some)
    }

    /// No thread: every job queued answers `Unsupported`, here.
    fn refuse_queued(&self) {
        let mut jobs = Vec::new();
        self.shared.queue.take(&mut jobs);
        for job in jobs {
            job.answer(Err(HostError::Unsupported));
        }
    }

    /// At exit, the first step: close the queue (what waits answers `Lost`
    /// here, and a later push `Closed`), which ends the thread after its
    /// current job, and wake it. Waits for nothing, so an idle thread ends
    /// while the caller does other work ([`Self::stop`] then waits). A
    /// thread still being made by a racing push is not here to wake: that
    /// push wakes it once made, and its pop finds the queue closed; nor is
    /// it waited for. (B6 makes the thread on the main executor's pass,
    /// where the stop runs, which ends that race.)
    pub(crate) fn begin_stop(&self) {
        let mut queued = Vec::new();
        self.shared.queue.close(&mut queued);
        drop(queued);
        if let Some(Some(running)) = self.thread.get() {
            running.waker.wake_by_ref();
        }
    }

    /// At exit: [`Self::begin_stop`] (again, at no cost, if it ran), then
    /// wait for the thread up to `within`. Returns whether it ended (or was
    /// not made by then); `false` leaves it detached.
    pub(crate) fn stop(&self, within: Duration) -> bool {
        self.begin_stop();
        let Some(Some(running)) = self.thread.get() else {
            return true;
        };
        let Some((handle, end)) = running.end.lock().take() else {
            return true;
        };
        match end.recv_timeout(within) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!(?within, "the host worker did not stop in time; detached");
                false
            }
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                true
            }
        }
    }
}

/// The thread's loop ([`JobQueue::serve`]): pop the oldest job and run
/// it; park when none waits, and end once the queue has closed.
fn serve(shared: &Shared) {
    // User-initiated, as the alert's thread: below the main thread and the
    // frame threads. A failure leaves the default class; the jobs still run.
    let _ = kui_frame::qos::set_current_thread_user_initiated();
    shared.queue.serve(|job| run_one(shared, job), thread::park);
}

/// Run one job, in its own autorelease pool on macOS. A panic answers
/// `Lost` (the job drops as it unwinds) and is logged; the thread goes on.
/// A job nobody wants any more drops unrun (`host_seam::wanted`).
fn run_one(shared: &Shared, job: HostJob) {
    let ticket = job.ticket;
    // The check is inside the catch too: a sink's `wanted` is app code.
    let ran = pool(|| {
        catch_unwind(AssertUnwindSafe(|| {
            if let Some(job) = crate::app::host_seam::wanted(job) {
                (shared.run)(job);
            }
        }))
    });
    if ran.is_err() {
        tracing::error!(?ticket, "a host worker job panicked; it answered Lost");
    }
}

/// Run `work` in an autorelease pool, so what its system calls
/// autorelease is freed as it returns. Off macOS there is none.
fn pool<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    {
        objc2_06::rc::autoreleasepool(|_| work())
    }
    #[cfg(not(target_os = "macos"))]
    {
        work()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use kui_types::host::{Executor, HostReply, HostRequest, OpenUrl, ReplySink, Ticket};

    use super::*;

    type Log = Arc<StdMutex<Vec<(Ticket, Result<(), HostError>)>>>;

    struct Record(Ticket, Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.1
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((self.0, result.map(drop)));
        }
    }

    fn job(log: &Log) -> HostJob {
        let mut job = HostJob::new(OpenUrl::web("https://a.example").into(), None);
        job.reply = Some(Box::new(Record(job.ticket, Arc::clone(log))));
        job
    }

    fn cancel(ticket: Ticket) -> HostJob {
        HostJob::new(
            HostRequest::Cancel {
                ticket,
                on: Executor::Worker,
            },
            None,
        )
    }

    fn answers(log: &Log) -> Vec<(Ticket, Result<(), HostError>)> {
        log.lock().unwrap().clone()
    }

    /// Wait up to two seconds for `done`.
    fn wait_for(mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        done()
    }

    /// A worker whose jobs count their start (`started`), wait for the
    /// gate when one is given, then record their thread's name and answer
    /// `Done`.
    fn recording(
        gate: Option<Arc<(StdMutex<bool>, std::sync::Condvar)>>,
    ) -> (HostWorker, Arc<StdMutex<Vec<String>>>) {
        recording_counted(gate, Arc::new(std::sync::atomic::AtomicU32::new(0)))
    }

    fn recording_counted(
        gate: Option<Arc<(StdMutex<bool>, std::sync::Condvar)>>,
        started: Arc<std::sync::atomic::AtomicU32>,
    ) -> (HostWorker, Arc<StdMutex<Vec<String>>>) {
        let threads = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&threads);
        let worker = HostWorker::new(Box::new(move |job: HostJob| {
            started.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &gate {
                let (open, turn) = &**gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = turn.wait(open).unwrap();
                }
            }
            seen.lock()
                .unwrap()
                .push(thread::current().name().unwrap_or("").to_owned());
            job.answer(Ok(HostReply::Done));
        }));
        (worker, threads)
    }

    fn gate() -> Arc<(StdMutex<bool>, std::sync::Condvar)> {
        Arc::new((StdMutex::new(false), std::sync::Condvar::new()))
    }

    fn open(gate: &(StdMutex<bool>, std::sync::Condvar)) {
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
    }

    /// Jobs run in arrival order, on the worker's own thread, each answered
    /// once; no thread exists before the first job.
    #[test]
    fn jobs_run_in_order_on_the_worker_thread() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        assert!(worker.thread.get().is_none(), "made by the first job");
        let jobs: Vec<HostJob> = (0..3).map(|_| job(&log)).collect();
        let tickets: Vec<Ticket> = jobs.iter().map(|job| job.ticket).collect();
        for job in jobs {
            worker.push(job);
        }
        assert!(wait_for(|| answers(&log).len() == 3));
        assert_eq!(
            answers(&log),
            tickets
                .iter()
                .map(|&ticket| (ticket, Ok(())))
                .collect::<Vec<_>>()
        );
        assert!(
            threads
                .lock()
                .unwrap()
                .iter()
                .all(|name| name == "kui-host-worker")
        );
        assert!(worker.stop(Duration::from_secs(1)));
    }

    /// A job queued with others while the thread was parked is still
    /// queued while the one ahead of it runs: a cancel pushed then removes
    /// it, and it never runs.
    #[test]
    fn a_cancel_reaches_a_job_behind_the_running_one() {
        let log = Log::default();
        let gate = gate();
        let started = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (worker, threads) = recording_counted(Some(Arc::clone(&gate)), Arc::clone(&started));
        // The thread is made, runs one job, and parks.
        open(&gate);
        worker.push(job(&log));
        assert!(wait_for(|| answers(&log).len() == 1));
        *gate.0.lock().unwrap() = false;
        // Two jobs queue while the thread is parked (the unpark is held to
        // the scope's end), so it finds both when it wakes.
        let (first, second) = (job(&log), job(&log));
        let (t1, t2) = (first.ticket, second.ticket);
        {
            let _scope = wake_defer::scope();
            worker.push(first);
            worker.push(second);
        }
        assert!(
            wait_for(|| started.load(Ordering::SeqCst) == 2),
            "the first runs"
        );
        worker.push(cancel(t2));
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(Duration::from_secs(1)));
        assert_eq!(answers(&log)[1], (t1, Ok(())));
        assert_eq!(answers(&log).len(), 2, "the second answered nothing");
        assert!(
            !answers(&log).iter().any(|(ticket, _)| *ticket == t2),
            "the second never ran"
        );
        assert_eq!(threads.lock().unwrap().len(), 2);
    }

    /// A cancel whose job still waits takes it out unanswered and is not
    /// queued; the jobs around it run.
    #[test]
    fn a_cancel_removes_its_queued_job() {
        let log = Log::default();
        let gate = gate();
        let (worker, threads) = recording(Some(Arc::clone(&gate)));
        let (first, second, third) = (job(&log), job(&log), job(&log));
        let (t1, t2, t3) = (first.ticket, second.ticket, third.ticket);
        worker.push(first);
        // The first may be running (held at the gate) or queued; the second
        // is queued behind it either way.
        worker.push(second);
        worker.push(cancel(t2));
        worker.push(third);
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(Duration::from_secs(1)));
        assert_eq!(
            answers(&log),
            [(t1, Ok(())), (t3, Ok(()))],
            "the cancelled job answers nothing"
        );
        assert_eq!(threads.lock().unwrap().len(), 2, "it never ran");
    }

    /// A job that panics answers `Lost`, and the next still runs.
    #[test]
    fn a_panicking_job_answers_lost_and_the_worker_goes_on() {
        let log = Log::default();
        let worker = HostWorker::new(Box::new(|job: HostJob| {
            assert!(
                !matches!(job.request, HostRequest::Activate(_)),
                "a planted panic"
            );
            job.answer(Ok(HostReply::Done));
        }));
        let mut boom = HostJob::new(kui_types::host::Activate.into(), None);
        boom.reply = Some(Box::new(Record(boom.ticket, Arc::clone(&log))));
        let (tb, after) = (boom.ticket, job(&log));
        let ta = after.ticket;
        worker.push(boom);
        worker.push(after);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log), [(tb, Err(HostError::Lost)), (ta, Ok(()))]);
        assert!(worker.stop(Duration::from_secs(1)));
    }

    /// A push inside a held-wake scope (a UI thread's iteration) holds its
    /// unpark until the scope ends; the job then runs.
    #[test]
    fn a_push_in_a_held_scope_wakes_the_worker_as_the_scope_ends() {
        let log = Log::default();
        let (worker, _threads) = recording(None);
        // The thread is made, and parks, before the scope opens.
        worker.push(job(&log));
        assert!(wait_for(|| answers(&log).len() == 1));
        let held = job(&log);
        let ticket = held.ticket;
        {
            let _scope = wake_defer::scope();
            worker.push(held);
            thread::sleep(Duration::from_millis(30));
            assert_eq!(answers(&log).len(), 1, "the unpark is held");
        }
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log)[1], (ticket, Ok(())));
        assert!(worker.stop(Duration::from_secs(1)));
    }

    /// Stop ends the thread after its current job: the jobs queued behind
    /// it answer `Lost`, a later push answers `Closed`, and a thread still
    /// blocked past the bound is detached.
    #[test]
    fn stop_ends_after_the_current_job() {
        let log = Log::default();
        let gate = gate();
        let started = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (worker, _threads) = recording_counted(Some(Arc::clone(&gate)), Arc::clone(&started));
        let (running, queued) = (job(&log), job(&log));
        let (tr, tq) = (running.ticket, queued.ticket);
        worker.push(running);
        // The thread popped the first job and is held at the gate.
        assert!(wait_for(|| started.load(Ordering::SeqCst) == 1));
        worker.push(queued);
        assert!(!worker.stop(Duration::from_millis(20)), "still blocked");
        let late = job(&log);
        let tl = late.ticket;
        worker.push(late);
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 3));
        let mut got = answers(&log);
        got.sort_by_key(|(ticket, _)| *ticket);
        assert_eq!(
            got,
            [
                (tr, Ok(())),
                (tq, Err(HostError::Lost)),
                (tl, Err(HostError::Closed)),
            ]
        );
    }

    /// The first step of a stop waits for nothing: an idle thread ends by
    /// itself meanwhile, so the wait that follows, even with no time left,
    /// finds it ended; a push in between answers `Closed`.
    #[test]
    fn begin_stop_lets_an_idle_worker_end_before_the_wait() {
        let log = Log::default();
        let (worker, _threads) = recording(None);
        worker.push(job(&log));
        assert!(wait_for(|| answers(&log).len() == 1));
        worker.begin_stop();
        let late = job(&log);
        let tl = late.ticket;
        worker.push(late);
        assert_eq!(answers(&log)[1], (tl, Err(HostError::Closed)));
        thread::sleep(Duration::from_millis(200));
        assert!(worker.stop(Duration::ZERO), "ended during the first step");
    }

    /// The worker runs at user-initiated QoS, below every frame thread,
    /// whatever class its maker runs at.
    #[test]
    fn the_worker_runs_at_user_initiated_qos() {
        kui_frame::qos::set_current_thread_user_interactive().expect("the maker's class");
        let (tx, classes) = mpsc::channel();
        let tx = StdMutex::new(tx);
        let worker = HostWorker::new(Box::new(move |job: HostJob| {
            let _ = tx
                .lock()
                .unwrap()
                .send(kui_frame::qos::current_thread_is_user_initiated());
            job.answer(Ok(HostReply::Done));
        }));
        let log = Log::default();
        worker.push(job(&log));
        assert_eq!(classes.recv_timeout(Duration::from_secs(2)), Ok(true));
        assert!(worker.stop(Duration::from_secs(1)));
    }

    /// A sink nobody wants any more: its requester has gone.
    struct Gone(Ticket, Log);

    impl ReplySink for Gone {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            Box::new(Record(self.0, self.1)).reply(result);
        }

        fn wanted(&self) -> bool {
            false
        }
    }

    /// B2a's ruling (a request lives as long as its state): the worker
    /// drops a job nobody wants any more, unrun and unanswered, at its
    /// turn; the jobs around it run, in order.
    #[test]
    fn a_job_nobody_wants_drops_unrun() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        let (before, after) = (job(&log), job(&log));
        let mut gone = HostJob::new(OpenUrl::web("https://b.example").into(), None);
        gone.reply = Some(Box::new(Gone(gone.ticket, Arc::clone(&log))));
        let expected = vec![before.ticket, after.ticket];
        worker.push(before);
        worker.push(gone);
        worker.push(after);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(Duration::from_secs(1)));
        let tickets: Vec<Ticket> = answers(&log).iter().map(|(ticket, _)| *ticket).collect();
        assert_eq!(tickets, expected);
        assert_eq!(threads.lock().unwrap().len(), 2, "two jobs ran");
    }
}
