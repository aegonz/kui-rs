//! Calls by key: a fixed table of [`Remote`]s, several pending at once
//! (MT-5).
//!
//! The UI starts each by key and one task answers them all: the order path
//! of an app such as a shop, where each press is one key and one
//! visible pending row.
//!
//! [`table`] makes four ends: the UI's [`Calls`], the [`Rows`] a state keeps
//! in a `Local` for its views, the [`Ack`] inbox the state owns, and the
//! task's [`Server`].
//!
//! - **One row a key, its own pending state.** [`Calls::try_start`] refuses
//!   a key whose row is pending ([`Refused::Busy`]). Each row has its own
//!   [`Remote`] and the server runs each row's call as its own future, so a
//!   slow call never holds back another key's.
//! - **A fixed table.** The rows are made once. A start takes its key's row
//!   (a re-arm keeps the value shown, as [`Remote::begin`] does), else an
//!   unused row, else the settled row started longest ago (that row's
//!   value drops on the UI thread; [`Rows::evicts`] names it beforehand).
//!   Another key's start never takes a row that learnt a second key, that
//!   is unsure, or whose cancelled request has not answered yet
//!   ([`Row::is_kept`]): the app frees such a row with [`Rows::forget`]
//!   once it has reconciled it. With no row to take the start is refused
//!   ([`Refused::Full`]). Calls that must never wait for a row (an order's
//!   cancel while its creates are held, say) take a table of their own.
//! - **Unsure is sticky.** A row turns unsure ([`Row::is_unsure`]) when
//!   some request of it may have had its effect with its outcome unknown:
//!   one settled [`Failure::Lost`], [`Failure::TimedOut`] or
//!   [`Failure::Disconnected`], a cancelled request answered so or never
//!   answered (not in a [`Calls::release_cancelled`] table, which keeps no
//!   record of its cancels), or the app's own [`Rows::keep`]. A re-arm of
//!   the same key keeps the mark, so a retry that fails `Closed` or with
//!   the handler's own error never makes a row that may have sent an order
//!   read "never sent", or free for another key; only [`Rows::forget`]
//!   clears it.
//! - **A second key.** A row can learn a second key after its start
//!   ([`Rows::learn`]), and [`Rows::get`] finds it by either. An order's
//!   press knows its idempotency key, its stream knows only the id the
//!   server gives it, and a stream event can arrive before the answer that
//!   names that id: the app holds such an event and adopts it once the
//!   answer lands and the row has learnt the id.
//! - **One queue in, one inbox out.** Starts and cancels go through one
//!   [`crate::outbox::queue`], in order, so one key's starts and cancels
//!   reach the server in the order the UI made them; a full queue refuses
//!   ([`Refused::Backlog`]) until the server's next poll. On the UI thread
//!   the server's wake is held off the frame (F-497), or made at once by a
//!   [`Calls::direct_wake`] handle. Answers come back through one inbox,
//!   applied by [`Ack::apply`]: one final answer for every request sent (a
//!   handler that reports progress pushes it into an inbox of the app's
//!   own). The inbox holds the queue's worth of answers and the calls in
//!   flight, so in normal use an answer never waits on the worker.
//! - **A cancel** ([`Calls::cancel`]) drops the row's pending request: the
//!   server drops that call's future on its worker, and the row goes back
//!   to the value it showed. The call's effect may still have happened, so
//!   the request still gets its one answer, stale: the call's own when it
//!   had answered before the server took the cancel, else [`Failure::Lost`].
//!   It settles nothing, and stays readable: [`Ack::apply`] returns
//!   [`Applied::Stale`] with its request, and [`Ack::late`] reads it, so an
//!   order cancelled too late still names its id. Until that answer is
//!   applied the row is kept, so the id lands on the row that sent it; an
//!   answer whose outcome is unknown (`Lost`) makes it unsure. A table
//!   whose calls have nothing to reconcile frees the row at the cancel
//!   instead ([`Calls::release_cancelled`]). A call that answers in the
//!   same poll its cancel is taken answers with its own value: the server
//!   polls the calls in flight before it takes commands.
//! - **A refusal changes nothing.** A start or cancel refused for any
//!   reason leaves every row as it was; only its return value reports it.
//! - **The calls in flight finish.** The scope's soft cancel closes the
//!   queue and lets the calls in flight answer within the scope's grace,
//!   as [`crate::Call`]'s server lets its run finish. A start the server
//!   has not taken never runs (its row fails `Closed`), and a cancel it has
//!   not taken drops its call; a later start or cancel is refused `Closed`
//!   (also when no row is free).
//! - **No call hangs.** The server's drop (its scope's hard cancel, a panic
//!   in a handler, the runtime's shutdown) closes the queue, pushes the
//!   answers it holds while the inbox takes them, answers the starts it
//!   never took `Closed` and the calls cancelled while they ran `Lost`,
//!   tries the inbox once more if it was full, and sends one last ack that
//!   fails every row still pending with [`Failure::Lost`] and marks unsure
//!   every row still waiting for a cancelled request's answer. That ack
//!   folds into the newest waiting ack, so the drop never finds the inbox
//!   full, and it is sent from a guard, so a value whose drop panics in
//!   the server's drop cannot leave a row pending.
//! - **`Closed` means never run.** A row fails [`Failure::Closed`] only for
//!   a start its handler never got; any doubt (a server that ended with
//!   the call taken, a call cancelled while it ran, or a slot that broke
//!   the table's own rule) answers [`Failure::Lost`].
//! - **No answer drops while the inbox can take it.** An answer the inbox
//!   refuses waits on the worker; one whose request is cancelled meanwhile
//!   waits too, in order, and is pushed stale. Only the server's drop
//!   loses answers: those still waiting when the inbox refuses its last
//!   pushes (the pushes stop at the first refusal, so one row's answers
//!   never skip one). A row that lost one so turns unsure at the last ack
//!   or fails `Lost`.
//!
//! **Secrets.** A body moves into its call's future on the worker, and
//! drops there with it; no copy stays in the queue. A refused start's body
//! drops in the start, on the UI thread, and a start the server never ran
//! drops on the server's thread. Zeroizing a body is the app's.
//!
//! **One window.** The calls are bound to one window's [`Changes`] and its
//! ack inbox.

use std::collections::VecDeque;
use std::fmt;
use std::future::{Future, poll_fn};
use std::marker::PhantomData;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};

use kui_core::cells::{Changes, Local};
use kui_core::inbox::{Inbox, Merge, TryPushError};
use kui_core::phase::Marks;
use kui_core::remote::{Failure, Remote, ReqId};
use tokio::time::Instant;

use crate::call::{Refused, Serve};
use crate::outbox::{self, Queue, QueueRx, Rejected};
use crate::{Cancel, Sender};

/// A start (with its body) or a cancel's marker (no body), for one row.
struct Command<K, Req> {
    row: u32,
    req: ReqId,
    /// The row's first key, whichever key found it.
    key: K,
    body: Option<Req>,
}

/// One row: its key, the second key it learnt, the stamp of its last start
/// and its request's state.
#[derive(Debug)]
pub struct Row<K, T, E> {
    key: K,
    second: Option<K>,
    started: ReqId,
    remote: Remote<T, E>,
    /// The newest request cancelled after it went out whose answer has not
    /// been applied yet (`NONE` when none): its answer, stale, clears it.
    cancelled: ReqId,
    /// Some request of this row may have had its effect, its outcome
    /// unknown ([`Row::is_unsure`]). Sticky: only [`Rows::forget`] clears it.
    unsure: bool,
}

/// Whether a request that failed so, or answered (`None`), is known to be
/// final: answered, never sent (`Closed`, `Full`, `Offline`), or the
/// handler's own error. Any other failure (`Lost`, `TimedOut`,
/// `Disconnected`, or one a link adds later) may hide an effect.
const fn known_final<E>(failure: Option<&Failure<E>>) -> bool {
    matches!(
        failure,
        None | Some(Failure::Closed | Failure::Full | Failure::Offline | Failure::App(_))
    )
}

impl<K: Copy, T, E> Row<K, T, E> {
    /// The key it was started with.
    pub const fn key(&self) -> K {
        self.key
    }

    /// The second key it learnt ([`Rows::learn`]).
    pub const fn second(&self) -> Option<K> {
        self.second
    }

    /// The stamp of its last start: later starts have larger stamps, so a
    /// view can list rows in the order they were started.
    pub const fn started(&self) -> ReqId {
        self.started
    }

    /// Its request's state.
    pub const fn remote(&self) -> &Remote<T, E> {
        &self.remote
    }

    /// Whether some request of this row may have had its effect with its
    /// outcome unknown: one settled `Lost`, `TimedOut` or `Disconnected`
    /// (any failure but `Closed`, `Full`, `Offline` and the handler's own
    /// `App` error), a cancelled request answered so, a cancelled request
    /// whose answer the server's end lost ([`Applied::Gone`]), or the app's
    /// own [`Rows::keep`]. A [`Calls::release_cancelled`] table keeps no
    /// record of its cancels, so there a cancelled request's answer marks
    /// nothing. Sticky: a re-arm of the same key keeps it, so a
    /// row that timed out never reads "never sent" after its retry fails
    /// `Closed`, and only [`Rows::forget`] clears it, once the app has
    /// reconciled the row. An orders table shows such a row as "unsure".
    pub const fn is_unsure(&self) -> bool {
        self.unsure
    }
}

impl<K, T, E> Row<K, T, E> {
    /// Whether the table keeps it from another key's start: it learnt a
    /// second key (the server named it), it is unsure ([`Self::is_unsure`]),
    /// or a request cancelled after it went out has not answered yet
    /// ([`Calls::cancel`]). A cancelled request's answer, once applied,
    /// ends its own reason; the app ends the others with [`Rows::forget`]
    /// once it has reconciled the row. A pending row is never taken
    /// either; whether it is kept shows once it settles.
    pub const fn is_kept(&self) -> bool {
        self.second.is_some() || self.unsure || self.cancelled.get() != 0
    }

    /// Whether another key's start may take it: settled and not kept.
    fn takeable(&self) -> bool {
        !self.remote.is_pending() && !self.is_kept()
    }
}

/// Where a start goes: the row, its first key, and the key of another
/// key's settled row it takes.
struct Place<K> {
    at: usize,
    key: K,
    evicts: Option<K>,
}

/// The table of rows, made once by [`table`]: keep it in a `Local` beside
/// the [`Calls`], and read it in a view like any other cell.
#[derive(Debug)]
pub struct Rows<K, T, E> {
    rows: Box<[Option<Row<K, T, E>>]>,
}

impl<K: Copy + Eq, T, E> Rows<K, T, E> {
    /// The row whose key or second key is `key`.
    pub fn row(&self, key: K) -> Option<&Row<K, T, E>> {
        self.find(key).and_then(|at| self.rows[at].as_ref())
    }

    /// The state of the row whose key or second key is `key`.
    pub fn get(&self, key: K) -> Option<&Remote<T, E>> {
        self.row(key).map(Row::remote)
    }

    /// The rows in use, in table order.
    pub fn iter(&self) -> impl Iterator<Item = &Row<K, T, E>> {
        self.rows.iter().flatten()
    }

