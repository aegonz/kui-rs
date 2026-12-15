//! A window's requests to the OS (host-seam note §3.2, B1a, B1b).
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
//!   The window's hand-off takes its jobs at the end of each step that ran
//!   app code ([`HostOutbox::take_into`]); a step with no request costs one
//!   relaxed load ([`HostOutbox::is_waiting`]) and allocates nothing.
//! - **A call** stamps each start with the next [`ReqId`] and a process-wide
//!   [`Ticket`], and sets its remote pending in the same frame, keeping the
//!   value it showed. [`HostCall::try_start`] refuses while a request is
//!   pending ([`HostRefused::Busy`]: a panel, a Keychain write);
//!   [`HostCall::start`] supersedes it, ending the old request's work just
//!   before the new request. Once the outbox has closed, either is refused
//!   [`HostRefused::Closed`] and changes nothing. A call takes only an
//!   [`Ask`], a request that names its answer's type, so app code never
//!   starts a cancel.
//! - **A cancel** (a superseding start, [`HostCall::cancel`], a dropped
//!   call) whose request still waits in the outbox removes it there,
//!   unanswered, and sends nothing ([`HostJob::queue_into`]): a request
//!   started and ended in one step never leaves the window. Otherwise the
//!   cancel follows it to its executor, in the same queue.
//! - **The answer** comes back through a one-reply inbox
//!   ([`crate::remote::Newer`]) that the state owns and applies with
//!   [`Reply::apply`]: it is never full, so the host never waits on the UI,
//!   and a stale answer (cancelled, superseded) changes and marks nothing.
//!   The conversion from [`HostReply`] to the call's type runs on the
//!   answering thread; [`HostError::Closed`] and [`HostError::Lost`] become
//!   [`Failure::Closed`] and [`Failure::Lost`], and every other error
//!   [`Failure::App`]. A conversion that panics answers `Lost` as it
//!   unwinds, so the remote never waits for ever.
//! - **No request hangs:** a job dropped unanswered answers `Lost`
//!   ([`HostJob`]), and the outbox answers `Closed` for each job it still
//!   holds when it closes or drops. The window's last hand-off runs as its
//!   loop ends, after its close handlers, and its `Phases` close the outbox
//!   as they drop afterwards, so a call that outlives its window is refused
//!   `Closed`.
//! - **A request lives as long as its state** (B2a's ruling, host-seam
//!   note §3.2's cancellation table). A state that drops while its request
//!   still waits for an executor cancels it: in a live window its drop
//!   sends the cancel; when the window closes, the outbox has closed and
//!   no cancel can leave, so the executor reads the state's inbox closed
//!   just before it would run the job ([`ReplySink::wanted`]) and drops it
//!   unrun. A request that must outlive its window goes through the app
//!   scope's handle, or through `Lease::host_send`, which asks for the
//!   effect alone.
//! - **No needless cancel:** a call sends a cancel (a superseding start,
//!   [`HostCall::cancel`], a dropped call) only for a request whose answer
//!   has not come, so removing a state whose request has settled sends the
//!   host nothing.
//!
//! **One window, one thread.** A call belongs to the window whose lease made
//! it ([`crate::phase::Lease::host_call`]), and is started on that window's
//! UI thread.

mod outbox;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use kui_types::host::{
    Activate, Ask, Executor, FromReply, HostError, HostJob, HostReply, HostRequest, OpenPanel,
    OpenUrl, ReplySink, Reveal, SavePanel, Ticket,
};
pub use outbox::HostOutbox;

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

/// The window's outbox as its `Phases` hold it: the one handle that
/// closes it as it drops (the window has gone), so a call that outlives
/// its window is refused [`HostRefused::Closed`] and the jobs left answer
/// `Closed`. Every [`HostCall`] holds a plain clone of the `Arc`.
#[derive(Debug, Default)]
pub(crate) struct WindowOutbox(Arc<HostOutbox>);

impl WindowOutbox {
    /// The outbox.
    pub(crate) const fn get(&self) -> &Arc<HostOutbox> {
        &self.0
    }
}

impl Drop for WindowOutbox {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The last request a call sent: what its cancel needs.
#[derive(Debug, Clone, Copy)]
struct Sent {
    req: ReqId,
    ticket: Ticket,
    on: Executor,
    /// Its cancel wakes the executor ([`HostRequest::ends_while_running`]).
    wakes: bool,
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
    /// answering thread, after its conversion and before its push.
    /// Relaxed: a stale read only sends a cancel the executor ignores.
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
    /// must not run twice at once. Like every request a view starts, it
    /// lives as long as the view's state: one still queued when the state
    /// goes is dropped unrun. A write that must land even then is sent for
    /// its effect instead (`Lease::host_send`).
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
        request: impl Ask<Answer = T>,
    ) -> Result<ReqId, HostRefused> {
        if remote.current().is_pending() {
            return Err(HostRefused::Busy);
        }
        self.start(remote, marks, request)
    }

