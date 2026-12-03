//! Calls by key: a fixed table of [`Remote`]s, several pending at once
//! (MT-5).
//!
//! The UI starts each by key and one task answers them all: the order path
//! of an app such as a live dashboard, where each press is one key and one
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
//!   Another key's start never takes a row whose outcome is unknown
//!   ([`Failure::Lost`], [`Failure::TimedOut`], [`Failure::Disconnected`])
//!   or that learnt a second key ([`Row::is_kept`]): the app frees such a
//!   row with [`Rows::forget`] once it has reconciled it. With no row to
//!   take the start is refused ([`Refused::Full`]). Calls that must never
//!   wait for a row (an order's cancel while its creates are held, say)
//!   take a table of their own.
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
//!   applied by [`Ack::apply`]: one answer a start (a handler that reports
//!   progress pushes it into an inbox of the app's own).
//! - **A cancel** ([`Calls::cancel`]) drops the row's pending request: the
//!   server drops that call's future on its worker, and the row goes back
//!   to the value it showed. The call's effect may still have happened. An
//!   answer that comes anyway (the call had answered before the server took
//!   the cancel) settles nothing, and stays readable: [`Ack::apply`]
//!   returns [`Applied::Stale`] with its request, and [`Ack::late`] reads
//!   it, so an order cancelled too late still names its id. Until that
//!   answer comes the cancelled row is settled, so another key's start may
//!   take it ([`Rows::evicts`] names it beforehand).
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
//!   never took `Closed` while the inbox still takes them, and sends one
//!   last ack that fails every row still pending with [`Failure::Lost`].
//!   That ack folds into the newest waiting ack, so the drop never finds
//!   the inbox full.
//! - **`Closed` means never run.** A row fails [`Failure::Closed`] only for
//!   a start its handler never got; any doubt (a server that ended with
//!   the call taken, or a slot that broke the table's own rule) answers
//!   [`Failure::Lost`].
//! - **No answer drops while the inbox can take it.** An answer the inbox
//!   refuses waits on the worker; one whose request is cancelled meanwhile
//!   waits too, in order, and is pushed stale. Only the server's drop
//!   loses answers: those still waiting when the inbox refuses its last
//!   pushes.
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
}

impl<K, T, E> Row<K, T, E> {
    /// Whether the table keeps it from another key's start until the app
    /// forgets it ([`Rows::forget`]): it learnt a second key (the server
    /// named it), or its last request failed with an outcome not known to
    /// be final (`Lost`, `TimedOut`, `Disconnected`, or any failure other
    /// than `Closed`, `Full`, `Offline` and the handler's own `App` error).
    /// A pending row is never taken either; whether it is kept shows once
    /// it settles.
    pub fn is_kept(&self) -> bool {
        self.second.is_some()
            || !matches!(
                self.remote.error(),
                None | Some(Failure::Closed | Failure::Full | Failure::Offline | Failure::App(_))
            )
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

    /// Clear the row whose key or second key is `key`, unless it is
    /// pending (cancel it first). Its value drops here. Returns whether a
    /// row was cleared. The only way to free a row another key's start may
    /// not take (its outcome unknown, or a second key learnt), once the app
    /// has reconciled it.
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
                    remote: Remote::Pending { req, last: None },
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

/// What an [`Ack`] did to the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied<K> {
    /// It answered request `req`, which no row waits for now (cancelled
    /// after its call answered, or its row since taken by another start):
    /// no row changed. Its answer is [`Ack::late`]'s.
    Stale {
        /// The request it answered, as its start returned it.
        req: ReqId,
    },
    /// It settled the row started with this key.
    Settled(K),
    /// The server has gone: every row still pending is failed
    /// [`Failure::Lost`], after the row this ack settled, if any (with
    /// `None`, an answer it carried for a request no row waits for is
    /// [`Ack::late`]'s). A later start is refused `Closed`.
    Gone(Option<K>),
}

/// An answer in the ack inbox. Pooled: the inbox keeps it for the next, and
/// the value an apply displaces stays in it until the server's next answer
/// frees it, on the worker.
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
    /// last ack fail every pending row `Lost`. A stale ack marks nothing,
    /// and keeps its answer for [`Self::late`]. Apply an ack once (the
    /// inbox does). Own the inbox with `lease.own_inbox(acks, st, |s, marks,
    /// ack| { if let Applied::Stale { .. } | Applied::Gone(None) =
    /// ack.apply(&mut s.rows, marks) && let Some((req, answer)) = ack.late()
    /// { /* learn the id it names */ } })`: a desk that ignores the result
    /// drops late answers, an order's 201 among them.
    #[must_use = "a stale apply may carry a late answer (`Ack::late`), such as the 201 of an order cancelled after it went out"]
    pub fn apply<K: Copy>(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
    ) -> Applied<K> {
        let applied = self.settle(rows, marks);
        self.late =
            matches!(applied, Applied::Stale { .. } | Applied::Gone(None)) && self.result.is_some();
        applied
    }

