//! A window's requests to the OS (host-seam note §3.2, B1a).
//!
//! The window's [`HostOutbox`], and [`HostCall`], which a view starts like
//! kui-tokio's `Call` and whose answer lands in the state's [`Remote`].
//! The data is kui-types' (`kui_types::host`, re-exported here): kui-core
//! builds requests and kui-host runs them, and neither names the other.
//!
//! - **The outbox** is the window's queue of the requests its app code
//!   started: an `Arc` that the window's `Phases` and every [`HostCall`]
//!   hold, so a call can start, cancel or drop from inside `Lease::update`,
//!   an inbox's apply or a state's removal, none of which has the lease.
//!   The window's hand-off takes its jobs at the end of a step
//!   ([`HostOutbox::take_into`]); a step with no request costs one relaxed
//!   load ([`HostOutbox::is_waiting`]) and allocates nothing.
//! - **A call** stamps each start with the next [`ReqId`] and a process-wide
//!   [`Ticket`], and sets its remote pending in the same frame, keeping the
//!   value it showed. [`HostCall::try_start`] refuses while a request is
//!   pending ([`HostRefused::Busy`]: a panel, a Keychain write);
//!   [`HostCall::start`] supersedes it, queueing a cancel of the old
//!   request's work just before the new request. Once the outbox has
//!   closed, either is refused [`HostRefused::Closed`] and changes nothing.
//! - **The answer** comes back through a one-reply inbox
//!   ([`crate::remote::Newer`]) that the state owns and applies with
//!   [`Reply::apply`]: it is never full, so the host never waits on the UI,
//!   and a stale answer (cancelled, superseded) changes and marks nothing.
//!   The conversion from [`HostReply`] to the call's type runs on the
//!   answering thread; [`HostError::Closed`] and [`HostError::Lost`] become
//!   [`Failure::Closed`] and [`Failure::Lost`], and every other error
//!   [`Failure::App`].
//! - **No request hangs:** a job dropped unanswered answers `Lost`
//!   ([`HostJob`]), and the outbox answers `Closed` for each job it still
//!   holds when it closes or drops.
//! - **No needless cancel:** a call sends a cancel (a superseding start,
//!   [`HostCall::cancel`], a dropped call) only for a request whose answer
//!   has not come, so removing a state whose request has settled sends the
//!   host nothing.
//!
//! **One window, one thread.** A call belongs to the window whose lease made
//! it ([`crate::phase::Lease::host_call`]), and is started on that window's
//! UI thread.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub use kui_types::host::{
    Executor, FromReply, HostError, HostJob, HostReply, HostRequest, OpenUrl, ReplySink, Ticket,
};

use crate::cells::Local;
use crate::inbox::InboxTx;
use crate::phase::Marks;
use crate::remote::{Failure, Newer, Remote, Reply, ReqId};

/// Why a [`HostCall`] start did nothing. kui-tokio's `Refused` stays its
/// own: its `Full` and `Backlog` are its keyed calls'.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRefused {
    /// A request is pending ([`HostCall::try_start`]): nothing changed.
    Busy,
    /// The window's host has ended: nothing was sent and nothing changed,
    /// the remote included.
    Closed,
}

impl fmt::Display for HostRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "a request is pending",
            Self::Closed => "the window's host has ended",
        })
    }
}

impl std::error::Error for HostRefused {}

/// A window's queue of the requests its app code started, until the
/// window's hand-off takes them. See the module doc.
///
/// A short lock that only the window's own thread takes in practice,
/// plus a relaxed flag set while jobs wait.
#[derive(Default)]
pub struct HostOutbox {
    queue: Mutex<Queue>,
    /// Set by a push, cleared by a take: the hand-off's one load.
    waiting: AtomicBool,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<HostJob>,
    closed: bool,
}

