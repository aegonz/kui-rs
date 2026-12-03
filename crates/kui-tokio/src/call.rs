//! Calls: a [`Remote`] the UI starts and a task answers (k-design R3, R10,
//! R13.5).
//!
//! [`call`] makes the three ends: the UI's [`Call`], the reply [`Inbox`] a
//! state owns, and the task's [`Server`].
//!
//! - **One request slot, newest wins.** A `Call` writes one newest-mode
//!   slot ([`crate::outbox::newest`]), so at most one request waits and at
//!   most one runs: a remote only ever waits for its newest request.
//! - **Two starts.** [`Call::try_start`] refuses while a request is pending
//!   (a login, an order: anything with a side effect); [`Call::start`]
//!   supersedes it (a search as you type). Either stamps the next [`ReqId`]
//!   and sets the remote pending in the caller's own frame, or, once the
//!   server has gone, is refused [`Refused::Closed`] and changes nothing:
//!   the remote keeps what it showed (an earlier request's `Lost` stays,
//!   never turned into "never sent"). A slot is never full, so a call
//!   never fails with `Full`.
//! - **The server** runs one request at a time. A newer request, or a
//!   [`Call::cancel`], drops the one in flight on the worker; it gets no
//!   reply, and its effect may still have happened. Once the server has
//!   gone, a cancel is refused `Closed` and changes nothing, so the `Lost`
//!   the server's end answered still settles the remote.
//! - **The reply inbox** holds one reply, and a push folds into it, keeping
//!   the newer request's: it is never full, so the server never waits on
//!   the UI, and its first push asks a covered window to apply it at once.
//!   [`Reply::apply`] is the inbox's apply: a stale reply marks nothing,
//!   and the value it displaces goes back into the pooled reply, so the
//!   worker's next push frees it, not the UI thread.
//! - **No request hangs.** The server's drop (its scope's hard cancel, a
//!   panic in the handler, the runtime's shutdown) closes the slot and
//!   answers [`Failure::Lost`] for the request in flight and for one unread.
//!   A start racing that close is either refused `Closed` (nothing changed)
//!   or answered `Lost`.
//!
//! **Secrets.** The server moves each body it reads out of the slot, so no
//! copy stays in it. A body it never read (superseded, or cancelled while
//! unread) stays in the UI's end of the slot until the start after next
//! (after a cancel, the next start) overwrites it, or the call drops: on
//! the UI thread either way. Zeroizing a body is the app's (a
//! `Zeroizing<String>`).
//!
//! **One window.** A call is bound to one window's [`Changes`] and its reply
//! inbox.

use std::fmt;
use std::future::{Future, poll_fn};
use std::marker::PhantomData;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use kui_core::cells::{Changes, Local};
use kui_core::inbox::{Inbox, Merge};
use kui_core::phase::Marks;
use kui_core::remote::{Failure, Remote, ReqId};

use crate::outbox::{self, Newest, NewestRx};
use crate::{Cancel, Sender};

/// A request in the slot: its stamp, and its body, `None` for a cancel's
/// marker. Its `Debug` prints the stamp only: a body may be a secret.
/// Crate-private until a link needs it (a public struct with public fields
/// cannot change).
pub(crate) struct Request<Req> {
    /// Its stamp.
    req: ReqId,
    /// Its body; the server takes it.
    body: Option<Req>,
}

impl<Req> Default for Request<Req> {
    fn default() -> Self {
        Self {
            req: ReqId::NONE,
            body: None,
        }
    }
}

/// A reply in the reply inbox: the request it answers, and its result,
/// which [`Self::apply`] takes. Pooled: the inbox keeps it for the next.
#[derive(Debug)]
pub struct Reply<T, E> {
    /// The request it answers.
    pub req: ReqId,
    /// The result, until applied; then what applying it displaced.
    pub result: Option<Result<T, Failure<E>>>,
}

