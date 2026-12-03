//! Calls by key: a fixed table of [`Remote`]s the UI starts by key and one
//! task answers, several at once (MT-5; the order path of an app such as a
//! live dashboard, where each press is one key and one visible pending row).
//!
//! [`calls`] makes four ends: the UI's [`Calls`], the [`Rows`] a state keeps
//! in a `Local` for its views, the [`Ack`] inbox the state owns, and the
//! task's [`CallsServer`].
//!
//! - **One row a key, its own pending state.** [`Calls::try_start`] refuses
//!   a key whose row is pending ([`Refused::Busy`]). Each row has its own
//!   [`Remote`] and the server runs each row's call as its own future, so a
//!   slow call never holds back another key's.
//! - **A fixed table.** The rows are made once. A start takes its key's row
//!   (a re-arm keeps the value shown, as [`Remote::begin`] does), else an
//!   unused row, else the settled row started longest ago (that row's
//!   value drops on the UI thread). With every row pending it refuses
//!   ([`Refused::Full`]), as it does when the queue is full.
//! - **A second key.** A row can learn a second key after its start
//!   ([`Rows::learn`]), and [`Rows::get`] finds it by either. An order's
//!   press knows its idempotency key, its stream knows only the id the
//!   server gives it, and a stream event can arrive before the answer that
//!   names that id: the app holds such an event and adopts it once the
//!   answer lands and the row has learnt the id.
//! - **One queue in, one inbox out.** Starts and cancels go through one
//!   [`crate::outbox::queue`], in order, so one key's starts and cancels
//!   reach the server in the order the UI made them. On the UI thread the
//!   server's wake is held off the frame (F-497), or made at once by a
//!   [`Calls::direct_wake`] handle. Answers come back through one inbox,
//!   applied by [`Ack::apply`].
//! - **A cancel** ([`Calls::cancel`]) drops the row's pending request: the
//!   server drops that call's future on its worker, and the row goes back
//!   to the value it showed. The call's effect may still have happened.
//! - **No call hangs.** The server's drop (its scope's hard cancel, a panic
//!   in a handler, the runtime's shutdown) closes the queue, so a later
//!   start fails [`Failure::Closed`], and sends one last ack that fails
//!   every row still pending with [`Failure::Lost`]. That ack folds into
//!   the newest waiting ack, so the drop never finds the inbox full.
//!
//! **Secrets.** A body moves into its call's future on the worker, and
//! drops there with it; no copy stays in the queue. A refused start's body
//! drops in the start, on the UI thread, and a start the server never read
//! drops in the server's drop. Zeroizing a body is the app's.
//!
//! **One window.** The calls are bound to one window's [`Changes`] and its
//! ack inbox.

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

    /// Its request's state.
    pub const fn remote(&self) -> &Remote<T, E> {
        &self.remote
    }
}

/// The table of rows, made once by [`calls`]: keep it in a `Local` beside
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

    /// Let the row whose key is `key` also be found by `second`, from now
    /// on (a row learns one second key). Refused (false) when no row has
    /// `key`, the row already learnt another, or another row has `second`.
    /// Edit through the `Local` and mark when it learnt: `s.rows.edit_if(
    /// marks, |rows| { let learnt = rows.learn(key, id); (learnt, learnt) })`.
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
    /// row was cleared.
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
    /// unused one, else the settled one started longest ago.
    fn place(&self, key: K) -> Result<usize, Refused> {
        if let Some(at) = self.find(key) {
            let pending = self.rows[at]
                .as_ref()
                .is_some_and(|row| row.remote.is_pending());
            return if pending { Err(Refused::Busy) } else { Ok(at) };
        }
        if let Some(at) = self.rows.iter().position(Option::is_none) {
            return Ok(at);
        }
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(at, row)| row.as_ref().map(|row| (at, row)))
            .filter(|(_, row)| !row.remote.is_pending())
            .min_by_key(|(_, row)| row.started)
            .map(|(at, _)| at)
            .ok_or(Refused::Full)
    }

    /// Row `at` is pending with `req` for `key`; `sent` false fails it
    /// `Closed` at once.
    fn begin(&mut self, at: usize, key: K, req: ReqId, sent: bool) {
        let slot = &mut self.rows[at];
        match slot {
            Some(row) if row.key == key || row.second == Some(key) => {
                row.started = req;
                row.remote.begin(req);
            }
            _ => {
                *slot = Some(Row {
                    key,
                    second: None,
                    started: req,
                    remote: Remote::Pending { req, last: None },
                });
            }
        }
        if !sent && let Some(row) = slot {
            row.remote.finish(req, Err(Failure::Closed));
        }
    }

    /// The row of `key` and its pending request.
    fn pending_of(&self, key: K) -> Option<(usize, ReqId)> {
        let at = self.find(key)?;
        let req = self.rows[at].as_ref()?.remote.pending()?;
        Some((at, req))
    }
}