impl HostOutbox {
    /// An open, empty outbox. It allocates nothing until its first job.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Push the jobs `push` adds, unless the outbox has closed: then `push`
    /// is not called (no job is made, so no sink answers), and false.
    fn push_with(&self, push: impl FnOnce(&mut Vec<HostJob>)) -> bool {
        let mut queue = self.lock();
        if queue.closed {
            return false;
        }
        push(&mut queue.jobs);
        if !queue.jobs.is_empty() {
            self.waiting.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Queue `request` with no reply: nobody waits for its answer, and
    /// an error is the executor's to log. Returns its ticket, or `None`
    /// once the outbox has closed (the request drops here).
    pub fn send(&self, request: HostRequest) -> Option<Ticket> {
        let ticket = Ticket::next();
        self.push_with(|jobs| {
            jobs.push(HostJob {
                ticket,
                window: None,
                request,
                reply: None,
            });
        })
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

    /// Close the outbox, as its window's host ends: later starts are
    /// refused [`HostRefused::Closed`], and each job still waiting answers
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

/// The last request a call sent: what its cancel needs.
#[derive(Debug, Clone, Copy)]
struct Sent {
    req: ReqId,
    ticket: Ticket,
    on: Executor,
}

/// A view's end of a host request: no lock held across app code, no wait.
///
/// Keep it in the state beside its remote (`Untracked<HostCall<T>>`); the
/// state owns its reply inbox ([`crate::phase::Lease::host_call`]).
///
/// **One call, one remote.** Pass the same remote to every start and
/// cancel: the busy check and the supersede read the remote they are
/// given.
///
/// A start costs a ticket (one relaxed increment), the reply sink's box
/// (one allocation, two reference-count increments), one push under the
/// outbox's lock (the job sits in the outbox's buffer, which grows only
/// when full), and one edit of the remote, plus the request's own strings.
/// Making the call allocates its answered stamp, once.
pub struct HostCall<T> {
    outbox: Arc<HostOutbox>,
    replies: InboxTx<Reply<T, HostError>, Newer>,
    /// The newest request id answered: each reply sink raises it on the
    /// answering thread, before its push. Relaxed: a stale read only
    /// sends a cancel the executor ignores.
    answered: Arc<AtomicU64>,
    stamped: u64,
    /// The last request sent, until a cancel ends it.
    last: Option<Sent>,
}

impl<T: FromReply> HostCall<T> {
    /// A call into `outbox` whose answers go to `replies`.
    pub(crate) fn new(
        outbox: Arc<HostOutbox>,
        replies: InboxTx<Reply<T, HostError>, Newer>,
    ) -> Self {
        Self {
            outbox,
            replies,
            answered: Arc::new(AtomicU64::new(0)),
            stamped: 0,
            last: None,
        }
    }

    /// Start `request` unless a request is pending ([`HostRefused::Busy`],
    /// and nothing changed): for a panel, a Keychain write, anything that
    /// must not run twice at once.
    ///
    /// # Errors
    ///
    /// [`HostRefused::Busy`] while `remote` is pending;
    /// [`HostRefused::Closed`] once the window's host has ended. Either
    /// way nothing was sent and nothing changed, `remote` included, and the
    /// request drops here.
    pub fn try_start(
        &mut self,
        remote: &mut Local<Remote<T, HostError>>,
        marks: &mut Marks,
        request: impl Into<HostRequest>,
    ) -> Result<ReqId, HostRefused> {
        if remote.current().is_pending() {
            return Err(HostRefused::Busy);
        }
        self.start(remote, marks, request)
    }

    /// Start `request`, superseding a pending one: its answer turns stale,
    /// and a cancel of its work goes just before the new request, in the
    /// same queue. The remote is pending from this frame, keeping the value
    /// it showed.
    ///
    /// # Errors
    ///
    /// [`HostRefused::Closed`] once the window's host has ended: nothing
    /// was sent and nothing changed, `remote` included (a pending request
    /// stays pending, for the `Closed` or `Lost` it is owed), and the
    /// request drops here, with the ticket it drew and the sink it boxed
    /// (which answers nothing).
    pub fn start(
        &mut self,
        remote: &mut Local<Remote<T, HostError>>,
        marks: &mut Marks,
        request: impl Into<HostRequest>,
    ) -> Result<ReqId, HostRefused> {
        let request = request.into();
        let req = ReqId::new(self.stamped + 1);
        let on = request.executor();
        let ticket = Ticket::next();
        // The superseded request: only while the remote still waits for it
        // and no answer to it has come.
        let pending = remote.current().pending();
        let old = self
            .last
            .filter(|sent| Some(sent.req) == pending && self.unanswered(sent));
        let sink = Box::new(InboxSink {
            replies: self.replies.clone(),
            answered: Arc::clone(&self.answered),
            req,
        });
        // The job is made inside the push, so a refused start makes none
        // and no sink answers for a request id the next start will reuse.
        let sent = self.outbox.push_with(|jobs| {
            if let Some(old) = old {
                jobs.push(cancel_job(old));
            }
            jobs.push(HostJob {
                ticket,
                window: None,
                request,
                reply: Some(sink),
            });
        });
        if !sent {
            return Err(HostRefused::Closed);
        }
        self.stamped += 1;
        self.last = Some(Sent { req, ticket, on });
        remote.edit(marks, |remote| remote.begin(req));
        Ok(req)
    }

    /// Drop the pending request: the remote goes back to the value it
    /// showed (`Ready`), or `Idle`, and a cancel of its work is queued
    /// unless its answer has already come (not yet applied). Its
    /// effect may still have happened (an open URL already handed to the
    /// OS). Returns the request dropped, or `None` (nothing changed) when
    /// nothing is pending. Once the window's host has ended the cancel is
    /// not sent, and the remote goes back all the same.
    pub fn cancel(
        &mut self,
        remote: &mut Local<Remote<T, HostError>>,
        marks: &mut Marks,
    ) -> Option<ReqId> {
        let req = remote.current().pending()?;
        if let Some(sent) = self.last.take_if(|sent| sent.req == req)
            && self.unanswered(&sent)
        {
            self.outbox.push_with(|jobs| jobs.push(cancel_job(sent)));
        }
        remote.edit(marks, |remote| remote.cancel());
        Some(req)
    }
}

impl<T> HostCall<T> {
    /// The ticket of the last request sent, until a cancel ends it.
    #[must_use]
    pub fn ticket(&self) -> Option<Ticket> {
        self.last.map(|sent| sent.ticket)
    }

    /// Whether no answer to `sent` has come yet (to it or to a later one).
    fn unanswered(&self, sent: &Sent) -> bool {
        self.answered.load(Ordering::Relaxed) < sent.req.get()
    }
}

impl<T> Drop for HostCall<T> {
    /// Its state was removed: queue a cancel of the last request sent,
    /// unless its answer has come. An answer racing the drop may still be
    /// cancelled; an executor ignores a cancel for a ticket it no longer
    /// holds.
    fn drop(&mut self) {
        if let Some(sent) = self.last.take()
            && self.unanswered(&sent)
        {
            self.outbox.push_with(|jobs| jobs.push(cancel_job(sent)));
        }
    }
}

impl<T> fmt::Debug for HostCall<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostCall")
            .field("stamped", &self.stamped)
            .field("last", &self.last.map(|sent| sent.ticket))
            .finish_non_exhaustive()
    }
}

/// A cancel of `sent`'s work, to its executor. Nobody waits for it.
fn cancel_job(sent: Sent) -> HostJob {
    HostJob::new(
        HostRequest::Cancel {
            ticket: sent.ticket,
            on: sent.on,
        },
        None,
    )
}

/// A call's reply sink: it converts the answer on the answering thread and
/// pushes it into the call's one-reply inbox.
struct InboxSink<T> {
    replies: InboxTx<Reply<T, HostError>, Newer>,
    /// The call's answered stamp ([`HostCall`]'s `answered`).
    answered: Arc<AtomicU64>,
    req: ReqId,
}

impl<T: FromReply> ReplySink for InboxSink<T> {
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
        let Self {
            mut replies,
            answered,
            req,
        } = *self;
        answered.fetch_max(req.get(), Ordering::Relaxed);
        drop(answered);
        let result = result.and_then(T::from_reply).map_err(failure);
        let mut displaced = None;
        // A folding inbox is never full; `Closed` means the state has gone,
        // and nobody waits. What the push displaces (an applied reply's
        // pooled value) drops here, on the answering thread.
        let _ = replies.try_push_with(|reply| {
            reply.req = req;
            displaced = reply.result.replace(result);
        });
        drop(displaced);
    }
}

/// The remote's failure for a host error: the host's own ends map to the
/// remote's (`Closed`, `Lost`), and every other error is the service's.
const fn failure(error: HostError) -> Failure<HostError> {
    match error {
        HostError::Closed => Failure::Closed,
        HostError::Lost => Failure::Lost,
        error => Failure::App(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cells::Changes;
    use crate::inbox::{Budget, Inbox};

    type Opened = Remote<(), HostError>;

    /// A call, its inbox and its remote, as a window's state holds them.
    struct Rig {
        outbox: Arc<HostOutbox>,
        call: HostCall<()>,
        inbox: Inbox<Reply<(), HostError>>,
        remote: Local<Opened>,
        marks: Marks,
        _changes: Changes,
    }

    impl Rig {
        fn new() -> Self {
            let changes = Changes::new(64, || {});
            let outbox = Arc::new(HostOutbox::new());
            let (inbox, replies) = Inbox::new(&changes, 1, Newer);
            Self {
                call: HostCall::new(Arc::clone(&outbox), replies),
                outbox,
                inbox,
                remote: Local::tracked(Remote::Idle, 7),
                marks: Marks::new(),
                _changes: changes,
            }
        }

        fn start(&mut self, url: &str) -> Result<ReqId, HostRefused> {
            self.call
                .start(&mut self.remote, &mut self.marks, OpenUrl::web(url))
        }

        fn take(&self) -> Vec<HostJob> {
            let mut jobs = Vec::new();
            self.outbox.take_into(&mut jobs);
            jobs
        }

        /// Apply what the inbox holds, as the window's ingest does.
        fn apply(&mut self) {
            let (remote, marks) = (&mut self.remote, &mut self.marks);
            self.inbox.drain(Budget::UNLIMITED, |reply| {
                reply.apply(remote, marks);
            });
        }

        fn remote(&mut self) -> Opened {
            self.remote.current().clone()
        }
    }

    fn cancels(jobs: &[HostJob]) -> Vec<Ticket> {
        jobs.iter()
            .filter_map(|job| match job.request {
                HostRequest::Cancel { ticket, on } => {
                    assert_eq!(on, Executor::Main);
                    Some(ticket)
                }
                _ => None,
            })
            .collect()
    }

    /// A start is pending in its own frame, leaves one job in the outbox
    /// for the hand-off, and its answer settles the remote.
    #[test]
    fn a_start_queues_one_job_and_its_answer_settles_the_remote() {
        let mut rig = Rig::new();
        assert!(!rig.outbox.is_waiting());
        assert_eq!(rig.start("https://a.example"), Ok(ReqId::new(1)));
        assert_eq!(
            rig.remote(),
            Opened::Pending {
                req: ReqId::new(1),
                last: None
            }
        );
        assert!(rig.outbox.is_waiting());
        let jobs = rig.take();
        assert!(!rig.outbox.is_waiting(), "the take clears the flag");
        assert_eq!(jobs.len(), 1);
        assert_eq!(Some(jobs[0].ticket), rig.call.ticket());
        assert_eq!(
            jobs[0].request,
            HostRequest::OpenUrl(OpenUrl::web("https://a.example"))
        );
        for job in jobs {
            assert!(job.answer(Ok(HostReply::Done)));
        }
        rig.apply();
        assert_eq!(
            rig.remote(),
            Opened::Ready {
                req: ReqId::new(1),
                value: ()
            }
        );
    }

    /// `start` over a pending request queues a cancel of its work just
    /// before the new request; the old answer, when it comes, is stale.
    /// Once the remote has settled, a start cancels nothing.
    #[test]
    fn a_superseding_start_cancels_the_old_request_first() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let first = rig.take();
        rig.start("https://b.example").unwrap();
        let second = rig.take();
        assert_eq!(cancels(&second), [first[0].ticket]);
        assert_eq!(second.len(), 2, "the cancel, then the request");
        assert!(matches!(second[0].request, HostRequest::Cancel { .. }));
        // The stale answer and the fresh one both land before an apply:
        // the fresh one wins whatever the order.
        let [cancel, fresh] = <[HostJob; 2]>::try_from(second).unwrap();
        drop(cancel);
        fresh.answer(Ok(HostReply::Done));
        for job in first {
            job.answer(Err(HostError::NoHandler));
        }
        rig.apply();
        assert_eq!(
            rig.remote(),
            Opened::Ready {
                req: ReqId::new(2),
                value: ()
            }
        );
        rig.start("https://c.example").unwrap();
        assert!(cancels(&rig.take()).is_empty(), "nothing pending to cancel");
    }

    #[test]
    fn try_start_refuses_while_pending_and_changes_nothing() {
        let mut rig = Rig::new();
        let (remote, marks) = (&mut rig.remote, &mut rig.marks);
        assert_eq!(
            rig.call
                .try_start(remote, marks, OpenUrl::web("https://a.example")),
            Ok(ReqId::new(1))
        );
        let marked = marks.srcs().len();
        assert_eq!(
            rig.call
                .try_start(remote, marks, OpenUrl::web("https://b.example")),
            Err(HostRefused::Busy)
        );
        assert_eq!(marks.srcs().len(), marked, "a refusal marks nothing");
        assert_eq!(rig.take().len(), 1, "and queues nothing");
    }

    /// A cancel restores the value shown and queues a cancel of the work;
    /// the late answer to it changes nothing.
    #[test]
    fn a_cancel_restores_the_last_value_and_queues_a_cancel() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        rig.take().pop().unwrap().answer(Ok(HostReply::Done));
        rig.apply();
        rig.start("https://b.example").unwrap();
        let late = rig.take();
        let (remote, marks) = (&mut rig.remote, &mut rig.marks);
        assert_eq!(rig.call.cancel(remote, marks), Some(ReqId::new(2)));
        assert_eq!(rig.call.cancel(remote, marks), None, "nothing pending");
        assert_eq!(cancels(&rig.take()), [late[0].ticket]);
        assert_eq!(rig.call.ticket(), None);
        for job in late {
            job.answer(Err(HostError::Denied));
        }
        rig.apply();
        assert_eq!(
            rig.remote(),
            Opened::Ready {
                req: ReqId::new(2),
                value: ()
            },
            "back to the value shown; the late answer is stale"
        );
    }

    /// The host's own ends map to the remote's; every other error is the
    /// service's own.
    #[test]
    fn errors_map_to_the_remotes_failures() {
        for (error, failure) in [
            (HostError::Lost, Failure::Lost),
            (HostError::Closed, Failure::Closed),
            (HostError::NoHandler, Failure::App(HostError::NoHandler)),
            (
                HostError::Invalid("the URL has no host"),
                Failure::App(HostError::Invalid("the URL has no host")),
            ),
        ] {
            let mut rig = Rig::new();
            rig.start("https://a.example").unwrap();
            rig.take().pop().unwrap().answer(Err(error));
            rig.apply();
            assert_eq!(
                rig.remote().error(),
                Some(&failure),
                "{error:?} becomes {failure:?}"
            );
        }
    }

    /// A job dropped unanswered settles its remote `Lost`.
    #[test]
    fn a_job_dropped_unanswered_settles_lost() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        drop(rig.take());
        rig.apply();
        assert_eq!(rig.remote().error(), Some(&Failure::Lost));
    }

