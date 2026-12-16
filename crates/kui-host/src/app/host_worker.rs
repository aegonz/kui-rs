//! The host worker (host-seam note §3.2, "The worker"): the thread that
//! runs the jobs that may block, off the main thread and off every frame.
//!
//! The pattern is the alert sound's (`alert`): the thread is made for the
//! first job, parks with no timeout between jobs, and runs at
//! user-initiated QoS, below the main and frame threads. Jobs run one at a
//! time, in arrival order, each popped from the queue just before it runs
//! (so a cancel reaches every job behind a running one), each in its own
//! autorelease pool on macOS, so what a system call autoreleases is freed
//! after its job. A job that panics answers `Lost` (its drop), and the jobs
//! after it still run.
//!
//! **Never made inside a frame** (B6, F-715 (3)). A push from a frame-path
//! thread (a window's UI thread) that finds no thread queues its job and
//! asks the main executor, whose next pass makes the thread
//! ([`HostWorker::make_owed_thread`]): the first worker request costs its
//! frame one queue push, not a thread's creation. A push from any other
//! thread (the main thread, the exit hook's, a runtime's) that finds no
//! thread makes it at once, whoever queued the request that is waiting:
//! after the main executor has stopped, no pass comes for a hook's first
//! worker request, nor for a frame-path one queued before it. The thread
//! is made only for a request: a cancel that took out the one request
//! waiting leaves nothing to make it for.
//!
//! **Wakes.** A push wakes the thread only on its queue's clean-to-dirty
//! edge ([`JobQueue`]), and through `kui_types::wake_defer`: a UI thread's
//! hand-off runs inside its iteration's held-wake scope, so the unpark (a
//! system call of the class F-497 measured) goes when the iteration ends,
//! after the frame's present call. Anywhere else (a runtime worker, the
//! main thread) it goes at once. No worker service is latency-bound.
//!
//! **No thread.** When the OS refuses the thread, every job queued answers
//! `Unsupported` where the thread was to be made (the pusher's thread, or
//! the main executor's pass for a frame-path push): running it there would
//! block a frame. Each answer runs inside a catch of its own
//! (`host_seam::answer_each`, F-748), as the drain's do on the exiting
//! main thread: a panicking sink neither stops the answers after it nor
//! unwinds out of the pass (whose run-loop callback would abort) or the
//! exit's steps.
//!
//! **At exit, the drain** ([`HostWorker::stop`], B6): the queue is sealed,
//! so every later push answers `Closed`, and the thread serves what is
//! queued, then ends. The caller waits for that within its bound; past it
//! the queue closes, what still waits answers `Lost`, and the thread ends
//! after its current job, detached if it is still blocked (a prompt the
//! user never answers). A request sent for its effect (a Keychain write
//! from a close handler) is so served after the window has gone. The
//! thread learns of the seal and the close from its own pop, under the
//! queue's lock ([`JobQueue::serve`]): no flag is published apart from the
//! lock. A thread a racing push is still making is waited out (the
//! thread's cell is a `OnceLock`, whose init the stop joins), so no thread
//! made during a stop goes unjoined.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock, mpsc};
use std::task::{Wake, Waker};
use std::thread::{self, JoinHandle, Thread};
use std::time::Duration;

use kui_types::host::{HostError, HostJob};
use kui_types::{FramePath, wake_defer};
use parking_lot::Mutex;

use crate::app::host_seam::{RunWorker, answer_each};
use crate::app::job_queue::JobQueue;

/// The worker's queue and thread. Any thread pushes; one thread runs.
pub(crate) struct HostWorker {
    shared: Arc<Shared>,
    /// The thread, made for the first job; `None` when the OS refused it,
    /// or when the run ended before any job came.
    thread: OnceLock<Option<Running>>,
    /// Tests: the OS refuses the thread ([`Self::refusing`]).
    #[cfg(test)]
    refused: bool,
}

/// What the worker's thread shares with its pushers.
struct Shared {
    /// Sealed by [`HostWorker::stop`] (the thread ends once a pop finds
    /// it empty), closed by [`HostWorker::begin_stop`] or past the stop's
    /// bound (the thread ends at its next pop).
    queue: JobQueue,
    run: RunWorker,
    /// How many times the thread has parked (tests: an idle worker stays
    /// parked).
    #[cfg(test)]
    parks: std::sync::atomic::AtomicU32,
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
    /// A worker that runs each job with `run`, on a thread made for the
    /// first job.
    pub(crate) fn new(run: RunWorker) -> Self {
        Self {
            shared: Arc::new(Shared {
                queue: JobQueue::default(),
                run,
                #[cfg(test)]
                parks: std::sync::atomic::AtomicU32::new(0),
            }),
            thread: OnceLock::new(),
            #[cfg(test)]
            refused: false,
        }
    }