impl<T, E> Default for Reply<T, E> {
    fn default() -> Self {
        Self {
            req: ReqId::NONE,
            result: None,
        }
    }
}

impl<T, E> Reply<T, E> {
    /// The reply inbox's apply: settle `remote` when this answers its
    /// pending request, marking it, and leave in this reply the value that
    /// displaced (the inbox's next push frees it on the worker). A stale
    /// reply (cancelled, superseded) changes and marks nothing. Returns
    /// whether it settled the remote. Own the reply inbox with
    /// `lease.own_inbox(replies, st, |s, marks, reply| { reply.apply(&mut
    /// s.session, marks); })`.
    pub fn apply(&mut self, remote: &mut Local<Remote<T, E>>, marks: &mut Marks) -> bool {
        let req = self.req;
        let result = &mut self.result;
        remote.edit_if(marks, |remote| {
            let settled = remote.finish_in(req, result);
            (settled, settled)
        })
    }
}

/// Keep the newer request's reply: every push folds, so the one-reply inbox
/// is never full.
#[derive(Clone, Copy)]
struct Newer;

impl<T, E> Merge<Reply<T, E>> for Newer {
    const FOLDS: bool = true;

    fn fold(self, tail: &mut Reply<T, E>, new: &mut Reply<T, E>) -> bool {
        // Strictly newer: a `Lost` for a request already answered (the
        // server's drop after a panic in the answer's fill) never replaces
        // the answer.
        if new.req > tail.req {
            std::mem::swap(tail, new);
        }
        true
    }
}

/// Why a start or a cancel did not send ([`Call`]'s, or
/// [`crate::calls::Calls`]').
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// A request is pending ([`Call::try_start`], or its key's row for
    /// [`crate::calls::Calls::try_start`]): nothing changed.
    Busy,
    /// The server has closed (gone, or for [`crate::calls::Calls`] from its
    /// scope's soft cancel on): nothing was sent and nothing changed, the
    /// remote or row included.
    Closed,
    /// No row may be taken ([`crate::calls::Calls`] only): each is pending,
    /// or kept (unsure, a second key learnt, or a cancelled request's
    /// answer still to come). Nothing changed, until an answer settles or
    /// frees a row or the app forgets a kept one.
    Full,
    /// The queue is full ([`crate::calls::Calls`] only): nothing changed;
    /// the server has not taken the last commands yet, so try again in a
    /// later frame. A queue that closed while full may give this once
    /// before `Closed`: nothing was sent either way.
    Backlog,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "a request is pending",
            Self::Closed => "the server has closed",
            Self::Full => "no row is free",
            Self::Backlog => "the queue is full",
        })
    }
}

impl std::error::Error for Refused {}

/// The UI's end of a call: no `async` method, no lock, no wait. Keep it in
/// the state beside its remote (`Untracked<Call<..>>`).
///
/// **One call, one remote.** Pass the same remote to every start and
/// cancel: the busy check reads the remote it is given, and a cancel's
/// marker replaces whatever request is unread, so a second remote on one
/// call could wait for ever.
///
/// A start costs the slot's fill, one compare-and-swap of its index word,
/// and one read-modify-write of the server's waker word (when the server is
/// parked, its waker goes to the UI thread's deferral, or is woken at once
/// after [`Self::direct_wake`]), plus one edit of the remote. No allocation
/// for a plain-data body; a body that holds heap buffers allocates them
/// each request, since the server moves it out. A start after a failure
/// frees the failure on the UI thread ([`Remote::begin`]), once per retry.
pub struct Call<Req, T, E> {
    slot: Newest<Request<Req>>,
    stamped: u64,
    _reply: PhantomData<fn() -> (T, E)>,
}