    /// The answer of a request no row waits for, once [`Self::apply`] has
    /// found it so ([`Applied::Stale`], or [`Applied::Gone`] with `None` when
    /// the server's last ack folded into it): its request and its result.
    /// `None` otherwise, and after [`Self::take_late`].
    ///
    /// A request cancelled after its call answered gets here: an order
    /// desk reads the id a late 201 names, learns it on the order's row
    /// ([`Rows::learn`], by the key it started that request with, from its
    /// own record of what [`Calls::try_start`] or [`Calls::cancel`]
    /// returned), and matches the order's stream events to it. Read in
    /// place, the answer drops with the next answer's fill, on the worker.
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

    fn settle<K: Copy>(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
    ) -> Applied<K> {
        let (at, req, gone) = (self.row as usize, self.req, self.gone);
        let result = &mut self.result;
        rows.edit_if(marks, |rows| {
            let mut settled = None;
            if let Some(Some(row)) = rows.rows.get_mut(at)
                && row.remote.finish_in(req, result)
            {
                settled = Some(row.key);
            }
            let mut lost = false;
            if gone {
                for row in rows.rows.iter_mut().flatten() {
                    if let Some(pending) = row.remote.pending() {
                        row.remote.finish(pending, Err(Failure::Lost));
                        lost = true;
                    }
                }
            }
            let applied = match (gone, settled) {
                (true, settled) => Applied::Gone(settled),
                (false, Some(key)) => Applied::Settled(key),
                (false, None) => Applied::Stale { req },
            };
            (applied, settled.is_some() || lost)
        })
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
/// drops that row's value here, and a start after a failure frees the
/// failure ([`Remote::begin`]).
pub struct Calls<K, Req, T, E> {
    queue: Queue<Command<K, Req>>,
    stamped: u64,
    _reply: PhantomData<fn() -> (T, E)>,
}

/// A table of `rows` calls: its four ends.
///
/// The UI's [`Calls`], the [`Rows`] the state keeps in a `Local`, the ack
/// inbox (owned by the state, `Lease::own_inbox`, applied with
/// [`Ack::apply`]), and the [`Server`] a task serves with. The queue holds
/// at least a start and a cancel for every row; the inbox, an answer for
/// every row.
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
    assert!(
        rows > 0 && u32::try_from(rows).is_ok(),
        "a table of {rows} rows"
    );
    let (queue, commands) = outbox::queue(rows * 2);
    let (inbox, acks) = Inbox::new(changes, rows, GoneFolds);
    let calls = Calls {
        queue,
        stamped: 0,
        _reply: PhantomData,
    };
    let table = Rows {
        rows: (0..rows).map(|_| None).collect(),
    };
    let server = Server {
        commands,
        acks: Sender::new(acks),
        slots: (0..rows)
            .map(|_| Slot {
                req: ReqId::NONE,
                deadline: None,
                done: None,
            })
            .collect(),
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

    /// Start `body` for `key`: its row is pending from this frame. The
    /// handler gets the row's first key, whichever key found the row.
    ///
    /// # Errors
    ///
    /// Nothing changed, rows included, and the body drops here, never sent:
    /// - [`Refused::Busy`] while `key`'s row is pending;
    /// - [`Refused::Full`] while no row may be taken (each pending, or kept
    ///   for its unknown outcome or its second key: see [`Row::is_kept`] and
    ///   [`Rows::forget`]);
    /// - [`Refused::Backlog`] while the queue is full (the server has not
    ///   taken the last commands yet: try again in a later frame);
    /// - [`Refused::Closed`] once the server has closed its queue: from its
    ///   scope's soft cancel on (while the calls in flight may still
    ///   answer), and after its end, also when no row is free. `key`'s row
    ///   keeps what it showed: an earlier request's `Lost` or `TimedOut`
    ///   stays, so the row never reads "never sent" for a request that may
    ///   have gone out.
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
        let place = match rows.edit_if(marks, |rows| (rows.place(key), false)) {
            Ok(place) => place,
            // A table full of rows its dead server failed `Lost` (kept) says
            // the service has stopped, not "forget a row".
            Err(Refused::Full) if self.queue.is_closed() => return Err(Refused::Closed),
            Err(refused) => return Err(refused),
        };
        self.stamped += 1;
        let req = ReqId::new(self.stamped);
        match self.queue.try_send(Command {
            row: place.at as u32,
            req,
            key: place.key,
            body: Some(body),
        }) {
            Ok(()) => {
                rows.edit(marks, |rows| {
                    rows.begin(&place, req);
                });
                Ok(req)
            }
            Err(Rejected::Closed(_)) => Err(Refused::Closed),
            Err(_) => Err(Refused::Backlog),
        }
    }

    /// Drop the pending request of the row whose key or second key is
    /// `key`: the server drops its call, and the row goes back to the value
    /// it showed (`Ready`), or `Idle`. Its effect may still have happened:
    /// an answer that comes anyway is [`Ack::late`]'s. Until it comes the
    /// row is settled, so another key's start may take it: a desk that must
    /// learn a late order id on that row checks [`Rows::evicts`] before
    /// starting a new key. Returns the request dropped, or `None` (nothing
    /// changed) when no such row is pending.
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
        let Some((at, first, req)) = rows.edit_if(marks, |rows| (rows.pending_of(key), false))
        else {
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
        rows.edit(marks, |rows| {
            if let Some(row) = &mut rows.rows[at] {
                row.remote.cancel();
            }
        });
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
    acks: Sender<Ack<T, E>, GoneFolds>,
    /// Each row's call: kept here, so the drop pushes the answers in hand.
    slots: Box<[Slot<T, E>]>,
    /// Answers no slot holds, pushed in order before any slot's: a
    /// cancelled request's answer that was waiting for a full inbox (stale,
    /// for [`Ack::late`]), and the `Lost` of a start the server refused to
    /// run. Empty, and unallocated, unless a full inbox meets a cancel or
    /// the table's rule breaks; it grows on the worker only, and keeps its
    /// largest capacity for the server's life.
    ///
    /// Not capped (a cap would drop a 201): it holds one entry for each
    /// answer cancelled while the inbox refused it, so between two drains
    /// of the ack inbox at most one a start and cancel the UI made, and
    /// none while the inbox takes answers; the guard's `Lost`s come before
    /// a close, so at most a queue's worth follow the first. A pending
    /// row's answer waits behind every owed one, the inbox taking `rows`
    /// acks a frame.
    owed: VecDeque<Owed<T, E>>,
}

/// An answer owed outside the slots: its row, request and result.
type Owed<T, E> = (u32, ReqId, Result<T, Failure<E>>);

/// A row's call on the worker: its request, deadline and answer. The
/// row's future is kept apart, pinned.
struct Slot<T, E> {
    /// The request it runs or answers; `NONE` when free.
    req: ReqId,
    deadline: Option<Instant>,
    done: Option<Result<T, Failure<E>>>,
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

/// A cancel of `req` for row `at`: drop its call, unless its answer has
/// been pushed already or another start replaced it. An answer still
/// waiting for the inbox moves to `owed`.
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
        work(works, at).set(None);
        slot.free(at, owed);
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
                self.commands.close();
            }
            // Closed by the cancel, or by a take that found the rule broken.
            let open = if closing || self.commands.is_closed() {
                self.drain(works.as_mut());
                false
            } else {
                self.take(cx, works.as_mut(), &mut handler, opts)
            };
            for (at, slot) in self.slots.iter_mut().enumerate() {
                let mut running = work(works.as_mut(), at);
                let Some(future) = running.as_mut().as_pin_mut() else {
                    continue;
                };
                if let Poll::Ready(result) = future.poll(cx) {
                    running.set(None);
                    slot.deadline = None;
                    slot.done = Some(result.map_err(Failure::App));
                }
            }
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
            work(works.as_mut(), at).set(Some(handler(command.key, body)));
            slot.req = command.req;
            slot.deadline = opts.timeout.map(|timeout| Instant::now() + timeout);
            slot.done = None;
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
    fn flush(&mut self, cx: &mut Context<'_>) -> bool {
        loop {
            match self.acks.retry() {
                // Closed: nobody waits; the answers drop.
                Ok(()) | Err(TryPushError::Closed(())) => {}
                Err(TryPushError::Full(())) => match self.acks.poll_ready(cx) {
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

    fn send(
        &mut self,
        row: u32,
        req: ReqId,
        result: Result<T, Failure<E>>,
    ) -> Result<(), TryPushError<()>> {
        self.acks.try_send_with(|ack| {
            ack.row = row;
            ack.req = req;
            ack.result = Some(result);
            ack.gone = false;
            ack.late = false;
        })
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
                work(works.as_mut(), at).set(None);
                slot.deadline = None;
                slot.done = Some(Err(Failure::TimedOut));
            }
        }
    }
}

impl<K, Req, T: Send, E: Send> Drop for Server<K, Req, T, E> {
    /// Close the queue (a later start is refused `Closed`), push the
    /// answers in hand (an answer a full inbox refused first, then the owed
    /// ones, then each row's, until the inbox refuses one; those left
    /// drop), take the commands never taken (a cancel frees its row's
    /// slot, dropping an answer still held, which no push would reach; a
    /// start's body drops here, unrun, and while the inbox takes answers it
    /// is answered `Closed` through its row's free slot), then send the
    /// last ack, which fails every pending row `Lost`: a start answered
    /// nothing here among them.
    fn drop(&mut self) {
        self.commands.close();
        let mut taking = self.acks.retry().is_ok();
        while taking {
            match self.push() {
                Some(Ok(())) => {}
                Some(Err(_)) => taking = false,
                None => break,
            }
        }
        while let Some(command) = self.commands.try_recv() {
            let at = command.row as usize;
            let Some(slot) = self.slots.get_mut(at) else {
                continue;
            };
            if command.body.is_none() {
                // The call's future has dropped, or drops with the serve. An
                // answer still held here is one the inbox refused: nothing
                // pushes after this loop, so it drops, never queued.
                if slot.req == command.req {
                    slot.done = None;
                    slot.req = ReqId::NONE;
                }
                continue;
            }
            // While taking, nothing older is owed or held: the pushes above
            // emptied both, so this `Closed` is the row's next answer.
            if taking && slot.req == ReqId::NONE {
                slot.req = command.req;
                slot.done = Some(Err(Failure::Closed));
                taking = self.push_at(at) == Some(Ok(()));
            }
        }
        let _ = self.acks.try_send(Ack {
            gone: true,
            ..Ack::default()
        });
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
#[cfg(test)]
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
        // `Closed`, exactly (the positive control).
        let mut parts = busy(2);
        send(&mut parts, 0, 1, None);
        send(&mut parts, 0, 2, Some(20));
        let Parts {
            mut acks, server, ..
        } = parts;
        drop(server);
        assert_eq!(seen(&mut acks), [(0, 2, Some(Err(Failure::Closed)), true)]);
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
    /// second key, and those whose outcome is not known final. `Closed`,
    /// `Full` and `Offline` were never sent; `App` is the handler's answer.
    #[test]
    fn a_row_is_kept_for_a_second_key_or_an_outcome_not_known_final() {
        let req = ReqId::new(1);
        let failed = |error| Remote::Failed {
            req,
            error,
            last: None,
        };
        let cases: [(Remote<u32, ()>, bool); 9] = [
            (Remote::Idle, false),
            (Remote::Ready { req, value: 7 }, false),
            (failed(Failure::Closed), false),
            (failed(Failure::Full), false),
            (failed(Failure::Offline), false),
            (failed(Failure::App(())), false),
            (failed(Failure::Lost), true),
            (failed(Failure::TimedOut), true),
            (failed(Failure::Disconnected), true),
        ];
        for (remote, kept) in cases {
            for second in [None, Some(9_u32)] {
                let row = Row {
                    key: 1_u32,
                    second,
                    started: req,
                    remote: remote.clone(),
                };
                assert_eq!(
                    row.is_kept(),
                    kept || second.is_some(),
                    "{remote:?}, second {second:?}"
                );
                assert_eq!(row.takeable(), !row.is_kept(), "settled: {remote:?}");
            }
        }
        let pending = Row {
            key: 1_u32,
            second: None,
            started: req,
            remote: Remote::<u32, ()>::Pending { req, last: None },
        };
        assert!(!pending.takeable(), "a pending row is never taken");
    }
}