/// What an [`Ack`] did to the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied<K> {
    /// It answered a request no row waits for now (cancelled, or its row
    /// taken by another start): nothing changed.
    Stale,
    /// It settled the row started with this key.
    Settled(K),
    /// The server has gone: every row still pending is failed
    /// [`Failure::Lost`], after the row this ack settled, if any. A later
    /// start fails `Closed`.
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
}

impl<T, E> Default for Ack<T, E> {
    fn default() -> Self {
        Self {
            row: 0,
            req: ReqId::NONE,
            result: None,
            gone: false,
        }
    }
}

impl<T, E> Ack<T, E> {
    /// The ack inbox's apply: settle the row this answers when it is still
    /// pending with this request, marking the rows, and on the server's
    /// last ack fail every pending row `Lost`. A stale ack marks nothing.
    /// Own the inbox with `lease.own_inbox(acks, st, |s, marks, ack| {
    /// ack.apply(&mut s.rows, marks); })`.
    pub fn apply<K: Copy>(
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
                (false, None) => Applied::Stale,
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
/// A start costs a scan of the rows for its key (two key compares a row),
/// the queue's send (no lock; one read-modify-write of the server's waker
/// word, whose wake the UI thread's deferral holds off the frame), and one
/// edit of the rows. No allocation for a plain-data body; a body that
/// holds heap buffers allocates them each start, since the server moves it
/// out. A start that takes another key's settled row drops that row's
/// value here, and a start after a failure frees the failure
/// ([`Remote::begin`]).
pub struct Calls<K, Req, T, E> {
    queue: Queue<Command<K, Req>>,
    stamped: u64,
    _reply: PhantomData<fn() -> (T, E)>,
}

/// A table of `rows` calls: its four ends.
///
/// The UI's [`Calls`], the [`Rows`] the state keeps in a `Local`, the ack
/// inbox (owned by the state, `Lease::own_inbox`, applied with
/// [`Ack::apply`]), and the [`CallsServer`] a task serves with. The queue
/// holds a start and a cancel for every row; the inbox, an answer for every
/// row.
///
/// # Panics
///
/// If `rows` is 0 or past `u32::MAX`.
#[expect(clippy::type_complexity, reason = "a table's ends, each named above")]
pub fn calls<K, Req, T, E>(
    changes: &Changes,
    rows: usize,
) -> (
    Calls<K, Req, T, E>,
    Rows<K, T, E>,
    Inbox<Ack<T, E>>,
    CallsServer<K, Req, T, E>,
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
    let server = CallsServer {
        commands,
        acks: Sender::new(acks),
        rows,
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

    /// Start `body` for `key`: its row is pending from this frame.
    ///
    /// # Errors
    ///
    /// [`Refused::Busy`] while `key`'s row is pending, and
    /// [`Refused::Full`] when every row is pending or the queue is full:
    /// nothing changed, and the body drops here. [`Refused::Closed`] once
    /// the server has gone, with `key`'s row failed [`Failure::Closed`].
    pub fn try_start(
        &mut self,
        rows: &mut Local<Rows<K, T, E>>,
        marks: &mut Marks,
        key: K,
        body: Req,
    ) -> Result<ReqId, Refused> {
        let at = rows.edit_if(marks, |rows| (rows.place(key), false))?;
        self.stamped += 1;
        let req = ReqId::new(self.stamped);
        let sent = match self.queue.try_send(Command {
            row: at as u32,
            req,
            key,
            body: Some(body),
        }) {
            Ok(()) => true,
            Err(Rejected::Closed(_)) => false,
            Err(_) => return Err(Refused::Full),
        };
        rows.edit(marks, |rows| rows.begin(at, key, req, sent));
        if sent { Ok(req) } else { Err(Refused::Closed) }
    }

    /// Drop the pending request of the row whose key or second key is
    /// `key`: the server drops its call, and the row goes back to the value
    /// it showed (`Ready`), or `Idle`. Its effect may still have happened.
    /// False, and nothing changed, when no such row is pending or the queue
    /// is full (try again next frame).
    pub fn cancel(&mut self, rows: &mut Local<Rows<K, T, E>>, marks: &mut Marks, key: K) -> bool {
        let Some((at, req)) = rows.edit_if(marks, |rows| (rows.pending_of(key), false)) else {
            return false;
        };
        match self.queue.try_send(Command {
            row: at as u32,
            req,
            key,
            body: None,
        }) {
            // Closed: the server has gone, and its call with it.
            Ok(()) | Err(Rejected::Closed(_)) => {}
            Err(_) => return false,
        }
        rows.edit(marks, |rows| {
            if let Some(row) = &mut rows.rows[at] {
                row.remote.cancel();
            }
        });
        true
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
pub struct CallsServer<K, Req, T: Send, E: Send> {
    commands: QueueRx<Command<K, Req>>,
    acks: Sender<Ack<T, E>, GoneFolds>,
    rows: usize,
}

/// A row's call on the worker: its request, deadline and answer. The
/// row's future is kept apart, pinned.
struct Slot<T, E> {
    /// The request it runs or answers; `NONE` when free.
    req: ReqId,
    deadline: Option<Instant>,
    done: Option<Result<T, Failure<E>>>,
}

/// Row `at`'s future in the pinned table.
fn work<Fut>(works: Pin<&mut [Option<Fut>]>, at: usize) -> Pin<&mut Option<Fut>> {
    // SAFETY: the table is a boxed slice made once and pinned: it is never
    // reallocated or reordered, and an element is only replaced through
    // `Pin::set`, which drops the old future in place.
    unsafe { works.map_unchecked_mut(|works| &mut works[at]) }
}

impl<K, Req, T, E> CallsServer<K, Req, T, E>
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
    /// Returns once `cancel` fires, or once the [`Calls`] has dropped and
    /// every call in flight has answered; then the server's drop fails the
    /// rows left with [`Failure::Lost`].
    pub async fn serve<F, Fut>(mut self, cancel: Cancel, opts: Serve, mut handler: F)
    where
        F: FnMut(K, Req) -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        crate::off_frame_path();
        let mut works: Pin<Box<[Option<Fut>]>> =
            Box::into_pin((0..self.rows).map(|_| None).collect());
        let mut slots: Box<[Slot<T, E>]> = (0..self.rows)
            .map(|_| Slot {
                req: ReqId::NONE,
                deadline: None,
                done: None,
            })
            .collect();
        let mut stopped = pin!(cancel.cancelled());
        // Made only with a timeout: a server without one needs no time
        // driver.
        let mut timer = pin!(
            opts.timeout
                .map(|_| tokio::time::sleep(std::time::Duration::MAX))
        );
        let mut armed = None;
        poll_fn(|cx| {
            crate::off_frame_path();
            if stopped.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            let open = self.take(cx, works.as_mut(), &mut slots, &mut handler, opts);
            for (at, slot) in slots.iter_mut().enumerate() {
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
                expire(cx, timer, &mut armed, works.as_mut(), &mut slots);
            }
            let flushed = self.flush(cx, &mut slots);
            if !open && flushed && slots.iter().all(|slot| slot.req == ReqId::NONE) {
                return Poll::Ready(());
            }
            Poll::Pending
        })
        .await;
        // The calls in flight drop here, on this worker, before the
        // server's drop fails their rows.
    }

    /// Take the waiting commands, at most a queue's worth a poll (then
    /// come back); false once the [`Calls`] has dropped.
    fn take<F, Fut>(
        &mut self,
        cx: &mut Context<'_>,
        mut works: Pin<&mut [Option<Fut>]>,
        slots: &mut [Slot<T, E>],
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
            let Some(slot) = slots.get_mut(at) else {
                continue;
            };
            match command.body {
                Some(body) => {
                    // A row starts again only once its last call answered
                    // or was cancelled; were one left, the UI no longer
                    // waits for it, and the new call replaces it.
                    work(works.as_mut(), at).set(Some(handler(command.key, body)));
                    slot.req = command.req;
                    slot.deadline = opts.timeout.map(|timeout| Instant::now() + timeout);
                    slot.done = None;
                }
                None if slot.req == command.req => {
                    work(works.as_mut(), at).set(None);
                    slot.req = ReqId::NONE;
                    slot.deadline = None;
                    slot.done = None;
                }
                // Answered already, or replaced: nothing to drop.
                None => {}
            }
        }
        cx.waker().wake_by_ref();
        true
    }

    /// Push the answers: the one a full inbox refused first, then each
    /// row's in turn. A slot is free once its answer is in an ack (the
    /// sender keeps a refused one for its retry). True when nothing is left
    /// to push; false while the inbox is full (the next drain wakes this).
    fn flush(&mut self, cx: &mut Context<'_>, slots: &mut [Slot<T, E>]) -> bool {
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
            let Some(at) = slots.iter().position(|slot| slot.done.is_some()) else {
                return true;
            };
            let slot = &mut slots[at];
            let (req, result) = (slot.req, slot.done.take());
            slot.req = ReqId::NONE;
            // A refusal keeps the ack as the sender's spare: the retry above
            // pushes it.
            let _ = self.acks.try_send_with(|ack| {
                ack.row = at as u32;
                ack.req = req;
                ack.result = result;
                ack.gone = false;
            });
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
                work(works.as_mut(), at).set(None);
                slot.deadline = None;
                slot.done = Some(Err(Failure::TimedOut));
            }
        }
    }
}

impl<K, Req, T: Send, E: Send> Drop for CallsServer<K, Req, T, E> {
    /// Close the queue (a later start fails `Closed`; the bodies of starts
    /// never read drop here), then push the last ack, which fails every
    /// pending row `Lost`. An answer a full inbox refused is tried once
    /// more first.
    fn drop(&mut self) {
        self.commands.close();
        while self.commands.try_recv().is_some() {}
        let _ = self.acks.retry();
        let _ = self.acks.try_send(Ack {
            gone: true,
            ..Ack::default()
        });
    }
}

impl<K, Req, T: Send, E: Send> fmt::Debug for CallsServer<K, Req, T, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallsServer")
            .field("rows", &self.rows)
            .finish_non_exhaustive()
    }
}