    /// A worker whose thread the OS refuses (tests).
    #[cfg(test)]
    pub(crate) fn refusing(run: RunWorker) -> Self {
        Self {
            refused: true,
            ..Self::new(run)
        }
    }

    /// Any thread: queue `job` for the worker ([`JobQueue::push`]: a cancel
    /// whose request still waits removes it), and wake the thread when the
    /// queue was clean. After [`Self::stop`] the job answers `Closed` (the
    /// queue is sealed, under its lock, before the thread is told).
    ///
    /// Returns whether the caller owes the main executor a signal: a push
    /// from a frame-path thread found no thread, and the executor's next
    /// pass makes it ([`Self::make_owed_thread`]). Any other thread makes
    /// it here, whenever a request waits with no thread: also one a
    /// frame-path push queued (the latch already set), whose pass may never
    /// come (the run ending).
    #[must_use = "a frame-path push that finds no thread must signal the main executor"]
    pub(crate) fn push(&self, job: HostJob) -> bool {
        let owed = self.shared.queue.push(job);
        match self.thread.get() {
            Some(made) => {
                if owed {
                    self.wake(made.as_ref());
                }
                false
            }
            None if FramePath::current().is_some() => owed,
            None => {
                self.make_owed_thread();
                false
            }
        }
    }

    /// The main executor's pass (and an off-frame push): make the thread
    /// when a request waits and none was made. One load when a thread
    /// exists, two when the latch is clear; the queue's lock when the latch
    /// is set with no thread, as a cancel may have taken out the request
    /// that set it ([`JobQueue::holds_request`], which then clears it).
    pub(crate) fn make_owed_thread(&self) {
        if self.thread.get().is_some()
            || !self.shared.queue.is_queued()
            || !self.shared.queue.holds_request()
        {
            return;
        }
        self.wake(self.thread.get_or_init(|| self.spawn()).as_ref());
    }

    /// Wake the thread to the jobs queued; with no thread (the OS refused
    /// it), they answer `Unsupported` here.
    fn wake(&self, made: Option<&Running>) {
        match made {
            Some(running) => wake_defer::wake(running.waker.clone()),
            None => self.refuse_queued(),
        }
    }