/// A call's three ends: the UI's [`Call`], the reply inbox (owned by the
/// state, `Lease::own_inbox`, applied with [`Reply::apply`]), and the
/// [`Server`] a task serves with.
#[expect(clippy::type_complexity, reason = "a channel's ends, each named above")]
pub fn call<Req: Send + 'static, T: Send + 'static, E: Send + 'static>(
    changes: &Changes,
) -> (Call<Req, T, E>, Inbox<Reply<T, E>>, Server<Req, T, E>) {
    let (slot, requests) = outbox::newest(Request::default());
    let (inbox, replies) = Inbox::new(changes, 1, Newer);
    let call = Call {
        slot,
        stamped: 0,
        _reply: PhantomData,
    };
    let server = Server {
        requests,
        replies: Sender::new(replies),
        in_flight: None,
    };
    (call, inbox, server)
}

impl<Req, T, E> Call<Req, T, E> {
    /// This call's starts wake a parked server at once, inside the starting
    /// frame, instead of off it. Use it for a user-initiated request whose
    /// start is the latency that matters, such as an order or a cancel. The
    /// cost and the default are as for [`crate::outbox::Queue::direct_wake`].
    #[must_use]
    pub fn direct_wake(self) -> Self {
        Self {
            slot: self.slot.direct_wake(),
            ..self
        }
    }

    /// Start `body` unless a request is pending ([`Refused::Busy`], and
    /// nothing changed): for a login, an order, any call with a side effect.
    ///
    /// # Errors
    ///
    /// [`Refused::Busy`] while `remote` is pending; [`Refused::Closed`] once
    /// the server has gone. Either way nothing changed, `remote` included,
    /// and the body drops here.
    pub fn try_start(
        &mut self,
        remote: &mut Local<Remote<T, E>>,
        marks: &mut Marks,
        body: Req,
    ) -> Result<ReqId, Refused> {
        if is_pending(remote, marks) {
            return Err(Refused::Busy);
        }
        self.start(remote, marks, body)
    }

    /// [`Self::try_start`], the body filled in place.
    ///
    /// # Errors
    ///
    /// As [`Self::try_start`].
    pub fn try_start_with(
        &mut self,
        remote: &mut Local<Remote<T, E>>,
        marks: &mut Marks,
        fill: impl FnOnce(&mut Req),
    ) -> Result<ReqId, Refused>
    where
        Req: Default,
    {
        if is_pending(remote, marks) {
            return Err(Refused::Busy);
        }
        self.start_with(remote, marks, fill)
    }

    /// Start `body`, superseding a pending request (its answer is then
    /// stale): for a search as you type. The remote is pending from this
    /// frame, keeping the value it showed.
    ///
    /// # Errors
    ///
    /// [`Refused::Closed`] once the server has gone: nothing changed,
    /// `remote` included (a pending request stays pending, for the server's
    /// last answer), and the body drops here.
    pub fn start(
        &mut self,
        remote: &mut Local<Remote<T, E>>,
        marks: &mut Marks,
        body: Req,
    ) -> Result<ReqId, Refused> {
        let req = self.next_req();
        let sent = self
            .slot
            .set(Request {
                req,
                body: Some(body),
            })
            .is_ok();
        self.stamped += u64::from(sent);
        begun(remote, marks, req, sent)
    }

    /// [`Self::start`], the body filled in place: `fill` gets a body the
    /// server never read (its buffers intact), else `Req::default()` (the
    /// server moves out every body it reads), and sets every field it uses.
    ///
    /// # Errors
    ///
    /// As [`Self::start`]; the filled body drops here.
    pub fn start_with(
        &mut self,
        remote: &mut Local<Remote<T, E>>,
        marks: &mut Marks,
        fill: impl FnOnce(&mut Req),
    ) -> Result<ReqId, Refused>
    where
        Req: Default,
    {
        let req = self.next_req();
        let sent = self
            .slot
            .set_with(|request| {
                request.req = req;
                fill(request.body.get_or_insert_with(Req::default));
            })
            .is_ok();
        if !sent {
            // A refused fill stays in the writer's slot: drop its body (it
            // may be a secret) now, not at the call's drop.
            let _ = self.slot.set_with(|request| request.body = None);
        }
        self.stamped += u64::from(sent);
        begun(remote, marks, req, sent)
    }