    /// Start `request`, superseding a pending one: its answer turns stale,
    /// and its work ends just before the new request. Still in the
    /// window's outbox (started in this step), it is removed there,
    /// unanswered; otherwise a cancel of its work goes just before the new
    /// request, in the same queue. The remote is pending from this frame,
    /// keeping the value it showed.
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
        request: impl Ask<Answer = T>,
    ) -> Result<ReqId, HostRefused> {
        self.start_request(remote, marks, HostRequest::from_ask(request))
    }

    /// [`Self::start`] for the request an [`Ask`] made (tests pair it with
    /// an answer type of their own).
    fn start_request(
        &mut self,
        remote: &mut Local<Remote<T, HostError>>,
        marks: &mut Marks,
        request: HostRequest,
    ) -> Result<ReqId, HostRefused> {
        // A request lives as long as its state (B2a): with the call's inbox
        // gone (`let (call, _) = lease.host_call()`), every request it
        // starts would be dropped unrun.
        debug_assert!(
            !self.replies.is_closed(),
            "this call's inbox was dropped: its requests would never run; keep the inbox in the call's state"
        );
        let req = ReqId::new(self.stamped + 1);
        let on = request.executor();
        let wakes = request.ends_while_running();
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
            let removed = old.and_then(|old| cancel_job(old).queue_into(jobs));
            jobs.push(HostJob {
                ticket,
                window: None,
                request,
                reply: Some(sink),
            });
            removed
        });
        if !sent {
            return Err(HostRefused::Closed);
        }
        self.stamped += 1;
        self.last = Some(Sent {
            req,
            ticket,
            on,
            wakes,
        });
        remote.edit(marks, |remote| remote.begin(req));
        Ok(req)
    }

    /// Drop the pending request: the remote goes back to what it showed
    /// (the failure it retried, else its value, else `Idle`), and its work
    /// ends unless its answer has already come (not yet applied): removed
    /// from the window's outbox when it still waits there, else by a cancel
    /// queued after it. Its effect may still have happened (an open URL
    /// already handed to the OS). Returns the request dropped, or `None`
    /// (nothing changed) when nothing is pending. Once the window's host has
    /// ended the cancel is not sent, and the remote goes back all the same.
    pub fn cancel(
        &mut self,
        remote: &mut Local<Remote<T, HostError>>,
        marks: &mut Marks,
    ) -> Option<ReqId> {
        let req = remote.current().pending()?;
        if let Some(sent) = self.last.take_if(|sent| sent.req == req)
            && self.unanswered(&sent)
        {
            self.outbox
                .push_with(|jobs| cancel_job(sent).queue_into(jobs));
        }
        remote.edit(marks, |remote| remote.cancel());
        Some(req)
    }
}