    /// Once closed, a start is refused `Closed` and changes nothing, and
    /// the jobs still waiting answer `Closed`. A refused start makes no
    /// job, so nothing answers for its request id, which the next start
    /// would reuse.
    #[test]
    fn a_closed_outbox_refuses_starts_and_answers_what_waits_closed() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        rig.outbox.close();
        assert!(rig.outbox.is_closed());
        assert!(!rig.outbox.is_waiting());
        let marked = rig.marks.srcs().len();
        assert_eq!(rig.start("https://b.example"), Err(HostRefused::Closed));
        assert_eq!(rig.marks.srcs().len(), marked, "a refusal marks nothing");
        assert!(rig.take().is_empty());
        assert_eq!(rig.outbox.send(HostRequest::Activate), None);
        rig.apply();
        assert_eq!(
            rig.remote(),
            Opened::Failed {
                req: ReqId::new(1),
                error: Failure::Closed,
                last: None
            },
            "the waiting job answered Closed, and no refused start answered"
        );
    }

    /// Dropping a call (its state removed) queues a cancel of its last
    /// request; a call that never sent queues nothing.
    #[test]
    fn a_dropped_call_cancels_its_last_request() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let sent = rig.take();
        let Rig { outbox, call, .. } = rig;
        drop(call);
        let mut jobs = Vec::new();
        outbox.take_into(&mut jobs);
        assert_eq!(cancels(&jobs), [sent[0].ticket]);
        let (_inbox, replies) = Inbox::new(&Changes::new(64, || {}), 1, Newer);
        drop(HostCall::<()>::new(Arc::clone(&outbox), replies));
        assert!(!outbox.is_waiting(), "a call that never sent is silent");
    }

    /// A call cancels only what is unanswered: once its request has an
    /// answer (applied or not), no superseding start, drop or cancel
    /// queues a cancel. The unanswered control cancels on a start and a
    /// drop (and `a_cancel_restores_the_last_value_and_queues_a_cancel` on
    /// a cancel).
    #[test]
    fn an_answered_request_is_never_cancelled() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        rig.take().pop().unwrap().answer(Ok(HostReply::Done));
        // Answered, not yet applied: the remote still shows it pending.
        assert!(rig.remote().is_pending());
        rig.start("https://b.example").unwrap();
        let jobs = rig.take();
        assert_eq!(jobs.len(), 1);
        assert!(cancels(&jobs).is_empty(), "the answer has come");
        for job in jobs {
            job.answer(Ok(HostReply::Done));
        }
        let Rig { outbox, call, .. } = rig;
        drop(call);
        assert!(!outbox.is_waiting(), "nor on drop");

        // Nor a cancel: only the remote goes back.
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        rig.take().pop().unwrap().answer(Ok(HostReply::Done));
        let (remote, marks) = (&mut rig.remote, &mut rig.marks);
        assert_eq!(rig.call.cancel(remote, marks), Some(ReqId::new(1)));
        assert!(
            !rig.outbox.is_waiting(),
            "no cancel for an answered request"
        );

        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let first = rig.take();
        rig.start("https://b.example").unwrap();
        let second = rig.take();
        assert_eq!(cancels(&second), [first[0].ticket], "unanswered: cancelled");
        let Rig { outbox, call, .. } = rig;
        drop(call);
        let mut jobs = Vec::new();
        outbox.take_into(&mut jobs);
        assert_eq!(cancels(&jobs), [second[1].ticket], "and on drop");
    }

    /// Once closed, a cancel still restores the remote (it sends nothing):
    /// the request it drops gets its `Closed` or `Lost` as a stale answer.
    #[test]
    fn a_cancel_on_a_closed_outbox_restores_the_remote() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let taken = rig.take();
        rig.outbox.close();
        let (remote, marks) = (&mut rig.remote, &mut rig.marks);
        assert_eq!(rig.call.cancel(remote, marks), Some(ReqId::new(1)));
        assert_eq!(rig.remote(), Opened::Idle, "back to what it showed");
        assert!(!rig.outbox.is_waiting());
        assert!(rig.take().is_empty(), "no cancel was queued");
        drop(taken);
        rig.apply();
        assert_eq!(rig.remote(), Opened::Idle, "the Lost is stale");
    }

    /// The hand-off's take keeps the order within and across takes: into
    /// an empty buffer it swaps (the outbox keeps the hand-off's spare),
    /// into one that holds jobs it appends.
    #[test]
    fn the_take_keeps_the_order() {
        let outbox = HostOutbox::new();
        let tickets: Vec<_> = (0..3)
            .map(|_| outbox.send(HostRequest::Activate).unwrap())
            .collect();
        let mut jobs = Vec::with_capacity(8);
        assert_eq!(outbox.take_into(&mut jobs), 3);
        assert_eq!(jobs.iter().map(|j| j.ticket).collect::<Vec<_>>(), tickets);
        let more = outbox.send(HostRequest::Activate).unwrap();
        assert_eq!(outbox.take_into(&mut jobs), 1);
        assert_eq!(jobs.len(), 4, "appended");
        assert_eq!(jobs.last().map(|j| j.ticket), Some(more));
        assert_eq!(outbox.take_into(&mut jobs), 0, "nothing waits");
        assert!(jobs.iter().all(|job| job.reply.is_none()));
    }

    /// An outbox dropped with jobs in it answers them `Closed`.
    #[test]
    fn an_outbox_dropped_with_jobs_answers_closed() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let Rig {
            outbox,
            call,
            mut inbox,
            mut remote,
            mut marks,
            ..
        } = rig;
        drop(call);
        drop(outbox);
        inbox.drain(Budget::UNLIMITED, |reply| {
            reply.apply(&mut remote, &mut marks);
        });
        assert_eq!(remote.current().error(), Some(&Failure::Closed));
    }
}