    /// The rows pending now.
    pub fn pending(&self) -> usize {
        self.iter().filter(|row| row.remote.is_pending()).count()
    }

    /// The table's size.
    pub fn capacity(&self) -> usize {
        self.rows.len()
    }

    /// The key of the row a start of `key` would take from another key now
    /// (the takeable row started longest ago, when no row is unused), so an
    /// app can copy that row's value to its own state first.
    pub fn evicts(&self, key: K) -> Option<K> {
        self.place(key).ok().and_then(|place| place.evicts)
    }

    /// Let the row whose key is `key` also be found by `second`, from now
    /// on (a row learns one second key, and keeps it when re-armed: forget
    /// the row to learn another). Refused (false) when no row has `key`,
    /// the row already learnt another, or another row has `second`. Edit
    /// through the `Local` and mark when it learnt: `s.rows.edit_if(marks,
    /// |rows| { let learnt = rows.learn(key, id); (learnt, learnt) })`.
    pub fn learn(&mut self, key: K, second: K) -> bool {
        let Some(at) = self.find(key) else {
            return false;
        };
        if self.find(second).is_some_and(|other| other != at) {
            return false;
        }
        let Some(row) = &mut self.rows[at] else {
            return false;
        };
        match row.second {
            Some(learnt) => learnt == second,
            None if row.key == second => true,
            None => {
                row.second = Some(second);
                true
            }
        }
    }

    /// Mark the row whose key or second key is `key` unsure
    /// ([`Row::is_unsure`]), so the table keeps it from another key's start
    /// until the app forgets it: for a handler's own error that means
    /// "sent, outcome unknown" (a create whose connection reset after it
    /// went out, say), which the table cannot tell from a refusal. Returns
    /// whether a row has `key`. Edit through the `Local` from the ack's
    /// apply: `s.rows.edit(marks, |rows| rows.keep(key))`.
    pub fn keep(&mut self, key: K) -> bool {
        let Some(at) = self.find(key) else {
            return false;
        };
        if let Some(row) = &mut self.rows[at] {
            row.unsure = true;
        }
        true
    }

    /// Clear the row whose key or second key is `key`, unless it is
    /// pending (cancel it first). Its value drops here. Returns whether a
    /// row was cleared. The way to free a row another key's start may not
    /// take (unsure, or a second key learnt) once the app has reconciled
    /// it; a row waiting for a cancelled request's answer frees itself when
    /// that answer is applied. A cancelled request's answer that comes
    /// after its row was forgotten is stale for the row's next occupant,
    /// and makes that occupant unsure only when it is waiting for a newer
    /// cancelled request of its own and the outcome is unknown.
    pub fn forget(&mut self, key: K) -> bool {
        let Some(at) = self.find(key) else {
            return false;
        };
        if self.rows[at]
            .as_ref()
            .is_some_and(|row| row.remote.is_pending())
        {
            return false;
        }
        self.rows[at] = None;
        true
    }

    fn find(&self, key: K) -> Option<usize> {
        self.rows.iter().position(|row| {
            row.as_ref()
                .is_some_and(|row| row.key == key || row.second == Some(key))
        })
    }

    /// The row a start of `key` takes: its own unless pending, else an
    /// unused one, else the takeable one started longest ago.
    fn place(&self, key: K) -> Result<Place<K>, Refused> {
        if let Some(at) = self.find(key)
            && let Some(row) = &self.rows[at]
        {
            return if row.remote.is_pending() {
                Err(Refused::Busy)
            } else {
                Ok(Place {
                    at,
                    key: row.key,
                    evicts: None,
                })
            };
        }
        if let Some(at) = self.rows.iter().position(Option::is_none) {
            return Ok(Place {
                at,
                key,
                evicts: None,
            });
        }
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(at, row)| row.as_ref().map(|row| (at, row)))
            .filter(|(_, row)| row.takeable())
            .min_by_key(|(_, row)| row.started)
            .map(|(at, row)| Place {
                at,
                key,
                evicts: Some(row.key),
            })
            .ok_or(Refused::Full)
    }

    /// The row `place` names is pending with `req`, a start the queue took.
    fn begin(&mut self, place: &Place<K>, req: ReqId) {
        let slot = &mut self.rows[place.at];
        match slot {
            Some(row) if row.key == place.key => {
                row.started = req;
                row.remote.begin(req);
            }
            _ => {
                *slot = Some(Row {
                    key: place.key,
                    second: None,
                    started: req,
                    remote: Remote::Pending {
                        req,
                        last: None,
                        error: None,
                    },
                    cancelled: ReqId::NONE,
                    unsure: false,
                });
            }
        }
    }

    /// The row of `key`, its first key and its pending request.
    fn pending_of(&self, key: K) -> Option<(usize, K, ReqId)> {
        let at = self.find(key)?;
        let row = self.rows[at].as_ref()?;
        Some((at, row.key, row.remote.pending()?))
    }
}

impl<K, T, E> Rows<K, T, E> {
    /// A stale answer `result` to `req` reached row `at`: when it answers a
    /// request cancelled since the row's stamp was set, mark the row unsure
    /// if the outcome is unknown, and clear the stamp when it answers the
    /// newest such request (the answers of one row come in request order).
    /// True when the row's keep changed.
    fn answered_late(&mut self, at: usize, req: ReqId, result: &Result<T, Failure<E>>) -> bool {
        let Some(Some(row)) = self.rows.get_mut(at) else {
            return false;
        };
        if row.cancelled == ReqId::NONE || req > row.cancelled {
            return false;
        }
        let was = (row.cancelled, row.unsure);
        row.unsure |= !known_final(result.as_ref().err());
        if req == row.cancelled {
            row.cancelled = ReqId::NONE;
        }
        (row.cancelled, row.unsure) != was
    }
}

/// What an [`Ack`] did to the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied<K> {
    /// It answered request `req`, which no row waits for now (cancelled
    /// after it went out, or its row since taken by another start): no
    /// row's request state changed. A row kept for this cancelled request's
    /// answer stops waiting, and turns unsure when the outcome is unknown
    /// (`Lost` for a call cancelled while it ran). Its answer is
    /// [`Ack::late`]'s.
    Stale {
        /// The request it answered, as its start returned it.
        req: ReqId,
    },
    /// It settled the row started with this key.
    Settled(K),
    /// The server has gone: every row still pending is failed
    /// [`Failure::Lost`], after the row this ack settled, if any (with
    /// `None`, an answer it carried for a request no row waits for is
    /// [`Ack::late`]'s). Those rows turn unsure ([`Row::is_unsure`]), and
    /// so does every row still waiting for a cancelled request's answer:
    /// the server's drop pushes each answer it holds while the inbox takes
    /// them, but an inbox still full at its end loses the rest, which never
    /// come. A start the server's drop answered `Closed` can be among
    /// those losses when the inbox is nearly full (the owed answers push
    /// first), and then reads `Lost` and unsure like the rest, though it
    /// never ran. A later start is refused `Closed`.
    Gone(Option<K>),
}

/// An answer in the ack inbox. Pooled: the inbox keeps it for the next.
///
/// The value an apply displaces (or a late answer read in place) stays in
/// it until a later answer's fill frees it, on the worker. Not always: the
/// inbox reuses its slots from the front, so a value a burst left in a
/// back slot waits for a burst that long, and one no later answer reaches
/// (the server has gone) is still in the pool when the inbox drops, and
/// drops there, on the UI thread. A value whose drop costs (a large
/// buffer, a lock) is taken out ([`Self::take_late`]) and dropped where
/// the app chooses.
#[derive(Debug)]
pub struct Ack<T, E> {
    row: u32,
    req: ReqId,
    result: Option<Result<T, Failure<E>>>,
    /// The server has gone (its drop's ack, or folded into the newest).
    gone: bool,
    /// The last apply found `result` an answer no row waits for.
    late: bool,
}

impl<T, E> Default for Ack<T, E> {
    fn default() -> Self {
        Self {
            row: 0,
            req: ReqId::NONE,
            result: None,
            gone: false,
            late: false,
        }
    }
}

impl<T, E> Ack<T, E> {
    /// The ack inbox's apply: settle the row this answers when it is still
    /// pending with this request, marking the rows, and on the server's
    /// last ack fail every pending row `Lost`. A stale ack keeps its answer
    /// for [`Self::late`], and marks the rows only when it ends a cancelled
    /// request's wait or makes a row unsure. Apply an ack once (the
    /// inbox does). Own the inbox with `lease.own_inbox(acks, st, |s, marks,
    /// ack| { if let Applied::Stale { .. } | Applied::Gone(None) =
    /// ack.apply(&mut s.rows, marks) && let Some((req, answer)) = ack.late()
    /// { /* learn the id it names */ } })`: an app that ignores the result
    /// drops late answers, an order's 201 among them.
    #[must_use = "a stale apply may carry a late answer (`Ack::late`), such as the 201 of an order cancelled after it went out"]
    pub fn apply<K: Copy>(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
    ) -> Applied<K> {
        rows.edit_if(marks, |rows| self.apply_in(rows))
    }

    /// [`Self::apply`] on the rows themselves: what it did, and whether a
    /// row changed.
    pub(crate) fn apply_in<K: Copy>(&mut self, rows: &mut Rows<K, T, E>) -> (Applied<K>, bool) {
        let (applied, changed) = self.settle_in(rows);
        self.late =
            matches!(applied, Applied::Stale { .. } | Applied::Gone(None)) && self.result.is_some();
        (applied, changed)
    }

    /// The answer of a request no row waits for, once [`Self::apply`] has
    /// found it so ([`Applied::Stale`], or [`Applied::Gone`] with `None` when
    /// the server's last ack folded into it): its request and its result.
    /// `None` otherwise, and after [`Self::take_late`].
    ///
    /// A cancelled request's answer gets here: the call's own answer when
    /// it answered before the cancel was taken, `Lost` when the cancel
    /// stopped it running, `Closed` when it never ran. An orders table reads
    /// the id a late 201 names, learns it on the order's row
    /// ([`Rows::learn`], by the key it started that request with, from its
    /// own record of what [`Calls::try_start`] or [`Calls::cancel`]
    /// returned), and matches the order's stream events to it. Read in
    /// place, the answer stays in the pooled ack: it usually drops with a
    /// later answer's fill, on the worker, but may linger in the pool and
    /// drop on the UI thread (see [`Ack`]); [`Self::take_late`] takes it.
    ///
    /// Every request sent gets one final answer: its row's, or this. So
    /// the app drops its record of a cancelled request when that request's
    /// answer comes here, or at [`Applied::Gone`] for one whose answer the
    /// server's end lost (its row turns unsure). One row's answers come in
    /// request order, so a row settled by request N has had the answers of
    /// all its earlier requests.
    pub fn late(&self) -> Option<(ReqId, &Result<T, Failure<E>>)> {
        if !self.late {
            return None;
        }
        self.result.as_ref().map(|result| (self.req, result))
    }

    /// [`Self::late`], taken: for an app that keeps the answer. Its value
    /// then drops wherever the app drops it.
    pub fn take_late(&mut self) -> Option<(ReqId, Result<T, Failure<E>>)> {
        if !std::mem::take(&mut self.late) {
            return None;
        }
        self.result.take().map(|result| (self.req, result))
    }