    /// Drop the pending request: the server drops its work, and the remote
    /// goes back to the value it showed (`Ready`), or `Idle`. Its effect
    /// may still have happened. Returns the request dropped, or `None`
    /// (nothing changed) when nothing is pending.
    ///
    /// # Errors
    ///
    /// [`Refused::Closed`] once the server has gone, and nothing changed:
    /// the remote stays pending, so the `Lost` the server's end answered
    /// still settles it, as [`crate::calls::Calls::cancel`] does.
    pub fn cancel(
        &mut self,
        remote: &mut Local<Remote<T, E>>,
        marks: &mut Marks,
    ) -> Result<Option<ReqId>, Refused> {
        let Some(req) = remote.edit_if(marks, |remote| (remote.pending(), false)) else {
            return Ok(None);
        };
        // The marker: a request with no body, sent before the edit.
        // Refused only once the server has gone.
        self.slot
            .set_with(|request| {
                request.req = req;
                request.body = None;
            })
            .map_err(|_| Refused::Closed)?;
        remote.edit(marks, |remote| remote.cancel());
        Ok(Some(req))
    }

    /// The id a request sent now takes. The start commits it only once
    /// the request is sent: a refusal uses up no id.
    const fn next_req(&self) -> ReqId {
        ReqId::new(self.stamped + 1)
    }
}

/// Whether `remote` is pending, read through its edit without a mark (the
/// UI's ends have no lease).
fn is_pending<T, E>(remote: &mut Local<Remote<T, E>>, marks: &mut Marks) -> bool {
    remote.edit_if(marks, |remote| (remote.is_pending(), false))
}

/// The remote's edit after a start: pending when it was sent; refused, and
/// the remote untouched, when not.
fn begun<T, E>(
    remote: &mut Local<Remote<T, E>>,
    marks: &mut Marks,
    req: ReqId,
    sent: bool,
) -> Result<ReqId, Refused> {
    if !sent {
        return Err(Refused::Closed);
    }
    remote.edit(marks, |remote| remote.begin(req));
    Ok(req)
}

impl<Req, T, E> fmt::Debug for Call<Req, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call")
            .field("stamped", &self.stamped)
            .finish_non_exhaustive()
    }
}

impl<Req> fmt::Debug for Request<Req> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("req", &self.req)
            .field("body", &self.body.as_ref().map(|_| ".."))
            .finish()
    }
}

/// How a server runs its requests. `#[non_exhaustive]`: build it from
/// `Serve::default()`.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Serve {
    /// A request not answered within this fails with
    /// [`Failure::TimedOut`]. Needs the runtime's time driver
    /// (`enable_time`); with no timeout, a server needs none.
    pub timeout: Option<Duration>,
}