    /// The thread, parked; `None` (logged) when the OS refuses it.
    fn spawn(&self) -> Option<Running> {
        #[cfg(test)]
        if self.refused {
            tracing::warn!("no host worker thread (refused by a test)");
            return None;
        }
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

    /// How many times the thread has parked (tests).
    #[cfg(test)]
    pub(crate) fn parks(&self) -> u32 {
        self.shared.parks.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// No thread: every job queued answers `Unsupported`, here (the
    /// pusher's thread, or the main executor's pass), each inside a catch
    /// ([`answer_each`]).
    fn refuse_queued(&self) {
        let mut jobs = Vec::new();
        self.shared.queue.take(&mut jobs);
        answer_each(jobs, HostError::Unsupported);
    }

    /// A run that ended without a stop (the executor dropped): close the
    /// queue (what waits answers `Lost` here, each inside a catch,
    /// [`answer_each`], and a later push `Closed`), which ends the thread
    /// after its current job, and wake it, waiting for nothing. A thread a
    /// racing push is still making is waited out, then woken; with none
    /// made, none will be.
    pub(crate) fn begin_stop(&self) {
        let mut queued = Vec::new();
        self.shared.queue.close(&mut queued);
        answer_each(queued, HostError::Lost);
        if let Some(running) = self.thread.get_or_init(|| None) {
            running.waker.wake_by_ref();
        }
    }

    /// At exit, the drain: seal the queue (a later push answers `Closed`;
    /// a cancel still takes its request out), make the thread if a request
    /// waits and none was made (a frame-path push's, whose pass did not
    /// come),
    /// and wait up to `within` while it serves what is queued and ends.
    /// Past `within`, close the queue: what still waits answers `Lost`
    /// here, and the thread ends after its current job, detached. Returns
    /// whether it ended in time (or there was no thread). The answers it
    /// makes on the caller's thread (the exiting main thread) run each
    /// inside a catch ([`answer_each`]).
    pub(crate) fn stop(&self, within: Duration) -> bool {
        let waiting = self.shared.queue.seal();
        // Joins a racing push's init; makes the thread only for a request.
        let made = self
            .thread
            .get_or_init(|| if waiting { self.spawn() } else { None });
        let Some(running) = made else {
            // No thread: the OS refused it (what waits answers
            // `Unsupported`), or no request came (an inert cancel drops).
            let mut rest = Vec::new();
            self.shared.queue.close(&mut rest);
            answer_each(rest, HostError::Unsupported);
            return true;
        };
        running.waker.wake_by_ref();
        let Some((handle, end)) = running.end.lock().take() else {
            return true;
        };
        match end.recv_timeout(within) {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut rest = Vec::new();
                let left = self.shared.queue.close(&mut rest);
                answer_each(rest, HostError::Lost);
                running.waker.wake_by_ref();
                tracing::warn!(
                    ?within,
                    left,
                    "the host worker did not drain in time; the rest answered Lost, detached"
                );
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
    shared.queue.serve(
        |job| run_one(shared, job),
        || {
            #[cfg(test)]
            shared
                .parks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            thread::park();
        },
    );
}

/// Run one job, in its own autorelease pool on macOS. A panic answers
/// `Lost` (the job drops as it unwinds) and is logged; the thread goes on.
/// A job nobody wants any more drops unrun (`host_seam::wanted`). The
/// panic's payload drops inside a catch of its own, as on the main
/// executor: a payload whose drop panics must not end the thread.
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
    if let Err(payload) = ran {
        tracing::error!(?ticket, "a host worker job panicked; it answered Lost");
        crate::app::host_seam::drop_payload(payload);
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

    use kui_frame::counted;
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
                wakes: false,
            },
            None,
        )
    }

    /// Push from a thread off the frame path: the worker is made here, and
    /// nothing is owed to the main executor.
    fn push(worker: &HostWorker, job: HostJob) {
        assert!(!worker.push(job), "made at once off the frame path");
    }

    fn answers(log: &Log) -> Vec<(Ticket, Result<(), HostError>)> {
        log.lock().unwrap().clone()
    }

    /// How long a test waits for what must come, in counted time
    /// ([`counted`]): a stop of the test process does not spend it, and
    /// only a failing run waits it out.
    const WAIT: Duration = Duration::from_mins(1);

    /// The bound of a stop that must end in time: wall time, as the stop
    /// waits on its own clock, so a minute, which a stop of the test
    /// process rarely outlasts; only a failing run waits it out.
    const STOP: Duration = Duration::from_mins(1);

    /// Wait up to [`WAIT`] for `done`.
    fn wait_for(done: impl FnMut() -> bool) -> bool {
        counted::until(WAIT, done)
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
            push(&worker, job);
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
        assert!(worker.stop(STOP));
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
        push(&worker, job(&log));
        assert!(wait_for(|| answers(&log).len() == 1));
        *gate.0.lock().unwrap() = false;
        // Two jobs queue while the thread is parked (the unpark is held to
        // the scope's end), so it finds both when it wakes.
        let (first, second) = (job(&log), job(&log));
        let (t1, t2) = (first.ticket, second.ticket);
        {
            let _scope = wake_defer::scope();
            push(&worker, first);
            push(&worker, second);
        }
        assert!(
            wait_for(|| started.load(Ordering::SeqCst) == 2),
            "the first runs"
        );
        push(&worker, cancel(t2));
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(STOP));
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
        push(&worker, first);
        // The first may be running (held at the gate) or queued; the second
        // is queued behind it either way.
        push(&worker, second);
        push(&worker, cancel(t2));
        push(&worker, third);
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(STOP));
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
        push(&worker, boom);
        push(&worker, after);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log), [(tb, Err(HostError::Lost)), (ta, Ok(()))]);
        assert!(worker.stop(STOP));
    }

    /// A panic payload whose own drop panics.
    struct PanicsOnDrop;

    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            panic!("a planted panic in a payload's drop");
        }
    }

    /// F-723: a job panics with a payload whose drop panics too. The job
    /// answers `Lost`, the second panic stays inside the worker, and the
    /// next job still runs on the same thread.
    #[test]
    fn a_payload_whose_drop_panics_leaves_the_worker_running() {
        let log = Log::default();
        let threads = Arc::new(StdMutex::new(Vec::new()));
        let seen = Arc::clone(&threads);
        let worker = HostWorker::new(Box::new(move |job: HostJob| {
            if matches!(job.request, HostRequest::Activate(_)) {
                std::panic::panic_any(PanicsOnDrop);
            }
            seen.lock().unwrap().push(thread::current().id());
            job.answer(Ok(HostReply::Done));
        }));
        let first = job(&log);
        let mut boom = HostJob::new(kui_types::host::Activate.into(), None);
        boom.reply = Some(Box::new(Record(boom.ticket, Arc::clone(&log))));
        let after = job(&log);
        let (t1, tb, ta) = (first.ticket, boom.ticket, after.ticket);
        push(&worker, first);
        push(&worker, boom);
        push(&worker, after);
        assert!(wait_for(|| answers(&log).len() == 3), "the next job ran");
        assert_eq!(
            answers(&log),
            [(t1, Ok(())), (tb, Err(HostError::Lost)), (ta, Ok(()))]
        );
        let threads = threads.lock().unwrap().clone();
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0], threads[1], "one thread ran both");
        assert!(worker.stop(STOP));
    }

    /// A push inside a held-wake scope (a UI thread's iteration) holds its
    /// unpark until the scope ends; the job then runs.
    #[test]
    fn a_push_in_a_held_scope_wakes_the_worker_as_the_scope_ends() {
        let log = Log::default();
        let (worker, _threads) = recording(None);
        // The thread is made, and parks, before the scope opens: the
        // making's wake leaves a token its first park takes at once, so
        // the second park is the one with nothing to take (F-787).
        push(&worker, job(&log));
        assert!(wait_for(|| answers(&log).len() == 1 && worker.parks() >= 2));
        let held = job(&log);
        let ticket = held.ticket;
        {
            let _scope = wake_defer::scope();
            push(&worker, held);
            assert_eq!(wake_defer::counts().held, 1, "the push's unpark is held");
            thread::sleep(Duration::from_millis(30));
            assert_eq!(answers(&log).len(), 1, "the job waits for the unpark");
            assert_eq!(worker.parks(), 2, "still in its park");
        }
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log)[1], (ticket, Ok(())));
        assert!(worker.stop(STOP));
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
        push(&worker, running);
        // The thread popped the first job and is held at the gate.
        assert!(wait_for(|| started.load(Ordering::SeqCst) == 1));
        push(&worker, queued);
        assert!(!worker.stop(Duration::from_millis(20)), "still blocked");
        let late = job(&log);
        let tl = late.ticket;
        push(&worker, late);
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
        push(&worker, job(&log));
        assert!(wait_for(|| answers(&log).len() == 1));
        worker.begin_stop();
        let late = job(&log);
        let tl = late.ticket;
        push(&worker, late);
        assert_eq!(answers(&log)[1], (tl, Err(HostError::Closed)));
        assert!(wait_for(|| ended(&worker)), "it ends with no stop waiting");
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
        push(&worker, job(&log));
        assert_eq!(classes.recv_timeout(STOP), Ok(true));
        assert!(worker.stop(STOP));
    }

    /// A push from a frame-path thread (a window's UI thread) that finds
    /// no thread makes none: it owes the main executor a signal, once per
    /// clean queue, and the pass's `make_owed_thread` makes the thread,
    /// which serves every job queued meanwhile, in order.
    #[test]
    fn a_frame_path_push_leaves_the_thread_to_the_main_pass() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        let (first, second) = (job(&log), job(&log));
        let tickets = [first.ticket, second.ticket];
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(first), "owes the main executor");
            assert!(!worker.push(second), "the queue was not clean");
        }
        assert!(!worker.has_thread(), "no thread made inside the frame");
        worker.make_owed_thread();
        assert!(worker.has_thread());
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(
            answers(&log),
            tickets.map(|ticket| (ticket, Ok(()))),
            "in order"
        );
        assert_eq!(threads.lock().unwrap().len(), 2);
        // Once made, a frame-path push only wakes it.
        {
            let _frame = FramePath::Ui.enter();
            assert!(!worker.push(job(&log)));
        }
        assert!(wait_for(|| answers(&log).len() == 3));
        assert!(worker.stop(STOP));
    }

    /// The main pass makes no thread when no job waits.
    #[test]
    fn the_main_pass_makes_no_thread_for_nothing() {
        let (worker, _threads) = recording(None);
        worker.make_owed_thread();
        assert!(!worker.has_thread());
        assert!(worker.stop(Duration::ZERO), "nothing to wait for");
        assert!(!worker.has_thread(), "and no thread made by the stop");
        let log = Log::default();
        let late = job(&log);
        let ticket = late.ticket;
        assert!(!worker.push(late));
        assert_eq!(answers(&log), [(ticket, Err(HostError::Closed))]);
        assert!(!worker.has_thread(), "a push after the stop makes none");
    }

    /// The exit's drain: the stop seals the queue (a push answers
    /// `Closed`), and the thread serves what was queued, then ends, within
    /// the bound.
    #[test]
    fn the_drain_serves_what_is_queued_then_stops() {
        let log = Log::default();
        let gate = gate();
        let started = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (worker, threads) = recording_counted(Some(Arc::clone(&gate)), Arc::clone(&started));
        let (running, a, b) = (job(&log), job(&log), job(&log));
        let tickets = [running.ticket, a.ticket, b.ticket];
        push(&worker, running);
        assert!(wait_for(|| started.load(Ordering::SeqCst) == 1));
        push(&worker, a);
        push(&worker, b);
        let opener = {
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(30));
                open(&gate);
            })
        };
        assert!(worker.stop(STOP), "drained in time");
        opener.join().unwrap();
        assert_eq!(answers(&log), tickets.map(|ticket| (ticket, Ok(()))));
        assert_eq!(threads.lock().unwrap().len(), 3, "all three ran");
        let late = job(&log);
        let tl = late.ticket;
        push(&worker, late);
        assert_eq!(answers(&log)[3], (tl, Err(HostError::Closed)));
    }

    /// A stop whose jobs a frame-path push left with no thread (the main
    /// pass never came: the run was ending) makes the thread and serves
    /// them.
    #[test]
    fn a_stop_makes_the_thread_a_frame_push_left_owed() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        let queued = job(&log);
        let ticket = queued.ticket;
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(queued));
        }
        assert!(!worker.has_thread());
        assert!(worker.stop(STOP));
        assert_eq!(answers(&log), [(ticket, Ok(()))]);
        assert_eq!(threads.lock().unwrap().len(), 1);
    }

    /// A push off the frame path makes the thread whenever a request waits
    /// with none, also behind a frame-path push that set the latch and
    /// whose main pass has not come (an exit hook's request after a close
    /// handler's): both are served, in order, with no pass at all.
    #[test]
    fn an_off_frame_push_makes_the_thread_a_frame_push_left_owed() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        let (first, second) = (job(&log), job(&log));
        let tickets = [first.ticket, second.ticket];
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(first), "owes the main executor");
        }
        assert!(!worker.has_thread());
        push(&worker, second);
        assert!(worker.has_thread(), "made by the off-frame push");
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log), tickets.map(|ticket| (ticket, Ok(()))));
        assert_eq!(threads.lock().unwrap().len(), 2);
        assert!(worker.stop(STOP));
    }

    /// A frame-path request cancelled before the main pass came leaves no
    /// request: neither the pass nor the stop makes a thread for it, and a
    /// later request owes its signal again.
    #[test]
    fn a_cancelled_frame_path_request_makes_no_thread() {
        let log = Log::default();
        let (worker, threads) = recording(None);
        let gone = job(&log);
        let ticket = gone.ticket;
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(gone));
            assert!(!worker.push(cancel(ticket)), "the cancel owes nothing");
        }
        worker.make_owed_thread();
        assert!(!worker.has_thread(), "the pass made none");
        let next = job(&log);
        let next_ticket = next.ticket;
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(next), "a later request owes its signal");
            assert!(!worker.push(cancel(next_ticket)));
        }
        assert!(worker.stop(Duration::ZERO));
        assert!(!worker.has_thread(), "nor did the stop");
        assert!(answers(&log).is_empty(), "both were cancelled");
        assert!(threads.lock().unwrap().is_empty());
    }

    /// A sink that panics as it answers: app code (a future's waker).
    struct Boom;

    impl ReplySink for Boom {
        fn reply(self: Box<Self>, _: Result<HostReply, HostError>) {
            panic!("a planted panic in a reply sink");
        }
    }

    fn boom() -> HostJob {
        let mut job = HostJob::new(OpenUrl::web("https://boom.example").into(), None);
        job.reply = Some(Box::new(Boom));
        job
    }

    /// A refused thread: two frame-path requests, a panicking sink's first,
    /// queued with no thread.
    fn refused_with_two_queued(log: &Log) -> (HostWorker, Ticket) {
        let worker = HostWorker::refusing(Box::new(|job: HostJob| {
            job.answer(Ok(HostReply::Done));
        }));
        let after = job(log);
        let ticket = after.ticket;
        {
            let _frame = FramePath::Ui.enter();
            assert!(worker.push(boom()), "owes the main executor");
            assert!(!worker.push(after));
        }
        (worker, ticket)
    }

    /// Whether the thread was made and has ended (tests).
    fn ended(worker: &HostWorker) -> bool {
        worker
            .thread
            .get()
            .and_then(Option::as_ref)
            .is_some_and(|running| {
                running
                    .end
                    .lock()
                    .as_ref()
                    .is_some_and(|(handle, _)| handle.is_finished())
            })
    }

    /// F-748, the executor dropped without a stop (`begin_stop`, from its
    /// `Drop`): a panicking sink among the jobs still queued stops neither
    /// the `Lost` answers after it nor the wake that ends a parked thread.
    #[test]
    fn begin_stop_answers_past_a_panicking_sink_and_still_wakes() {
        let log = Log::default();
        let (worker, _threads) = recording(None);
        push(&worker, job(&log));
        assert!(wait_for(|| worker.parks() >= 1), "made, and parked");
        let after = job(&log);
        let ta = after.ticket;
        // The pushes' unparks are held to the scope's end: only the stop's
        // own wake reaches the parked thread.
        let _scope = wake_defer::scope();
        push(&worker, boom());
        push(&worker, after);
        worker.begin_stop();
        assert_eq!(answers(&log)[1..], [(ta, Err(HostError::Lost))]);
        assert!(wait_for(|| ended(&worker)), "woken, it found the close");
    }

    /// F-748, the drain past its bound: a panicking sink among the jobs
    /// still queued stops neither the stop nor the `Lost` answers after it.
    #[test]
    fn past_the_bound_a_panicking_sink_leaves_the_rest_answered_lost() {
        let log = Log::default();
        let gate = gate();
        let started = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (worker, _threads) = recording_counted(Some(Arc::clone(&gate)), Arc::clone(&started));
        let running = job(&log);
        let tr = running.ticket;
        push(&worker, running);
        assert!(wait_for(|| started.load(Ordering::SeqCst) == 1));
        let after = job(&log);
        let ta = after.ticket;
        push(&worker, boom());
        push(&worker, after);
        assert!(!worker.stop(Duration::from_millis(20)), "still blocked");
        assert_eq!(answers(&log), [(ta, Err(HostError::Lost))]);
        open(&gate);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert_eq!(answers(&log)[1], (tr, Ok(())));
    }

    /// F-748, the drain with no thread (the OS refused it at the stop): a
    /// panicking sink stops neither the stop nor the `Unsupported` answers
    /// after it.
    #[test]
    fn a_stop_with_no_thread_answers_past_a_panicking_sink() {
        let log = Log::default();
        let (worker, ticket) = refused_with_two_queued(&log);
        assert!(worker.stop(Duration::ZERO), "no thread to wait for");
        assert!(!worker.has_thread());
        assert_eq!(answers(&log), [(ticket, Err(HostError::Unsupported))]);
    }

    /// F-748, a refused thread on the main executor's pass: a panicking
    /// sink among the `Unsupported` answers does not unwind out of the
    /// pass (whose run-loop callback would abort), and the answers after it
    /// still go. A later push off the frame path is refused at once.
    #[test]
    fn a_refused_thread_answers_the_pass_past_a_panicking_sink() {
        let log = Log::default();
        let (worker, ticket) = refused_with_two_queued(&log);
        worker.make_owed_thread();
        assert!(!worker.has_thread(), "refused");
        assert_eq!(answers(&log), [(ticket, Err(HostError::Unsupported))]);
        let late = job(&log);
        let tl = late.ticket;
        push(&worker, late);
        assert_eq!(answers(&log)[1], (tl, Err(HostError::Unsupported)));
        assert!(worker.stop(Duration::ZERO));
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
        push(&worker, before);
        push(&worker, gone);
        push(&worker, after);
        assert!(wait_for(|| answers(&log).len() == 2));
        assert!(worker.stop(STOP));
        let tickets: Vec<Ticket> = answers(&log).iter().map(|(ticket, _)| *ticket).collect();
        assert_eq!(tickets, expected);
        assert_eq!(threads.lock().unwrap().len(), 2, "two jobs ran");
    }
}