    /// Settle the row this answers (an unknown outcome marks it unsure),
    /// or end a cancelled request's wait; on the last ack, fail every
    /// pending row `Lost` and mark unsure every row still waiting for a
    /// cancelled request's answer, which will not come.
    fn settle_in<K: Copy>(&mut self, rows: &mut Rows<K, T, E>) -> (Applied<K>, bool) {
        let (at, req, gone) = (self.row as usize, self.req, self.gone);
        let mut settled = None;
        if let Some(Some(row)) = rows.rows.get_mut(at)
            && row.remote.finish_in(req, &mut self.result)
        {
            row.unsure |= !known_final(row.remote.error());
            settled = Some(row.key);
        }
        // A cancelled request's answer, stale: it ends the row's wait for
        // it, and an unknown outcome marks the row unsure.
        let kept = settled.is_none()
            && req != ReqId::NONE
            && self
                .result
                .as_ref()
                .is_some_and(|result| rows.answered_late(at, req, result));
        let mut lost = false;
        if gone {
            for row in rows.rows.iter_mut().flatten() {
                if let Some(pending) = row.remote.pending() {
                    row.remote.finish(pending, Err(Failure::Lost));
                    row.unsure = true;
                    lost = true;
                }
                if row.cancelled != ReqId::NONE {
                    row.cancelled = ReqId::NONE;
                    row.unsure = true;
                    lost = true;
                }
            }
        }
        let applied = match (gone, settled) {
            (true, settled) => Applied::Gone(settled),
            (false, Some(key)) => Applied::Settled(key),
            (false, None) => Applied::Stale { req },
        };
        (applied, settled.is_some() || kept || lost)
    }
}

/// The server's last ack folds into the newest waiting one, so its push is
/// never refused for a full inbox; every other ack takes a slot.
#[derive(Clone, Copy)]
struct GoneFolds;

impl<T, E> Merge<Ack<T, E>> for GoneFolds {
    const FOLDS: bool = true;

    fn fold(self, tail: &mut Ack<T, E>, new: &mut Ack<T, E>) -> bool {
        tail.gone |= new.gone;
        new.gone
    }
}

/// The UI's end: no `async` method, no lock, no wait. Keep it in the state
/// beside its rows (`Untracked<Calls<..>>`), and pass the same rows to
/// every start and cancel.
///
/// A start costs an unmarked read of the rows (its key's scan, two key
/// compares a row), the queue's send (no lock; one read-modify-write of the
/// server's waker word, whose wake the UI thread's deferral holds off the
/// frame), and one marked edit of the rows. No allocation for a plain-data
/// body; a body that holds heap buffers allocates them each start, since
/// the server moves it out. A start that takes another key's settled row
/// drops that row's value here; a start after a failure keeps the failure
/// until the answer lands ([`Remote::begin`]).
pub struct Calls<K, Req, T, E> {
    queue: Queue<Command<K, Req>>,
    stamped: u64,
    /// A cancel frees its row at once ([`Self::release_cancelled`]).
    release: bool,
    _reply: PhantomData<fn() -> (T, E)>,
}

/// A table of `rows` calls: its four ends.
///
/// The UI's [`Calls`], the [`Rows`] the state keeps in a `Local`, the ack
/// inbox (owned by the state, `Lease::own_inbox`, applied with
/// [`Ack::apply`]), and the [`Server`] a task serves with. The queue holds
/// a start and a cancel for every row; the inbox, an answer for every
/// command the queue holds and every call in flight (`3 * rows`), so in
/// normal use an answer never waits on the worker, a cancelled call's
/// included.
///
/// A row whose request settles with an unknown outcome (`TimedOut`,
/// `Lost`, `Disconnected`, or pending at the server's end) turns unsure
/// and stays kept until [`Rows::forget`], in every table: one whose calls
/// have no effect to reconcile ([`Calls::release_cancelled`]) forgets it
/// once it turns unsure.
///
/// # Panics
///
/// If `rows` is 0 or past `u32::MAX`.
#[expect(clippy::type_complexity, reason = "a table's ends, each named above")]
pub fn table<K, Req, T, E>(
    changes: &Changes,
    rows: usize,
) -> (
    Calls<K, Req, T, E>,
    Rows<K, T, E>,
    Inbox<Ack<T, E>>,
    Server<K, Req, T, E>,
)
where
    K: Copy + Eq + Send + 'static,
    Req: Send + 'static,
    T: Send + 'static,
    E: Send + 'static,
{
    table_sized(changes, rows, rows * 3)
}

/// [`table`] with an ack inbox of `inbox` answers: the loom model's small
/// inbox, which fills.
#[expect(clippy::type_complexity, reason = "a table's ends, each named above")]
pub(crate) fn table_sized<K, Req, T, E>(
    changes: &Changes,
    rows: usize,
    inbox: usize,
) -> (
    Calls<K, Req, T, E>,
    Rows<K, T, E>,
    Inbox<Ack<T, E>>,
    Server<K, Req, T, E>,
)
where
    K: Copy + Eq + Send + 'static,
    Req: Send + 'static,
    T: Send + 'static,
    E: Send + 'static,
{
    assert!(
        rows > 0 && u32::try_from(rows).is_ok(),
        "a table of {rows} rows"
    );
    let (queue, commands) = outbox::queue(rows * 2);
    let (inbox, acks) = Inbox::new(changes, inbox, GoneFolds);
    let calls = Calls {
        queue,
        stamped: 0,
        release: false,
        _reply: PhantomData,
    };
    let table = Rows {
        rows: (0..rows).map(|_| None).collect(),
    };
    let server = Server {
        commands,
        acks: LastAck(Sender::new(acks)),
        slots: (0..rows)
            .map(|_| Slot {
                req: ReqId::NONE,
                deadline: None,
                done: None,
                fresh: false,
            })
            .collect(),
        // No room yet: `serve` reserves it on the worker, so the table
        // allocates nothing for it on the UI thread.
        owed: VecDeque::new(),
    };
    (calls, table, inbox, server)
}

impl<K: Copy + Eq, Req, T, E> Calls<K, Req, T, E> {
    /// These calls' starts and cancels wake a parked server at once, inside
    /// the frame that makes them, instead of off it: for an order or a
    /// cancel, whose start is the latency that matters. The cost is as for
    /// [`crate::outbox::Queue::direct_wake`].
    #[must_use]
    pub fn direct_wake(self) -> Self {
        Self {
            queue: self.queue.direct_wake(),
            ..self
        }
    }

    /// These calls' cancels free their row at once, instead of keeping it
    /// until the cancelled request's answer comes ([`Self::cancel`]): for a
    /// table whose calls have no effect to reconcile (a search, a quote).
    /// An order table keeps the default.
    ///
    /// Only cancels: a row still turns unsure on a `TimedOut`, `Lost` or
    /// `Disconnected` answer and stays kept through its re-arms, as in any
    /// table, until [`Rows::forget`]. A table with nothing to reconcile
    /// forgets a row once it turns unsure ([`Row::is_unsure`]), or it fills
    /// and refuses [`Refused::Full`].
    #[must_use]
    pub fn release_cancelled(self) -> Self {
        Self {
            release: true,
            ..self
        }
    }

    /// Start `body` for `key`: its row is pending from this frame. The
    /// handler gets the row's first key, whichever key found the row.
    ///
    /// # Errors
    ///
    /// Nothing changed, rows included, and the body drops here, never sent:
    /// - [`Refused::Busy`] while `key`'s row is pending;
    /// - [`Refused::Full`] while no row may be taken (each pending, or kept:
    ///   unsure, a second key learnt, or a cancelled request's answer still
    ///   to come; see [`Row::is_kept`] and [`Rows::forget`]);
    /// - [`Refused::Backlog`] while the queue is full (the server has not
    ///   taken the last commands yet: try again in a later frame);
    /// - [`Refused::Closed`] once the server has closed its queue: from its
    ///   scope's soft cancel on (while the calls in flight may still
    ///   answer), and after its end, also when no row is free. `key`'s row
    ///   keeps what it showed: an earlier request's `Lost` or `TimedOut`
    ///   stays, so the row never reads "never sent" for a request that may
    ///   have gone out.
    ///
    /// A re-arm of `key`'s own row while it waits for a cancelled request's
    /// answer sends a second request on the row: both may have had their
    /// effect. One row's answers come in request order, so the cancelled
    /// request's answer lands first (stale, read through [`Ack::late`]),
    /// and the app learns the id it names (a `Lost` or `Closed` names
    /// none). A `false` from [`Rows::learn`] on any later answer,
    /// the re-arm's `Settled` one included, names a second effect: keep the
    /// row ([`Rows::keep`]) and reconcile it.
    ///
    /// A queue that closed while full may refuse `Backlog` once before it
    /// refuses `Closed` (a stale read of its state): nothing was sent either
    /// way.
    pub fn try_start(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
        key: K,
        body: Req,
    ) -> Result<ReqId, Refused> {
        rows.edit_if(marks, |rows| {
            let started = self.start_in(rows, key, body);
            let marked = started.is_ok();
            (started, marked)
        })
    }

    /// [`Self::try_start`] on the rows themselves.
    pub(crate) fn start_in(
        &mut self,
        rows: &mut Rows<K, T, E>,
        key: K,
        body: Req,
    ) -> Result<ReqId, Refused> {
        let place = match rows.place(key) {
            Ok(place) => place,
            // A table full of rows its dead server failed `Lost` (kept) says
            // the service has stopped, not "forget a row".
            Err(Refused::Full) if self.queue.is_closed() => return Err(Refused::Closed),
            Err(refused) => return Err(refused),
        };
        // Stamped only once sent: a refusal uses up no request id.
        let req = ReqId::new(self.stamped + 1);
        match self.queue.try_send(Command {
            row: place.at as u32,
            req,
            key: place.key,
            body: Some(body),
        }) {
            Ok(()) => {
                self.stamped += 1;
                rows.begin(&place, req);
                Ok(req)
            }
            Err(Rejected::Closed(_)) => Err(Refused::Closed),
            Err(_) => Err(Refused::Backlog),
        }
    }

    /// Drop the pending request of the row whose key or second key is
    /// `key`: the server drops its call, and the row goes back to the value
    /// it showed (`Ready`), or `Idle`. Its effect may still have happened,
    /// so its one answer still comes, stale ([`Ack::late`]): the call's own
    /// when it had answered, else `Lost` (dropped while it ran). Until that
    /// answer is applied the row is kept ([`Row::is_kept`]): another key's
    /// start does not take it, so an orders table learns a late order id on
    /// it. A `Lost`, or any answer whose outcome is unknown, makes it
    /// unsure until [`Rows::forget`], and so does the server's end with that
    /// answer lost to a full inbox ([`Applied::Gone`]). Calls made
    /// [`Self::release_cancelled`] free the row at once instead. Returns the
    /// request dropped, or `None` (nothing changed) when no such row is
    /// pending.
    ///
    /// # Errors
    ///
    /// Nothing changed: [`Refused::Backlog`] while the queue is full (the
    /// cancel is still owed: try again in a later frame), and
    /// [`Refused::Closed`] once the server has closed its queue (its
    /// scope's soft cancel, or its end): the call may still answer within
    /// the scope's grace, and the server's end fails the row `Lost` if it
    /// does not. A queue that closed while full may refuse `Backlog` once
    /// before it refuses `Closed`.
    pub fn cancel(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
        key: K,
    ) -> Result<Option<ReqId>, Refused> {
        rows.edit_if(marks, |rows| {
            let cancelled = self.cancel_in(rows, key);
            let marked = matches!(cancelled, Ok(Some(_)));
            (cancelled, marked)
        })
    }