impl Serve {
    /// With [`Self::timeout`] set.
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// The task's end of a call. Serve it with [`Self::serve`] in a scope's
/// task; its drop answers the requests left (see the module doc).
pub struct Server<Req, T: Send, E: Send> {
    requests: NewestRx<Request<Req>>,
    replies: Sender<Reply<T, E>, Newer>,
    /// The request taken and not yet answered: its drop answers it `Lost`.
    in_flight: Option<ReqId>,
}

/// How a request's run ended.
enum Run<Req, T, E> {
    /// It answered, or timed out.
    Done(Result<T, Failure<E>>),
    /// A newer value came: a request to run next, or a cancel's marker.
    Superseded(Option<(ReqId, Req)>),
}

impl<Req: Send, T: Send, E: Send> Server<Req, T, E> {
    /// Run `handler` on each request, one at a time, and answer it into the
    /// reply inbox: its `Ok` as the value, its `Err` as [`Failure::App`],
    /// and no answer within `opts`' timeout as [`Failure::TimedOut`]. A
    /// newer request or a cancel drops the run in flight (the handler's
    /// future), on the worker.
    ///
    /// Returns once `cancel` fires (after the run in flight, which the
    /// scope's hard cancel ends) or the [`Call`] has dropped; then the
    /// server's drop answers what is left with [`Failure::Lost`].
    pub async fn serve<F, Fut>(mut self, cancel: Cancel, opts: Serve, mut handler: F)
    where
        F: FnMut(Req) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        crate::off_frame_path();
        let mut next: Option<(ReqId, Req)> = None;
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let (req, body) = match next.take() {
                Some(taken) => taken,
                None => {
                    let mut stopped = pin!(cancel.cancelled());
                    let taken = poll_fn(|cx| {
                        crate::off_frame_path();
                        if stopped.as_mut().poll(cx).is_ready() {
                            return Poll::Ready(None);
                        }
                        // A cancel's marker with nothing in flight: wait on.
                        loop {
                            match self.requests.poll_changed(cx) {
                                Poll::Ready(Some(request)) => {
                                    if let Some(body) = request.body.take() {
                                        // In flight from the take: nothing
                                        // can drop between them.
                                        self.in_flight = Some(request.req);
                                        return Poll::Ready(Some((request.req, body)));
                                    }
                                }
                                Poll::Ready(None) => return Poll::Ready(None),
                                Poll::Pending => return Poll::Pending,
                            }
                        }
                    })
                    .await;
                    let Some(taken) = taken else { return };
                    taken
                }
            };
            let run = {
                let mut work = pin!(handler(body));
                let mut deadline = pin!(opts.timeout.map(tokio::time::sleep));
                poll_fn(|cx| {
                    crate::off_frame_path();
                    // A value set since this request was taken supersedes it.
                    // `None` (the call dropped) leaves the run to finish.
                    if let Poll::Ready(Some(request)) = self.requests.poll_changed(cx) {
                        let taken = request.body.take().map(|body| (request.req, body));
                        // In flight from the take, before the superseded
                        // run drops: a panic in that drop answers this one
                        // `Lost`, the request the remote waits for.
                        self.in_flight = taken.as_ref().map(|&(req, _)| req);
                        return Poll::Ready(Run::Superseded(taken));
                    }
                    if let Poll::Ready(result) = work.as_mut().poll(cx) {
                        return Poll::Ready(Run::Done(result.map_err(Failure::App)));
                    }
                    if let Some(sleep) = deadline.as_mut().as_pin_mut()
                        && sleep.poll(cx).is_ready()
                    {
                        return Poll::Ready(Run::Done(Err(Failure::TimedOut)));
                    }
                    Poll::Pending
                })
                .await
                // The handler's future drops here, on this worker.
            };
            match run {
                Run::Done(result) => {
                    // Cleared after the answer: a panic in its fill (a
                    // pooled payload's drop) leaves the drop's `Lost` to
                    // answer, and a `Lost` after an answer to the same
                    // request folds away (`Newer` keeps strictly newer).
                    self.answer(req, result);
                    self.in_flight = None;
                }
                Run::Superseded(taken) => next = taken,
            }
        }
    }
}

impl<Req, T: Send, E: Send> Server<Req, T, E> {
    /// Push `result` for `req`. A folding push is never `Full`; `Closed`
    /// means the window's end has gone, and nobody waits. The value the
    /// pooled reply still held (one an apply displaced) drops after the
    /// push, so a drop that panics never stops this answer.
    fn answer(&mut self, req: ReqId, result: Result<T, Failure<E>>) {
        let mut old = None;
        let _ = self.replies.try_send_with(|reply| {
            reply.req = req;
            old = reply.result.replace(result);
        });
        drop(old);
    }
}