impl<T> HostCall<T> {
    /// The ticket of the last request sent, until a cancel ends it: for
    /// logs and tests, to match the job a host received. App code cannot
    /// cancel by it: no [`Ask`] is a cancel, so only this call ends its
    /// request.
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
    /// Its state was removed: end the last request sent, unless its answer
    /// has come (removed from the outbox when it still waits there, else
    /// by a cancel). An answer racing the drop may still be cancelled; an
    /// executor ignores a cancel for a ticket it no longer holds.
    fn drop(&mut self) {
        if let Some(sent) = self.last.take()
            && self.unanswered(&sent)
        {
            self.outbox
                .push_with(|jobs| cancel_job(sent).queue_into(jobs));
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

/// A cancel of `sent`'s work, to its executor, which it wakes when the
/// executor can end that work (a panel showing). Nobody waits for it.
/// Taken in by [`HostJob::queue_into`], which removes `sent` instead while
/// it still waits.
fn cancel_job(sent: Sent) -> HostJob {
    HostJob::new(
        HostRequest::Cancel {
            ticket: sent.ticket,
            on: sent.on,
            wakes: sent.wakes,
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
        // The conversion first, under a guard: a conversion that panics
        // answers `Lost` as it unwinds (the job it unwinds through answers
        // nothing more: its sink is gone), so the remote never waits for
        // ever.
        let mut guard = LostOnUnwind(Some(*self));
        let result = result.and_then(T::from_reply).map_err(failure);
        if let Some(sink) = guard.0.take() {
            sink.deliver(result);
        }
    }

    /// The state still owns the call's inbox. Once it has gone (removed,
    /// or its window closed) nobody can see the answer, and the executor
    /// drops the job unrun: the cancel the call's drop could not send
    /// (its window's outbox had closed).
    fn wanted(&self) -> bool {
        !self.replies.is_closed()
    }
}

impl<T: FromReply> InboxSink<T> {
    /// Raise the call's answered stamp, then push `result` into its inbox.
    /// The stamp first: once the answer can be seen, no cancel follows it.
    fn deliver(self, result: Result<T, Failure<HostError>>) {
        let Self {
            mut replies,
            answered,
            req,
        } = self;
        answered.fetch_max(req.get(), Ordering::Relaxed);
        drop(answered);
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

/// An [`InboxSink`] whose conversion is running: it answers `Lost` if it
/// drops still holding the sink (the conversion unwound).
struct LostOnUnwind<T: FromReply>(Option<InboxSink<T>>);

impl<T: FromReply> Drop for LostOnUnwind<T> {
    fn drop(&mut self) {
        if let Some(sink) = self.0.take() {
            sink.deliver(Err(Failure::Lost));
        }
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
    use std::path::PathBuf;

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
                HostRequest::Cancel { ticket, on, wakes } => {
                    assert!(!wakes, "an open URL cannot be ended once it runs");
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
                last: None,
                error: None,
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
        assert_eq!(rig.outbox.send(Activate), None);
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

    /// A call whose inbox was dropped (`let (call, _) = host_call()`) would
    /// start requests nobody wants, which its executor drops unrun: a
    /// debug build says so at the start.
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "this call's inbox was dropped")]
    fn a_start_with_its_inbox_dropped_panics_in_a_debug_build() {
        let changes = Changes::new(64, || {});
        let outbox = Arc::new(HostOutbox::new());
        let (inbox, replies) = Inbox::new(&changes, 1, Newer);
        let mut call = HostCall::<()>::new(Arc::clone(&outbox), replies);
        drop(inbox);
        let mut remote: Local<Opened> = Local::tracked(Remote::Idle, 7);
        let _ = call.start(
            &mut remote,
            &mut Marks::new(),
            OpenUrl::web("https://a.example"),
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

    /// A panel's cancel wakes its executor, which can close the panel as
    /// it shows; every way the call ends it (a superseding start, a cancel,
    /// the call's drop) marks it so.
    #[test]
    fn a_panels_cancels_wake_its_executor() {
        let changes = Changes::new(64, || {});
        let outbox = Arc::new(HostOutbox::new());
        let (_inbox, replies) = Inbox::new(&changes, 1, Newer);
        let mut call = HostCall::<Vec<PathBuf>>::new(Arc::clone(&outbox), replies);
        let mut remote = Local::tracked(Remote::Idle, 7);
        let mut marks = Marks::new();
        let take = || {
            let mut jobs = Vec::new();
            outbox.take_into(&mut jobs);
            jobs
        };
        let waking = |jobs: &[HostJob]| -> Vec<(Ticket, bool)> {
            jobs.iter()
                .filter_map(|job| match job.request {
                    HostRequest::Cancel { ticket, on, wakes } => {
                        assert_eq!(on, Executor::Main);
                        Some((ticket, wakes))
                    }
                    _ => None,
                })
                .collect()
        };
        call.start(&mut remote, &mut marks, OpenPanel::files())
            .unwrap();
        let first = take();
        call.start(&mut remote, &mut marks, OpenPanel::files())
            .unwrap();
        let second = take();
        assert_eq!(waking(&second), [(first[0].ticket, true)], "superseded");
        call.cancel(&mut remote, &mut marks).unwrap();
        assert_eq!(waking(&take()), [(second[1].ticket, true)], "cancelled");
        call.start(&mut remote, &mut marks, OpenPanel::folders())
            .unwrap();
        let third = take();
        drop(call);
        assert_eq!(waking(&take()), [(third[0].ticket, true)], "dropped");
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
        let tickets: Vec<_> = (0..3).map(|_| outbox.send(Activate).unwrap()).collect();
        let mut jobs = Vec::with_capacity(8);
        assert_eq!(outbox.take_into(&mut jobs), 3);
        assert_eq!(jobs.iter().map(|j| j.ticket).collect::<Vec<_>>(), tickets);
        let more = outbox.send(Activate).unwrap();
        assert_eq!(outbox.take_into(&mut jobs), 1);
        assert_eq!(jobs.len(), 4, "appended");
        assert_eq!(jobs.last().map(|j| j.ticket), Some(more));
        assert_eq!(outbox.take_into(&mut jobs), 0, "nothing waits");
        assert!(jobs.iter().all(|job| job.reply.is_none()));
    }

    /// Two starts in one step (no hand-off between): the first request
    /// still waits in the outbox, so the second removes it there,
    /// unanswered, and no cancel is queued. An executor that runs a batch
    /// in order never sees the first.
    #[test]
    fn two_starts_in_one_step_leave_only_the_second() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let first = rig.call.ticket().unwrap();
        rig.start("https://b.example").unwrap();
        let second = rig.call.ticket().unwrap();
        let jobs = rig.take();
        assert_eq!(
            jobs.iter().map(|job| job.ticket).collect::<Vec<_>>(),
            [second],
            "the first ({first:?}) was removed, and no cancel follows"
        );
        assert!(cancels(&jobs).is_empty());
        for job in jobs {
            job.answer(Ok(HostReply::Done));
        }
        rig.apply();
        assert_eq!(
            rig.remote(),
            Opened::Ready {
                req: ReqId::new(2),
                value: ()
            },
            "the removed request answered nothing"
        );
    }

    /// A start cancelled, or its call dropped, in the step that started it
    /// leaves the outbox empty: nothing reaches the host.
    #[test]
    fn a_request_ended_in_its_own_step_never_leaves() {
        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let (remote, marks) = (&mut rig.remote, &mut rig.marks);
        assert_eq!(rig.call.cancel(remote, marks), Some(ReqId::new(1)));
        assert!(!rig.outbox.is_waiting(), "the flag follows the queue");
        assert!(rig.take().is_empty(), "cancelled in its own step");
        assert_eq!(rig.remote(), Opened::Idle);

        let mut rig = Rig::new();
        rig.start("https://a.example").unwrap();
        let Rig { outbox, call, .. } = rig;
        drop(call);
        let mut jobs = Vec::new();
        assert_eq!(outbox.take_into(&mut jobs), 0, "dropped in its own step");
    }

    /// The answer type of a request whose conversion panics.
    #[derive(Debug)]
    struct Boom;

    impl FromReply for Boom {
        fn from_reply(_: HostReply) -> Result<Self, HostError> {
            panic!("the conversion panics");
        }
    }

    /// A conversion that panics answers `Lost` as it unwinds: the remote
    /// fails `Lost` and does not wait for ever, and the answered stamp is
    /// raised, so the call sends no cancel for it. The job it unwound
    /// through answers nothing more.
    #[test]
    fn a_panicking_conversion_answers_lost() {
        let changes = Changes::new(64, || {});
        let outbox = Arc::new(HostOutbox::new());
        let (mut inbox, replies) = Inbox::new(&changes, 1, Newer);
        let mut call = HostCall::<Boom>::new(Arc::clone(&outbox), replies);
        let mut remote = Local::tracked(Remote::<Boom, HostError>::Idle, 7);
        let mut marks = Marks::new();
        // No `Ask` answers a `Boom` (the trait is sealed): start the
        // request an `Ask` would make.
        let req = call
            .start_request(&mut remote, &mut marks, HostRequest::from_ask(Activate))
            .unwrap();
        let mut jobs = Vec::new();
        outbox.take_into(&mut jobs);
        let job = jobs.pop().unwrap();
        let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job.answer(Ok(HostReply::Done))
        }));
        assert!(answered.is_err(), "the conversion panicked");
        assert_eq!(call.cancel(&mut remote, &mut marks), Some(req));
        outbox.take_into(&mut jobs);
        assert!(jobs.is_empty(), "answered: no cancel follows it");
        let mut remote = Local::tracked(Remote::<Boom, HostError>::Idle, 7);
        call.start_request(&mut remote, &mut marks, HostRequest::from_ask(Activate))
            .unwrap();
        outbox.take_into(&mut jobs);
        let job = jobs.pop().unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            job.answer(Ok(HostReply::Done))
        }));
        let (remote_ref, marks_ref) = (&mut remote, &mut marks);
        inbox.drain(Budget::UNLIMITED, |reply| {
            reply.apply(remote_ref, marks_ref);
        });
        assert_eq!(remote.current().error(), Some(&Failure::Lost));
        assert!(!remote.current().is_pending(), "it waits no more");
    }

    /// The window's own handle closes the outbox as the window's `Phases`
    /// drop: a call that outlives them is refused `Closed`.
    #[test]
    fn the_windows_handle_closes_the_outbox_as_it_drops() {
        let owner = WindowOutbox::default();
        let outbox = Arc::clone(owner.get());
        assert!(!outbox.is_closed());
        drop(owner);
        assert!(outbox.is_closed());
        assert_eq!(outbox.send(Activate), None);
    }

    /// An outbox dropped with jobs in it answers them `Closed`.
    #[test]
    fn an_outbox_dropped_with_jobs_answers_closed() {
        type Log = Arc<std::sync::Mutex<Vec<Result<HostReply, HostError>>>>;
        struct Record(Log);
        impl ReplySink for Record {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(result);
            }
        }
        let seen = Log::default();
        let outbox = HostOutbox::new();
        let sink = Box::new(Record(Arc::clone(&seen)));
        assert!(
            outbox.push_with(|jobs| HostJob::new(Activate.into(), Some(sink)).queue_into(jobs))
        );
        drop(outbox);
        assert_eq!(*seen.lock().unwrap(), [Err(HostError::Closed)]);
    }
}