    /// [`Self::cancel`] on the rows themselves.
    pub(crate) fn cancel_in(
        &mut self,
        rows: &mut Rows<K, T, E>,
        key: K,
    ) -> Result<Option<ReqId>, Refused> {
        let Some((at, first, req)) = rows.pending_of(key) else {
            return Ok(None);
        };
        match self.queue.try_send(Command {
            row: at as u32,
            req,
            key: first,
            body: None,
        }) {
            Ok(()) => {}
            Err(Rejected::Closed(_)) => return Err(Refused::Closed),
            Err(_) => return Err(Refused::Backlog),
        }
        if let Some(row) = &mut rows.rows[at] {
            row.remote.cancel();
            if !self.release {
                row.cancelled = req;
            }
        }
        Ok(Some(req))
    }
}

impl<K, Req, T, E> fmt::Debug for Calls<K, Req, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Calls")
            .field("stamped", &self.stamped)
            .finish_non_exhaustive()
    }
}

/// The task's end. Serve it with [`Self::serve`] in a scope's task; its
/// drop fails what is left (see the module doc).
pub struct Server<K, Req, T: Send, E: Send> {
    commands: QueueRx<Command<K, Req>>,
    acks: LastAck<T, E>,
    /// Each row's call: kept here, so the drop pushes the answers in hand.
    slots: Box<[Slot<T, E>]>,
    /// Answers no slot holds, pushed in order before any slot's: a
    /// cancelled request's answer (stale, for [`Ack::late`]): the one that
    /// was waiting for a full inbox, `Lost` for a call dropped while it
    /// ran, or `Closed` for a start the closing drain or the drop took
    /// together with its cancel (answered through its slot, then moved here
    /// by the cancel); and the `Lost` of a start the server refused to run.
    /// Made empty; [`Self::serve`] reserves room for one answer a row as it
    /// starts, on the worker, so the server's first cancels allocate
    /// nothing. Past that it grows where the server runs (on the worker; a
    /// server dropped before its first poll allocates in its drop for the
    /// cancels it finds queued), and keeps its largest capacity for the
    /// server's life.
    ///
    /// Not capped (a cap would drop a 201): it holds one entry for each
    /// call cancelled since the last flush, so between two drains of the
    /// ack inbox at most one for each start and cancel pair the UI made;
    /// the inbox takes the queue's worth and the calls in flight, so in
    /// normal use each flush empties it. The `Lost`s of starts that broke
    /// the table's rule (see `take`) come just before a close, so at most a
    /// queue's worth follow the first. A pending row's answer waits behind
    /// every owed one.
    owed: VecDeque<Owed<T, E>>,
}

/// An answer owed outside the slots: its row, request and result.
type Owed<T, E> = (u32, ReqId, Result<T, Failure<E>>);

/// The server's ack sender. Its drop sends the server's last ack, after
/// the server's own drop has pushed what it could: a field's drop runs
/// also when a value dropped in the server's drop (a body, an answer)
/// panics, so no row is left pending.
struct LastAck<T: Send, E: Send>(Sender<Ack<T, E>, GoneFolds>);

impl<T: Send, E: Send> Drop for LastAck<T, E> {
    fn drop(&mut self) {
        let _ = self.0.try_send(Ack {
            gone: true,
            ..Ack::default()
        });
    }
}

/// A row's call on the worker: its request, deadline and answer. The
/// row's future is kept apart, pinned.
struct Slot<T, E> {
    /// The request it runs or answers; `NONE` when free.
    req: ReqId,
    deadline: Option<Instant>,
    done: Option<Result<T, Failure<E>>>,
    /// Started in this round's take, and not polled yet.
    fresh: bool,
}

impl<T, E> Slot<T, E> {
    /// Free row `at`'s slot for its next start; an answer it still holds
    /// (waiting for a full inbox) moves to `owed`, to be pushed stale.
    fn free(&mut self, at: usize, owed: &mut VecDeque<Owed<T, E>>) {
        if let Some(done) = self.done.take() {
            owed.push_back((at as u32, self.req, done));
        }
        self.req = ReqId::NONE;
        self.deadline = None;
        self.fresh = false;
    }
}

/// Whether row `at`'s slot, holding `req`, is free for a start. One that
/// is not breaks the table's rule (a row starts again only once its last
/// call answered or was cancelled): debug builds panic (the server's end
/// then fails every pending row `Lost`), except this module's tests, which
/// break the rule on purpose; every build then answers that start `Lost`
/// at once, never `Closed`.
fn slot_free(req: ReqId, at: usize) -> bool {
    let free = req == ReqId::NONE;
    debug_assert!(free || cfg!(test), "row {at} restarted while its call runs");
    free
}

/// Row `at`'s future in the pinned table.
fn work<Fut>(works: Pin<&mut [Option<Fut>]>, at: usize) -> Pin<&mut Option<Fut>> {
    // SAFETY: the table is a boxed slice made once and pinned: it is never
    // reallocated or reordered, and an element is only replaced through
    // `Pin::set`, which drops the old future in place.
    unsafe { works.map_unchecked_mut(|works| &mut works[at]) }
}

/// Whether a slot holds a call's own answer: one a handler gave (or its
/// timeout), not the `Closed` of a start no handler saw. Read only by the
/// loom models' count, in a round's cancel ([`stop`]).
const fn ran<T, E>(done: Option<&Result<T, Failure<E>>>) -> bool {
    !matches!(done, None | Some(Err(Failure::Closed)))
}

/// A cancel of `req` for row `at`: drop its call, unless its answer has
/// been pushed already or another start replaced it. Its one answer moves
/// to `owed`, to be pushed stale: the one still waiting for the inbox, or
/// `Lost` for a call dropped while it ran (it may have had its effect).
fn stop<Fut, T, E>(
    works: Pin<&mut [Option<Fut>]>,
    slots: &mut [Slot<T, E>],
    owed: &mut VecDeque<Owed<T, E>>,
    at: usize,
    req: ReqId,
) {
    if let Some(slot) = slots.get_mut(at)
        && slot.req == req
    {
        if ran(slot.done.as_ref()) {
            crate::sync::reach(crate::sync::Branch::CancelMetHeld);
        }
        // Owed before the call's future drops, as `poll_works` keeps its
        // answer: a drop that panics leaves this answer in `owed` and the
        // slot free, as any cancel does, for the server's drop to push,
        // instead of leaving the request to the last ack's sweep.
        slot.done.get_or_insert(Err(Failure::Lost));
        slot.free(at, owed);
        work(works, at).set(None);
    }
}