impl<Req, T: Send, E: Send> Drop for Server<Req, T, E> {
    /// Close the slot (a later start fails `Closed`), then answer `Lost`
    /// for one unread request, whose body drops here after its answer, and
    /// for the request in flight. The unread one goes first: it is the
    /// newest, the one the remote waits for (the inbox keeps the newer
    /// reply anyway), so a drop that panics after its push leaves the
    /// remote settled.
    fn drop(&mut self) {
        let unread = self
            .requests
            .close()
            .and_then(|request| request.body.take().map(|body| (request.req, body)));
        let in_flight = self.in_flight.take();
        if let Some((req, body)) = unread {
            self.answer(req, Err(Failure::Lost));
            drop(body);
        }
        if let Some(req) = in_flight {
            self.answer(req, Err(Failure::Lost));
        }
    }
}

impl<Req, T: Send, E: Send> fmt::Debug for Server<Req, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("in_flight", &self.in_flight)
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use kui_core::cells::Changes;
    use kui_core::inbox::Budget;

    use super::*;

    /// A body whose drop panics.
    struct Bomb;

    impl Drop for Bomb {
        fn drop(&mut self) {
            panic!("a body's drop panics, as asked");
        }
    }

    /// The server's drop answers an unread request `Lost` before its body
    /// drops (F-609): a body whose drop panics leaves the answer sent, so
    /// the remote is never left pending.
    #[test]
    fn an_unread_body_that_panics_in_the_drop_still_lets_its_lost_go() {
        let changes = Changes::new(64, || {});
        let (mut call, mut replies, server) = call::<Bomb, u32, ()>(&changes);
        let sent = call.slot.set_with(|request| {
            request.req = ReqId::new(1);
            request.body = Some(Bomb);
        });
        assert!(sent.is_ok(), "the server is there");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(server)));
        assert!(panicked.is_err(), "the body's drop panicked");
        let mut seen = Vec::new();
        replies.drain(Budget::UNLIMITED, |reply| {
            seen.push((reply.req, reply.result.take()));
        });
        assert_eq!(seen, [(ReqId::new(1), Some(Err(Failure::Lost)))]);
    }

    /// A reply value whose drop panics once armed.
    struct Armed(bool);

    impl Drop for Armed {
        fn drop(&mut self) {
            assert!(!self.0, "a reply value's drop panics, as asked");
        }
    }

    /// The server's drop fills a pooled reply that may still hold a value
    /// an apply displaced (armed here by the window's drain), and that
    /// value drops in the fill's push. A drop that panics there still lets
    /// the unread request's `Lost` go (pushed first, and before the value
    /// drops), so the remote is never left pending (F-609).
    #[test]
    fn a_pooled_reply_value_that_panics_in_the_drop_still_lets_the_lost_go() {
        let changes = Changes::new(64, || {});
        let (mut call, mut replies, mut server) = call::<u32, Armed, ()>(&changes);
        server.answer(ReqId::new(1), Ok(Armed(false)));
        replies.drain(Budget::UNLIMITED, |reply| {
            reply.result = Some(Ok(Armed(true)));
        });
        server.answer(ReqId::new(2), Ok(Armed(false)));
        replies.drain(Budget::UNLIMITED, |_| {});
        server.answer(ReqId::new(3), Ok(Armed(false)));
        // Its record of a call in flight still names 3, as when a panic
        // cut the call's own answer short: the drop answers it too, and
        // that answer must not go first and meet the armed value.
        server.in_flight = Some(ReqId::new(3));
        let sent = call.slot.set_with(|request| {
            request.req = ReqId::new(4);
            request.body = Some(4);
        });
        assert!(sent.is_ok(), "the server is there");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(server)));
        let mut seen = Vec::new();
        replies.drain(Budget::UNLIMITED, |reply| {
            seen.push((
                reply.req,
                reply.result.as_ref().map(|r| r.as_ref().err().cloned()),
            ));
            if let Some(Ok(value)) = &mut reply.result {
                value.0 = false;
            }
        });
        assert!(panicked.is_err(), "the pooled value's drop panicked");
        assert_eq!(seen, [(ReqId::new(4), Some(Some(Failure::Lost)))]);
    }
}