impl<K, Req, T, E> Server<K, Req, T, E>
where
    K: Copy + Send,
    Req: Send,
    T: Send,
    E: Send,
{
    /// Run `handler` on each start, every row's call at once, and answer
    /// it into the ack inbox: its `Ok` as the value, its `Err` as
    /// [`Failure::App`], and no answer within `opts`' timeout as
    /// [`Failure::TimedOut`]. A cancel drops that row's call (its future),
    /// on the worker. Each wake polls every call in flight: a table holds a
    /// few rows.
    ///
    /// Returns once every call in flight has answered after `cancel` fires
    /// (the scope's hard cancel ends the rest at its grace) or after the
    /// [`Calls`] has dropped; then the server's drop fails the rows left
    /// with [`Failure::Lost`]. From `cancel` on the queue is closed: a start
    /// not yet taken never runs and is answered `Closed`, a cancel not yet
    /// taken drops its call, and a later start or cancel is refused,
    /// changing nothing. A start that finds its row's call still running
    /// (which the table's rule forbids) is never run: it is answered `Lost`
    /// at once, an error is logged, and the server closes as at `cancel`.
    pub async fn serve<F, Fut>(mut self, cancel: Cancel, opts: Serve, mut handler: F)
    where
        F: FnMut(K, Req) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        crate::off_frame_path();
        // Room for a cancel's answer on every row, made here on the worker:
        // the worker's first cancels allocate nothing.
        self.owed.reserve(self.slots.len());
        let mut works: Pin<Box<[Option<Fut>]>> =
            Box::into_pin((0..self.slots.len()).map(|_| None).collect());
        let mut stopped = pin!(cancel.cancelled());
        let mut closing = false;
        // Made only with a timeout: a server without one needs no time
        // driver.
        let mut timer = pin!(
            opts.timeout
                .map(|_| tokio::time::sleep(std::time::Duration::MAX))
        );
        let mut armed = None;
        poll_fn(|cx| {
            crate::off_frame_path();
            if !closing && stopped.as_mut().poll(cx).is_ready() {
                closing = true;
                self.close();
            }
            let open = self.turn(cx, works.as_mut(), &mut handler, opts);
            if let Some(timer) = timer.as_mut().as_pin_mut() {
                expire(cx, timer, &mut armed, works.as_mut(), &mut self.slots);
            }
            let flushed = self.flush(cx);
            if !open && flushed && self.slots.iter().all(|slot| slot.req == ReqId::NONE) {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
        // The calls left drop here, on this worker, before the server's
        // drop fails their rows.
    }

    /// Close the queue, as the scope's soft cancel does: a later start or
    /// cancel is refused, and the next [`Self::turn`] drains it.
    pub(crate) fn close(&mut self) {
        self.commands.close();
    }

    /// One round of the serve: poll the calls in flight, take the waiting
    /// commands (or, once the queue is closed, drain it), then poll the
    /// calls the take started. A call that became ready before its cancel
    /// is taken thus answers with its own value, never `Lost`; a cancel
    /// never polls the call it drops. False once nothing more will be
    /// taken.
    pub(crate) fn turn<F, Fut>(
        &mut self,
        cx: &mut Context<'_>,
        mut works: Pin<&mut [Option<Fut>]>,
        handler: &mut F,
        opts: Serve,
    ) -> bool
    where
        F: FnMut(K, Req) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        poll_works(cx, works.as_mut(), &mut self.slots, false);
        // Closed by the cancel, or by a take that found the rule broken.
        let open = if self.commands.is_closed() {
            self.drain(works.as_mut());
            false
        } else {
            self.take(cx, works.as_mut(), handler, opts)
        };
        poll_works(cx, works, &mut self.slots, true);
        open
    }

    /// Take the waiting commands, at most a queue's worth a poll (then
    /// come back); false once the [`Calls`] has dropped, or once a start
    /// found its row's call still running (the queue is then closed and
    /// drained).
    fn take<F, Fut>(
        &mut self,
        cx: &mut Context<'_>,
        mut works: Pin<&mut [Option<Fut>]>,
        handler: &mut F,
        opts: Serve,
    ) -> bool
    where
        F: FnMut(K, Req) -> Fut,
    {
        for _ in 0..self.commands.capacity() {
            let command = match self.commands.poll_recv(cx) {
                Poll::Ready(Some(command)) => command,
                Poll::Ready(None) => return false,
                Poll::Pending => return true,
            };
            let at = command.row as usize;
            let Some(body) = command.body else {
                stop(
                    works.as_mut(),
                    &mut self.slots,
                    &mut self.owed,
                    at,
                    command.req,
                );
                continue;
            };
            let Some(slot) = self.slots.get_mut(at) else {
                continue;
            };
            // A row starts again only once its last call answered (its
            // slot freed as the answer moved into an ack) or was cancelled
            // (the cancel ahead of this start in the queue). Should that
            // ever break, run neither over the other: the body drops
            // unrun, this start is answered `Lost` at once, and the queue
            // closes as at the cancel (the starts behind it are answered
            // `Closed`, unrun).
            if !slot_free(slot.req, at) {
                tracing::error!(
                    target: "kui_tokio",
                    "keyed calls: row {at} restarted while its call runs; the server closes"
                );
                drop(body);
                self.owed
                    .push_back((command.row, command.req, Err(Failure::Lost)));
                self.commands.close();
                self.drain(works);
                return false;
            }
            // The slot holds the request before the handler runs: should
            // the handler panic, the server's drop still answers it (`Lost`,
            // through the last ack or its queued cancel).
            slot.req = command.req;
            slot.done = None;
            slot.fresh = true;
            work(works.as_mut(), at).set(Some(handler(command.key, body)));
            slot.deadline = opts.timeout.map(|timeout| Instant::now() + timeout);
        }
        cx.waker().wake_by_ref();
        true
    }

    /// After the soft cancel: apply the cancels the closed queue still
    /// holds, and answer its starts `Closed` unrun (their bodies drop
    /// here); the flush pushes those answers. A start whose row's slot is
    /// not free is answered `Lost` (owed), never `Closed` through another
    /// call's slot.
    fn drain<Fut>(&mut self, mut works: Pin<&mut [Option<Fut>]>) {
        while let Some(command) = self.commands.try_recv() {
            let at = command.row as usize;
            if command.body.is_none() {
                stop(
                    works.as_mut(),
                    &mut self.slots,
                    &mut self.owed,
                    at,
                    command.req,
                );
            } else if let Some(slot) = self.slots.get_mut(at) {
                if slot_free(slot.req, at) {
                    slot.req = command.req;
                    slot.done = Some(Err(Failure::Closed));
                } else {
                    self.owed
                        .push_back((command.row, command.req, Err(Failure::Lost)));
                }
            }
        }
    }

    /// Push the answers: the one a full inbox refused first, then the owed
    /// ones, oldest first, then each row's in turn. True when nothing is
    /// left to push; false while the inbox is full (the next drain wakes
    /// this).
    pub(crate) fn flush(&mut self, cx: &mut Context<'_>) -> bool {
        loop {
            match self.acks.0.retry() {
                // Closed: nobody waits; the answers drop.
                Ok(()) | Err(TryPushError::Closed(())) => {}
                Err(TryPushError::Full(())) => match self.acks.0.poll_ready(cx) {
                    Poll::Ready(Ok(())) => continue,
                    Poll::Ready(Err(_)) => {}
                    Poll::Pending => return false,
                },
            }
            if self.push().is_none() {
                return true;
            }
        }
    }
}

impl<K, Req, T: Send, E: Send> Server<K, Req, T, E> {
    /// Push one answer, the oldest owed one first, else a row's (freeing its
    /// slot); `None` when no answer is waiting. A refusal keeps the ack as
    /// the sender's spare, for its retry.
    fn push(&mut self) -> Option<Result<(), TryPushError<()>>> {
        if let Some((row, req, result)) = self.owed.pop_front() {
            return Some(self.send(row, req, result));
        }
        let at = self.slots.iter().position(|slot| slot.done.is_some())?;
        self.push_at(at)
    }

    /// Push row `at`'s answer, freeing its slot.
    fn push_at(&mut self, at: usize) -> Option<Result<(), TryPushError<()>>> {
        let slot = &mut self.slots[at];
        let result = slot.done.take()?;
        let req = std::mem::replace(&mut slot.req, ReqId::NONE);
        Some(self.send(at as u32, req, result))
    }

    /// Push `result` for row `row`'s request `req`. The value the pooled
    /// ack still held (one an apply left in it) drops after the push, so a
    /// drop that panics never stops this answer, as in K1's
    /// `Server::answer`.
    fn send(
        &mut self,
        row: u32,
        req: ReqId,
        result: Result<T, Failure<E>>,
    ) -> Result<(), TryPushError<()>> {
        let mut old = None;
        let pushed = self.acks.0.try_send_with(|ack| {
            ack.row = row;
            ack.req = req;
            old = ack.result.replace(result);
            ack.gone = false;
            ack.late = false;
        });
        drop(old);
        pushed
    }
}

/// Poll the calls in flight (only those the last take started, when
/// `fresh`), keeping each answer in its slot.
fn poll_works<Fut, T, E>(
    cx: &mut Context<'_>,
    mut works: Pin<&mut [Option<Fut>]>,
    slots: &mut [Slot<T, E>],
    fresh: bool,
) where
    Fut: Future<Output = Result<T, E>>,
{
    for (at, slot) in slots.iter_mut().enumerate() {
        if fresh && !slot.fresh {
            continue;
        }
        slot.fresh = false;
        let mut running = work(works.as_mut(), at);
        let Some(future) = running.as_mut().as_pin_mut() else {
            continue;
        };
        if let Poll::Ready(result) = future.poll(cx) {
            // Kept before the finished future drops: a drop that panics
            // leaves the answer in the slot, for the server's drop to push.
            slot.deadline = None;
            slot.done = Some(result.map_err(Failure::App));
            running.set(None);
        }
    }
}

/// Answer `TimedOut` for every call past its deadline, and keep the timer
/// set to the earliest deadline left.
fn expire<Fut, T, E>(
    cx: &mut Context<'_>,
    mut timer: Pin<&mut tokio::time::Sleep>,
    armed: &mut Option<Instant>,
    mut works: Pin<&mut [Option<Fut>]>,
    slots: &mut [Slot<T, E>],
) {
    loop {
        let Some(earliest) = slots.iter().filter_map(|slot| slot.deadline).min() else {
            return;
        };
        if *armed != Some(earliest) {
            timer.as_mut().reset(earliest);
            *armed = Some(earliest);
        }
        if timer.as_mut().poll(cx).is_pending() {
            return;
        }
        *armed = None;
        let now = Instant::now();
        for (at, slot) in slots.iter_mut().enumerate() {
            if slot.deadline.is_some_and(|deadline| deadline <= now) {
                // Kept before the call's future drops, as in `poll_works`:
                // a drop that panics leaves `TimedOut` in the slot, for the
                // server's drop to push.
                slot.deadline = None;
                slot.done = Some(Err(Failure::TimedOut));
                work(works.as_mut(), at).set(None);
            }
        }
    }
}

impl<K, Req, T: Send, E: Send> Server<K, Req, T, E> {
    /// Push the answers in hand, in order, while the inbox takes them: the
    /// one a full inbox refused first. False once a push is refused (or
    /// the inbox has gone).
    fn push_all(&mut self) -> bool {
        if self.acks.0.retry().is_err() {
            return false;
        }
        loop {
            match self.push() {
                Some(Ok(())) => {}
                Some(Err(_)) => return false,
                None => return true,
            }
        }
    }
}

impl<K, Req, T: Send, E: Send> Drop for Server<K, Req, T, E> {
    /// Close the queue (a later start is refused `Closed`), push the
    /// answers in hand (an answer a full inbox refused first, then the owed
    /// ones, then each row's) until the inbox refuses one, then take the
    /// commands never taken: a cancel frees its row's slot and owes its
    /// one answer (the one the slot still holds, else `Lost`: the call's
    /// future has dropped, or drops with the serve); a start's body drops
    /// here, unrun, and is answered `Closed` through its row's free slot.
    /// Then push again, the inbox retried once more (the window may have
    /// drained it meanwhile). What a full inbox still refuses drops. Last,
    /// `LastAck`'s drop sends the last ack, which fails every pending row
    /// `Lost` (a start answered nothing here among them) and marks unsure
    /// every row still waiting for a cancelled request's answer.
    fn drop(&mut self) {
        self.commands.close();
        self.push_all();
        while let Some(command) = self.commands.try_recv() {
            let at = command.row as usize;
            let Some(slot) = self.slots.get_mut(at) else {
                continue;
            };
            if command.body.is_none() {
                if slot.req == command.req {
                    slot.done.get_or_insert(Err(Failure::Lost));
                    slot.free(at, &mut self.owed);
                }
                continue;
            }
            // Pushed after the owed answers, so after its row's earlier
            // ones. A slot still holding a call breaks the table's rule:
            // the start is left pending, and fails `Lost` at the last ack.
            if slot.req == ReqId::NONE {
                slot.req = command.req;
                slot.done = Some(Err(Failure::Closed));
            }
        }
        self.push_all();
    }
}

impl<K, Req, T: Send, E: Send> fmt::Debug for Server<K, Req, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("rows", &self.slots.len())
            .finish_non_exhaustive()
    }
}

/// The table's rule broken on purpose (F-603). A start that finds its row's
/// slot still holding a call is never answered `Closed` through that slot,
/// by the closing drain, a take or the server's drop: the drain and the take
/// answer it `Lost` at once; a slot its queued cancel frees answers the
/// start behind it `Closed` exactly.
#[cfg(all(test, not(loom)))]
mod tests {
    use std::task::{Context, Waker};

    use kui_core::cells::Changes;
    use kui_core::inbox::Budget;

    use super::*;

    /// A call that never answers.
    type Never = std::future::Pending<Result<u32, ()>>;

    /// What an ack carried: its row, request, result and last-ack flag.
    type Seen = (u32, u64, Option<Result<u32, Failure<()>>>, bool);

    struct Parts {
        calls: Calls<u32, u32, u32, ()>,
        acks: Inbox<Ack<u32, ()>>,
        server: Server<u32, u32, u32, ()>,
        works: Pin<Box<[Option<Never>]>>,
    }

    /// A table of `rows`, its row 0 holding request 1's call (running, a
    /// future in its work).
    fn busy(rows: usize) -> Parts {
        let changes = Changes::new(64, || {});
        let (calls, _rows, acks, mut server) = table::<u32, u32, u32, ()>(&changes, rows);
        let mut works: Pin<Box<[Option<Never>]>> = Box::into_pin((0..rows).map(|_| None).collect());
        work(works.as_mut(), 0).set(Some(std::future::pending()));
        server.slots[0].req = ReqId::new(1);
        Parts {
            calls,
            acks,
            server,
            works,
        }
    }

    fn send(parts: &mut Parts, row: u32, req: u64, body: Option<u32>) {
        let sent = parts.calls.queue.try_send(Command {
            row,
            req: ReqId::new(req),
            key: row,
            body,
        });
        assert!(sent.is_ok(), "room in the queue");
    }

    /// The answers owed: (row, request, result).
    fn owed(server: &Server<u32, u32, u32, ()>) -> Vec<(u32, u64, Result<u32, Failure<()>>)> {
        server
            .owed
            .iter()
            .map(|(row, req, result)| (*row, req.get(), result.clone()))
            .collect()
    }

    fn seen(acks: &mut Inbox<Ack<u32, ()>>) -> Vec<Seen> {
        let mut seen = Vec::new();
        acks.drain(Budget::UNLIMITED, |ack| {
            seen.push((ack.row, ack.req.get(), ack.result.take(), ack.gone));
        });
        seen
    }

    #[test]
    fn the_closing_drain_never_answers_closed_through_a_busy_slot() {
        let mut parts = busy(2);
        send(&mut parts, 0, 2, Some(20));
        send(&mut parts, 1, 3, Some(30));
        parts.server.commands.close();
        parts.server.drain(parts.works.as_mut());
        let slot = &parts.server.slots[0];
        assert_eq!(
            (slot.req, slot.done.is_none()),
            (ReqId::new(1), true),
            "row 0's call untouched, its start unanswered"
        );
        assert!(parts.works[0].is_some(), "row 0's call still runs");
        assert_eq!(
            owed(&parts.server),
            [(0, 2, Err(Failure::Lost))],
            "row 0's start answered Lost at once"
        );
        let free = &parts.server.slots[1];
        assert_eq!(
            (free.req, free.done.clone()),
            (ReqId::new(3), Some(Err(Failure::Closed))),
            "row 1's start, unrun, answered Closed"
        );
    }

    #[test]
    fn a_take_never_runs_a_start_over_a_running_call_and_closes() {
        let mut parts = busy(2);
        send(&mut parts, 0, 2, Some(20));
        send(&mut parts, 1, 3, Some(30));
        let mut ran = Vec::new();
        let mut handler = |key: u32, body: u32| {
            ran.push((key, body));
            std::future::pending()
        };
        let mut cx = Context::from_waker(Waker::noop());
        let open = parts.server.take(
            &mut cx,
            parts.works.as_mut(),
            &mut handler,
            Serve::default(),
        );
        assert!(!open, "the take closed the server");
        assert!(ran.is_empty(), "no start ran: {ran:?}");
        assert!(parts.server.commands.is_closed());
        assert_eq!(parts.server.slots[0].req, ReqId::new(1));
        assert!(parts.works[0].is_some(), "row 0's call still runs");
        assert_eq!(
            owed(&parts.server),
            [(0, 2, Err(Failure::Lost))],
            "the start it refused answered Lost at once"
        );
        assert_eq!(
            parts.server.slots[1].done.clone(),
            Some(Err(Failure::Closed)),
            "the start behind it, unrun, answered Closed"
        );
        // The flush pushes the owed `Lost` first, then the row's answer.
        assert!(parts.server.flush(&mut cx), "all pushed");
        assert_eq!(
            seen(&mut parts.acks),
            [
                (0, 2, Some(Err(Failure::Lost)), false),
                (1, 3, Some(Err(Failure::Closed)), false)
            ]
        );
    }

    #[test]
    fn the_drop_answers_closed_only_through_a_free_slot() {
        // Row 0 busy: its start gets no answer (the last ack fails it).
        let mut parts = busy(2);
        send(&mut parts, 0, 2, Some(20));
        send(&mut parts, 1, 3, Some(30));
        let Parts {
            calls,
            mut acks,
            server,
            works,
        } = parts;
        drop(works);
        drop(server);
        // The last ack folds into the newest waiting one.
        assert_eq!(seen(&mut acks), [(1, 3, Some(Err(Failure::Closed)), true)]);
        drop(calls);
        // Row 0 freed by its queued cancel first: its start is answered
        // `Closed`, exactly (the positive control), after the cancelled
        // call's own answer, `Lost` (F-609).
        let mut parts = busy(2);
        send(&mut parts, 0, 1, None);
        send(&mut parts, 0, 2, Some(20));
        let Parts {
            mut acks, server, ..
        } = parts;
        drop(server);
        assert_eq!(
            seen(&mut acks),
            [
                (0, 1, Some(Err(Failure::Lost)), false),
                (0, 2, Some(Err(Failure::Closed)), true)
            ]
        );
    }

    /// A cancel of a call still running owes it its one answer, `Lost`
    /// (F-609): taken by a take, or by the closing drain, the call's future
    /// dropped and its slot freed.
    #[test]
    fn a_cancel_of_a_running_call_owes_it_lost() {
        for closing in [false, true] {
            let mut parts = busy(2);
            send(&mut parts, 0, 1, None);
            if closing {
                parts.server.close();
            }
            let mut cx = Context::from_waker(Waker::noop());
            let mut handler = |_: u32, _: u32| std::future::pending();
            parts.server.turn(
                &mut cx,
                parts.works.as_mut(),
                &mut handler,
                Serve::default(),
            );
            assert!(parts.works[0].is_none(), "its call dropped");
            assert_eq!(parts.server.slots[0].req, ReqId::NONE, "its slot free");
            assert_eq!(
                owed(&parts.server),
                [(0, 1, Err(Failure::Lost))],
                "closing {closing}"
            );
        }
    }

    /// The drop answers a cancel it takes of a call still running `Lost`,
    /// while the inbox takes answers (F-609); the last ack folds into it.
    #[test]
    fn the_drop_answers_a_cancelled_running_call_lost() {
        let mut parts = busy(2);
        send(&mut parts, 0, 1, None);
        let Parts {
            mut acks, server, ..
        } = parts;
        drop(server);
        assert_eq!(seen(&mut acks), [(0, 1, Some(Err(Failure::Lost)), true)]);
    }

    /// A cancel taken while its call's own answer waits in the slot (the
    /// inbox was full) owes that answer, never `Lost`: a 201 that waits
    /// keeps its order id. By a take, or by the closing drain.
    #[test]
    fn a_cancel_of_a_call_whose_answer_waits_owes_that_answer() {
        for closing in [false, true] {
            let mut parts = busy(2);
            work(parts.works.as_mut(), 0).set(None);
            parts.server.slots[0].done = Some(Ok(7));
            send(&mut parts, 0, 1, None);
            if closing {
                parts.server.close();
            }
            let mut cx = Context::from_waker(Waker::noop());
            let mut handler = |_: u32, _: u32| std::future::pending();
            parts.server.turn(
                &mut cx,
                parts.works.as_mut(),
                &mut handler,
                Serve::default(),
            );
            assert_eq!(owed(&parts.server), [(0, 1, Ok(7))], "closing {closing}");
        }
    }

    /// A call pending at its first poll and ready with its body at the
    /// next.
    struct Twice(bool, u32);

    impl Future for Twice {
        type Output = Result<u32, ()>;

        fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            if self.0 {
                Poll::Ready(Ok(self.1))
            } else {
                self.0 = true;
                Poll::Pending
            }
        }
    }

    /// A round polls the calls in flight before it takes their cancels, so
    /// a call ready before its cancel is taken answers itself (F-609): row
    /// 0's call, ready by the round that takes its cancel, answers its own
    /// value; row 1's call, started and cancelled in that round's take, is
    /// never polled and owes `Lost`.
    #[test]
    fn a_round_polls_the_calls_in_flight_before_it_takes_their_cancels() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, acks, mut server) = table::<u32, u32, u32, ()>(&changes, 2);
        let mut works: Pin<Box<[Option<Twice>]>> = Box::into_pin((0..2).map(|_| None).collect());
        let mut handler = |_: u32, body: u32| Twice(false, body);
        let mut cx = Context::from_waker(Waker::noop());
        let mut send = |row: u32, req: u64, body: Option<u32>| {
            let sent = calls.queue.try_send(Command {
                row,
                req: ReqId::new(req),
                key: row,
                body,
            });
            assert!(sent.is_ok(), "room in the queue");
        };
        send(0, 1, Some(10));
        assert!(server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default()));
        assert!(server.slots[0].done.is_none(), "pending at its first poll");
        send(0, 1, None);
        send(1, 2, Some(20));
        send(1, 2, None);
        assert!(server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default()));
        assert_eq!(owed(&server), [(0, 1, Ok(10)), (1, 2, Err(Failure::Lost))]);
        drop((server, acks));
    }

    /// A handler that panics in its synchronous call, its cancel queued
    /// behind it: the server's drop still answers that request `Lost`,
    /// since the slot held the request before the handler ran.
    #[test]
    fn a_handler_that_panics_with_its_cancel_queued_is_answered_lost() {
        let mut parts = busy(2);
        work(parts.works.as_mut(), 0).set(None);
        parts.server.slots[0].req = ReqId::NONE;
        send(&mut parts, 0, 1, Some(10));
        send(&mut parts, 0, 1, None);
        let Parts {
            mut acks,
            mut server,
            mut works,
            ..
        } = parts;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut handler = |_: u32, _: u32| -> Never { panic!("the handler panics, as asked") };
            let mut cx = Context::from_waker(Waker::noop());
            server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default());
        }));
        assert!(panicked.is_err(), "the handler panicked");
        drop(server);
        assert_eq!(seen(&mut acks), [(0, 1, Some(Err(Failure::Lost)), true)]);
    }

    /// A body whose drop panics.
    struct Bomb;

    impl Drop for Bomb {
        fn drop(&mut self) {
            panic!("a body's drop panics, as asked");
        }
    }

    /// The server's last ack goes from its sender's drop, which runs even
    /// when the server's drop unwinds (F-609): a start's body that panics
    /// as the server's drop drops it still leaves the last ack sent, so the
    /// window fails the row `Lost` and no row stays pending.
    #[test]
    fn a_body_that_panics_in_the_drop_still_lets_the_last_ack_go() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, mut acks, server) = table::<u32, Bomb, u32, ()>(&changes, 1);
        let sent = calls.queue.try_send(Command {
            row: 0,
            req: ReqId::new(1),
            key: 0,
            body: Some(Bomb),
        });
        assert!(sent.is_ok(), "room in the queue");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(server)));
        assert!(panicked.is_err(), "the body's drop panicked");
        assert_eq!(seen(&mut acks), [(0, 0, None, true)], "the last ack only");
    }

    /// An answer value whose drop panics once armed.
    struct Armed(bool);

    impl Drop for Armed {
        fn drop(&mut self) {
            assert!(!self.0, "an answer value's drop panics, as asked");
        }
    }

    /// A pooled ack may still hold a value an apply left in it (armed here
    /// by the window's drain), and the next fill replaces it. A drop that
    /// panics there still lets that push's answer go: the old value drops
    /// after the push (F-617).
    #[test]
    fn a_pooled_ack_value_that_panics_in_the_drop_still_lets_the_answer_go() {
        let changes = Changes::new(64, || {});
        let (_calls, _rows, mut acks, mut server) = table::<u32, u32, Armed, ()>(&changes, 1);
        assert!(server.send(0, ReqId::new(1), Ok(Armed(false))).is_ok());
        acks.drain(Budget::UNLIMITED, |ack| {
            if let Some(Ok(value)) = &mut ack.result {
                value.0 = true;
            }
        });
        assert!(server.send(0, ReqId::new(2), Ok(Armed(false))).is_ok());
        acks.drain(Budget::UNLIMITED, |_| {});
        assert!(server.send(0, ReqId::new(3), Ok(Armed(false))).is_ok());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            server.send(0, ReqId::new(4), Ok(Armed(false)))
        }));
        assert!(panicked.is_err(), "the pooled value's drop panicked");
        let mut seen = Vec::new();
        acks.drain(Budget::UNLIMITED, |ack| seen.push(ack.req.get()));
        assert_eq!(
            seen,
            [3, 4],
            "the answer pushed before the old value dropped"
        );
    }

    /// A call ready at its first poll whose future's drop panics.
    struct Finished(u32);

    impl Future for Finished {
        type Output = Result<u32, ()>;

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Ready(Ok(self.0))
        }
    }

    impl Drop for Finished {
        fn drop(&mut self) {
            panic!("a finished call's drop panics, as asked");
        }
    }

    /// A call's answer is kept in its slot before its finished future drops
    /// (F-617): a drop that panics there still leaves the answer for the
    /// server's drop to push, and the last ack folds into it.
    #[test]
    fn a_call_whose_future_panics_in_the_drop_still_answers() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, mut acks, mut server) = table::<u32, u32, u32, ()>(&changes, 1);
        let mut works: Pin<Box<[Option<Finished>]>> = Box::into_pin(Box::new([None]));
        let sent = calls.queue.try_send(Command {
            row: 0,
            req: ReqId::new(1),
            key: 0,
            body: Some(5),
        });
        assert!(sent.is_ok(), "room in the queue");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut handler = |_: u32, body: u32| Finished(body);
            let mut cx = Context::from_waker(Waker::noop());
            server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default());
        }));
        assert!(panicked.is_err(), "the finished call's drop panicked");
        drop(server);
        assert_eq!(seen(&mut acks), [(0, 1, Some(Ok(5)), true)]);
    }

    /// A call that never answers and whose future's drop panics (unless a
    /// panic already unwinds, so a failed assert reports, not aborts).
    struct Stuck;

    impl Future for Stuck {
        type Output = Result<u32, ()>;

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Pending
        }
    }

    impl Drop for Stuck {
        fn drop(&mut self) {
            assert!(
                std::thread::panicking(),
                "a running call's drop panics, as asked"
            );
        }
    }

    /// A cancel owes the call's `Lost` and frees its slot before the call's
    /// future drops (F-623): a drop that panics there leaves that answer in
    /// `owed`, as any cancel does, and the server's drop pushes it, then
    /// answers the start queued behind the cancel `Closed` through the free
    /// slot, with the last ack folded in. The request does not wait for the
    /// last ack's sweep. (`tests/calls.rs` has the timeout's case, whose
    /// timer needs a runtime.)
    #[test]
    fn a_cancelled_call_whose_future_panics_in_the_drop_still_answers_lost() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, mut acks, mut server) = table::<u32, u32, u32, ()>(&changes, 1);
        let mut works: Pin<Box<[Option<Stuck>]>> = Box::into_pin(Box::new([None]));
        let mut handler = |_: u32, _: u32| Stuck;
        let mut cx = Context::from_waker(Waker::noop());
        for (req, body) in [(1, Some(5)), (1, None), (2, Some(6))] {
            let sent = calls.queue.try_send(Command {
                row: 0,
                req: ReqId::new(req),
                key: 0,
                body,
            });
            assert!(sent.is_ok(), "room in the queue");
            if req == 1 && body.is_some() {
                assert!(server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default()));
                assert!(works[0].is_some(), "the call runs");
            }
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            server.turn(&mut cx, works.as_mut(), &mut handler, Serve::default());
        }));
        assert!(panicked.is_err(), "the cancelled call's drop panicked");
        assert!(works[0].is_none(), "the call dropped");
        assert_eq!(owed(&server), [(0, 1, Err(Failure::Lost))]);
        assert_eq!(server.slots[0].req, ReqId::NONE, "the slot is free");
        drop(server);
        assert_eq!(
            seen(&mut acks),
            [
                (0, 1, Some(Err(Failure::Lost)), false),
                (0, 2, Some(Err(Failure::Closed)), true)
            ]
        );
    }

    /// The drop with the inbox full: a cancelled running call's `Lost`
    /// cannot go, so its row, still waiting for it, turns unsure at the
    /// last ack (which folds into the full inbox).
    #[test]
    fn the_drop_with_a_full_inbox_leaves_the_last_ack_to_mark_the_row_unsure() {
        let mut parts = busy(1);
        for n in 1..=3 {
            assert!(parts.server.send(0, ReqId::new(10 + n), Ok(0)).is_ok());
        }
        send(&mut parts, 0, 1, None);
        let Parts {
            mut acks, server, ..
        } = parts;
        drop(server);
        let mut rows = Rows {
            rows: vec![Some(Row {
                key: 0_u32,
                second: None,
                started: ReqId::new(1),
                remote: Remote::Idle,
                cancelled: ReqId::new(1),
                unsure: false,
            })]
            .into_boxed_slice(),
        };
        let mut applied = Vec::new();
        acks.drain(Budget::UNLIMITED, |ack| {
            applied.push(ack.apply_in(&mut rows).0)
        });
        assert_eq!(
            applied,
            [
                Applied::Stale {
                    req: ReqId::new(11)
                },
                Applied::Stale {
                    req: ReqId::new(12)
                },
                Applied::Gone(None)
            ]
        );
        let row = rows.row(0).expect("its row");
        assert_eq!((row.cancelled, row.is_unsure()), (ReqId::NONE, true));
    }

    /// The window's ack inbox, for a body whose drop drains it, and what
    /// those drains saw.
    type Window = (Option<Inbox<Ack<u32, ()>>>, Vec<Seen>);

    thread_local! {
        /// The [`Window`] a [`Drains`] body reads. A thread's own cell, not
        /// a lock: the server's drop runs on the test's thread.
        static WINDOW: std::cell::RefCell<Window> =
            const { std::cell::RefCell::new((None, Vec::new())) };
    }

    /// A body whose drop drains the ack inbox, as the window's frame may
    /// while the server's drop takes the commands, between its two pushes.
    struct Drains;

    impl Drop for Drains {
        fn drop(&mut self) {
            WINDOW.with(|window| {
                let (acks, drained) = &mut *window.borrow_mut();
                if let Some(acks) = acks {
                    drained.extend(seen(acks));
                }
            });
        }
    }

    /// The drop pushes again after it takes the commands: an owed answer
    /// the first push found the inbox full for goes once the window has
    /// drained, and so does an untaken start's `Closed`. Here the drain
    /// comes from that start's body, dropped between the two pushes.
    #[test]
    fn the_drops_second_push_sends_what_a_drain_between_made_room_for() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, acks, mut server) =
            table_sized::<u32, Drains, u32, ()>(&changes, 2, 2);
        assert!(server.send(1, ReqId::new(8), Ok(0)).is_ok());
        assert!(
            server.send(1, ReqId::new(9), Ok(0)).is_ok(),
            "the inbox is full"
        );
        server.owed.push_back((0, ReqId::new(5), Ok(7)));
        let sent = calls.queue.try_send(Command {
            row: 1,
            req: ReqId::new(3),
            key: 1,
            body: Some(Drains),
        });
        assert!(sent.is_ok(), "room in the queue");
        WINDOW.with(|window| window.borrow_mut().0 = Some(acks));
        drop(server);
        let (acks, mut all) = WINDOW.with(|window| std::mem::take(&mut *window.borrow_mut()));
        all.extend(seen(&mut acks.expect("the inbox")));
        assert_eq!(
            all,
            [
                (1, 8, Some(Ok(0)), false),
                (1, 9, Some(Ok(0)), false),
                (0, 5, Some(Ok(7)), false),
                (1, 3, Some(Err(Failure::Closed)), true)
            ],
            "the owed answer and the untaken start's `Closed`, pushed by the second push"
        );
    }

    /// The drop's cancel of a call whose answer waits in its slot keeps
    /// that answer, never `Lost` (F-617); the second push sends it once a
    /// drain made room. The inbox is full and a refused answer waits as the
    /// sender's spare, so the drop's first push stops at that spare's retry
    /// and leaves the slot's answer for the cancel to meet. (With no spare
    /// waiting, the first push would move the answer out of the slot and
    /// the cancel would find the slot free.)
    #[test]
    fn the_drops_cancel_of_a_held_answer_keeps_it() {
        let changes = Changes::new(64, || {});
        let (mut calls, _rows, acks, mut server) =
            table_sized::<u32, Drains, u32, ()>(&changes, 2, 3);
        for req in 8..=10 {
            assert!(server.send(1, ReqId::new(req), Ok(0)).is_ok(), "{req}");
        }
        assert!(
            server.send(1, ReqId::new(11), Ok(0)).is_err(),
            "the inbox is full: the fourth answer waits as the spare"
        );
        server.slots[0].req = ReqId::new(5);
        server.slots[0].done = Some(Ok(7));
        for (row, req, body) in [(0, 5, None), (1, 12, Some(Drains))] {
            let sent = calls.queue.try_send(Command {
                row,
                req: ReqId::new(req),
                key: row,
                body,
            });
            assert!(sent.is_ok(), "room in the queue");
        }
        WINDOW.with(|window| window.borrow_mut().0 = Some(acks));
        drop(server);
        let (acks, mut all) = WINDOW.with(|window| std::mem::take(&mut *window.borrow_mut()));
        all.extend(seen(&mut acks.expect("the inbox")));
        assert_eq!(
            all,
            [
                (1, 8, Some(Ok(0)), false),
                (1, 9, Some(Ok(0)), false),
                (1, 10, Some(Ok(0)), false),
                (1, 11, Some(Ok(0)), false),
                (0, 5, Some(Ok(7)), false),
                (1, 12, Some(Err(Failure::Closed)), true)
            ],
            "the held answer kept by the drop's cancel"
        );
    }

    /// The table reserves no room for the owed answers: `serve` does, on
    /// the worker (F-623). `tests/allocations.rs` counts both ends.
    #[test]
    fn the_table_reserves_no_owed_answers_on_the_ui_thread() {
        let changes = Changes::new(64, || {});
        let (_calls, _rows, _acks, server) = table::<u32, u32, u32, ()>(&changes, 4);
        assert_eq!(server.owed.capacity(), 0);
    }

    /// The ack inbox takes an answer for every command the queue holds and
    /// every call in flight (`3 * rows`) before it refuses one (F-609).
    #[test]
    fn the_ack_inbox_holds_the_queues_and_the_calls_answers() {
        let changes = Changes::new(64, || {});
        let (calls, _rows, acks, mut server) = table::<u32, u32, u32, ()>(&changes, 2);
        assert_eq!(calls.queue.capacity(), 4, "a start and a cancel a row");
        for n in 1..=6 {
            assert!(server.send(0, ReqId::new(n), Ok(0)).is_ok(), "answer {n}");
        }
        assert!(
            server.send(0, ReqId::new(7), Ok(0)).is_err(),
            "the seventh is refused"
        );
        drop((server, acks));
    }

    /// The drop pushes what is owed before a row's answer: a late answer
    /// waiting in `owed`, then the `Closed` of a start it never took, the
    /// last ack folded into it.
    #[test]
    fn the_drop_pushes_what_is_owed_first() {
        let mut parts = busy(2);
        parts.server.owed.push_back((0, ReqId::new(5), Ok(7)));
        send(&mut parts, 1, 3, Some(30));
        let Parts {
            mut acks, server, ..
        } = parts;
        drop(server);
        assert_eq!(
            seen(&mut acks),
            [
                (0, 5, Some(Ok(7)), false),
                (1, 3, Some(Err(Failure::Closed)), true)
            ]
        );
    }

    /// Which settled rows the table keeps from another key: those with a
    /// second key, a cancelled request still to answer, or the unsure
    /// mark. A pending row is never taken either.
    #[test]
    fn a_row_is_kept_for_a_second_key_a_cancel_or_the_unsure_mark() {
        let req = ReqId::new(1);
        for second in [None, Some(9_u32)] {
            for cancelled in [ReqId::NONE, req] {
                for unsure in [false, true] {
                    let row = Row {
                        key: 1_u32,
                        second,
                        started: req,
                        remote: Remote::<u32, ()>::Ready { req, value: 7 },
                        cancelled,
                        unsure,
                    };
                    let want = second.is_some() || cancelled != ReqId::NONE || unsure;
                    assert_eq!(
                        row.is_kept(),
                        want,
                        "second {second:?}, cancelled {cancelled:?}, unsure {unsure}"
                    );
                    assert_eq!(row.takeable(), !want);
                }
            }
        }
        let pending = Row {
            key: 1_u32,
            second: None,
            started: req,
            remote: Remote::<u32, ()>::Pending {
                req,
                last: None,
                error: None,
            },
            cancelled: ReqId::NONE,
            unsure: false,
        };
        assert!(!pending.takeable(), "a pending row is never taken");
    }

    /// A stale ack that ends its row's wait for a cancelled request's
    /// answer (the stamp cleared) reports the rows changed, so the apply
    /// marks them; an earlier request's final answer changes nothing
    /// (F-617).
    #[test]
    fn a_stale_apply_that_ends_a_wait_reports_the_rows_changed() {
        let mut rows = Rows {
            rows: vec![Some(Row {
                key: 1_u32,
                second: None,
                started: ReqId::new(6),
                remote: Remote::<u32, ()>::Pending {
                    req: ReqId::new(6),
                    last: None,
                    error: None,
                },
                cancelled: ReqId::new(5),
                unsure: false,
            })]
            .into_boxed_slice(),
        };
        assert_eq!(
            answer(4, Ok(1)).apply_in(&mut rows),
            (Applied::Stale { req: ReqId::new(4) }, false),
            "an earlier one, final"
        );
        assert_eq!(
            answer(5, Ok(1)).apply_in(&mut rows),
            (Applied::Stale { req: ReqId::new(5) }, true),
            "its own: the wait ends"
        );
        let row = rows.rows[0].as_ref().expect("its row");
        assert_eq!((row.cancelled, row.is_kept()), (ReqId::NONE, false));
    }

    /// A `release_cancelled` table frees a row at its cancel only: a row
    /// that timed out stays unsure and kept through an `Ok` re-arm, so
    /// another key's start is refused `Full` until the app forgets it
    /// (F-617).
    #[test]
    fn a_release_table_keeps_a_row_that_turned_unsure_until_forgotten() {
        let changes = Changes::new(64, || {});
        let (calls, mut rows, _acks, mut server) = table::<u32, u32, u32, ()>(&changes, 1);
        let mut calls = calls.release_cancelled();
        assert_eq!(calls.start_in(&mut rows, 1, 10), Ok(ReqId::new(1)));
        let (settled, _) = answer(1, Err(Failure::TimedOut)).apply_in(&mut rows);
        assert_eq!(settled, Applied::Settled(1));
        assert_eq!(
            calls.start_in(&mut rows, 1, 11),
            Ok(ReqId::new(2)),
            "re-armed"
        );
        let (settled, _) = answer(2, Ok(7)).apply_in(&mut rows);
        assert_eq!(settled, Applied::Settled(1));
        while server.commands.try_recv().is_some() {}
        assert_eq!(
            calls.start_in(&mut rows, 2, 20),
            Err(Refused::Full),
            "the unsure row is kept"
        );
        assert!(rows.forget(1));
        assert_eq!(
            calls.start_in(&mut rows, 2, 20),
            Ok(ReqId::new(3)),
            "forgotten: free"
        );
    }

    /// A refused start uses up no request id (F-615): after `Backlog` and
    /// `Closed`, the request id stays the last one sent.
    #[test]
    fn a_refused_start_uses_up_no_request_id() {
        let changes = Changes::new(64, || {});
        let (mut calls, mut rows, _acks, mut server) = table::<u32, u32, u32, ()>(&changes, 2);
        for req in 1..=4 {
            let sent = calls.queue.try_send(Command {
                row: 0,
                req: ReqId::new(req),
                key: 0,
                body: None,
            });
            assert!(sent.is_ok(), "room in the queue");
        }
        assert_eq!(calls.start_in(&mut rows, 1, 10), Err(Refused::Backlog));
        while server.commands.try_recv().is_some() {}
        assert_eq!(calls.start_in(&mut rows, 1, 10), Ok(ReqId::new(1)));
        server.commands.close();
        assert_eq!(calls.start_in(&mut rows, 2, 20), Err(Refused::Closed));
        assert_eq!(calls.stamped, 1, "the refusals stamped nothing");
    }

    /// One row, pending with `req`.
    fn pending_row(req: u64) -> Rows<u32, u32, ()> {
        let req = ReqId::new(req);
        Rows {
            rows: vec![Some(Row {
                key: 1,
                second: None,
                started: req,
                remote: Remote::Pending {
                    req,
                    last: None,
                    error: None,
                },
                cancelled: ReqId::NONE,
                unsure: false,
            })]
            .into_boxed_slice(),
        }
    }

    /// An ack answering row 0's `req`.
    fn answer(req: u64, result: Result<u32, Failure<()>>) -> Ack<u32, ()> {
        Ack {
            req: ReqId::new(req),
            result: Some(result),
            ..Ack::default()
        }
    }

    /// A settle marks its row unsure exactly when the outcome is not known
    /// final: `Closed`, `Full` and `Offline` were never sent, and `App` is
    /// the handler's answer. The mark stays through a re-arm of the same
    /// key and the retry's `App` or `Closed`, so a timed-out create never
    /// reads "never sent" (F-609).
    #[test]
    fn a_settle_with_an_unknown_outcome_marks_the_row_unsure_for_good() {
        for (failure, unsure) in [
            (Failure::Closed, false),
            (Failure::Full, false),
            (Failure::Offline, false),
            (Failure::App(()), false),
            (Failure::Lost, true),
            (Failure::TimedOut, true),
            (Failure::Disconnected, true),
        ] {
            let mut rows = pending_row(1);
            let (applied, changed) = answer(1, Err(failure.clone())).apply_in(&mut rows);
            assert_eq!((applied, changed), (Applied::Settled(1), true));
            let row =
                |rows: &Rows<u32, u32, ()>| rows.row(1).map(|row| (row.is_unsure(), row.is_kept()));
            assert_eq!(row(&rows), Some((unsure, unsure)), "{failure:?}");
            for (req, retry) in [(2, Failure::App(())), (3, Failure::Closed)] {
                let place = rows.place(1).expect("its own row");
                rows.begin(&place, ReqId::new(req));
                let _ = answer(req, Err(retry)).apply_in(&mut rows);
                assert_eq!(row(&rows), Some((unsure, unsure)), "{failure:?}, retried");
            }
            assert!(rows.forget(1), "settled");
            assert_eq!(row(&rows), None, "forgotten");
        }
    }

    /// The last ack fails a pending row `Lost` and marks it unsure, and
    /// marks unsure a row still waiting for a cancelled request's answer
    /// (its answer was lost to a full inbox at the server's end), clearing
    /// its stamp; a settled row it leaves alone.
    #[test]
    fn the_last_ack_marks_pending_and_still_waiting_rows_unsure() {
        let row = |key: u32, remote, cancelled: u64| {
            Some(Row {
                key,
                second: None,
                started: ReqId::new(u64::from(key)),
                remote,
                cancelled: ReqId::new(cancelled),
                unsure: false,
            })
        };
        let pending = Remote::Pending {
            req: ReqId::new(1),
            last: None,
            error: None,
        };
        let mut rows: Rows<u32, u32, ()> = Rows {
            rows: vec![
                row(1, pending, 0),
                row(2, Remote::Idle, 2),
                row(
                    3,
                    Remote::Ready {
                        req: ReqId::new(3),
                        value: 7,
                    },
                    0,
                ),
            ]
            .into_boxed_slice(),
        };
        let mut gone = Ack {
            gone: true,
            ..Ack::default()
        };
        assert_eq!(gone.apply_in(&mut rows), (Applied::Gone(None), true));
        let state = |key| {
            let row = rows.row(key).expect("a row");
            (
                row.remote().error().cloned(),
                row.cancelled.get(),
                row.is_unsure(),
            )
        };
        assert_eq!(state(1), (Some(Failure::Lost), 0, true));
        assert_eq!(state(2), (None, 0, true));
        assert_eq!(state(3), (None, 0, false));
    }

    /// A row's stale answers in request order: an earlier cancelled
    /// request's answer leaves the stamp; the stamped request's clears it;
    /// an unknown outcome among them marks the row unsure; an answer past
    /// the stamp (no cancel of this row's) or on a row with no stamp changes
    /// nothing.
    #[test]
    fn a_late_answer_clears_its_own_stamp_and_an_unknown_one_marks_unsure() {
        let row = |cancelled: u64| Row {
            key: 1_u32,
            second: None,
            started: ReqId::new(9),
            remote: Remote::<u32, ()>::Idle,
            cancelled: ReqId::new(cancelled),
            unsure: false,
        };
        let state = |rows: &Rows<u32, u32, ()>| {
            let row = rows.rows[0].as_ref().expect("a row");
            (row.cancelled.get(), row.unsure)
        };
        let mut rows = Rows {
            rows: vec![Some(row(5))].into_boxed_slice(),
        };
        assert!(
            !rows.answered_late(0, ReqId::new(6), &Ok(1)),
            "past the stamp"
        );
        assert!(!rows.answered_late(1, ReqId::new(5), &Ok(1)), "no such row");
        assert!(
            !rows.answered_late(0, ReqId::new(3), &Ok(1)),
            "an earlier one, final"
        );
        assert_eq!(state(&rows), (5, false));
        assert!(rows.answered_late(0, ReqId::new(4), &Err(Failure::Lost)));
        assert_eq!(state(&rows), (5, true), "an earlier one, unknown: unsure");
        assert!(rows.answered_late(0, ReqId::new(5), &Ok(1)));
        assert_eq!(
            state(&rows),
            (0, true),
            "its own: the stamp clears, the mark stays"
        );
        assert!(
            !rows.answered_late(0, ReqId::new(5), &Err(Failure::Lost)),
            "no stamp"
        );
        let mut rows = Rows {
            rows: vec![Some(row(5))].into_boxed_slice(),
        };
        for (failure, unsure) in [
            (Failure::Closed, false),
            (Failure::App(()), false),
            (Failure::TimedOut, true),
            (Failure::Disconnected, true),
        ] {
            rows.rows[0] = Some(row(5));
            assert!(rows.answered_late(0, ReqId::new(5), &Err(failure.clone())));
            assert_eq!(state(&rows), (0, unsure), "{failure:?}");
        }
    }
}
