//! `Remote<T, E>`: one request's state, as plain data (k-design §2.4, R3,
//! ruling 1).
//!
//! A state keeps it in a `Local`, so a view reads it like any other cell
//! and a loading or error presenter needs no runtime. kui-tokio's `Call`
//! drives it from a task; an app on another runtime calls [`Remote::begin`]
//! and [`Remote::finish`] itself. This module has no runtime, no lock and
//! no clock.
//!
//! - **Requests are stamped.** Each start takes the next [`ReqId`], and
//!   only the reply to the pending one settles the remote: a reply to a
//!   request that was cancelled or superseded is stale, and ignored.
//! - **No flash on a refresh.** A start keeps the value it replaces as
//!   `last` (moved, never cloned), so a view can show it until the new one
//!   lands, and a failure keeps it too.
//! - **A reply comes back through a one-reply inbox.** [`Reply`] is the
//!   pooled reply an answering end pushes, and [`Newer`] the inbox's fold,
//!   which keeps the newer request's reply, so the inbox is never full and
//!   the answering end never waits on the UI. [`Reply::apply`] is the
//!   inbox's apply. kui-tokio's calls and the host's requests share them,
//!   so one `Remote` has one reply type (host-seam note, B0).

use std::fmt;

use crate::cells::Local;
use crate::inbox::Merge;
use crate::phase::Marks;

/// A request's stamp: the caller numbers its requests from 1, and 0 is no
/// request (a pooled reply's default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReqId(u64);

impl ReqId {
    /// No request.
    pub const NONE: Self = Self(0);

    /// The stamp numbered `n`.
    #[must_use]
    pub const fn new(n: u64) -> Self {
        Self(n)
    }

    /// Its number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why a request did not give a value. `#[non_exhaustive]`: a link adds
/// its reasons without a breaking change.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure<E> {
    /// The request's queue was full.
    Full,
    /// The request's queue was paused: the link is not live.
    Offline,
    /// The task's end has gone: the request was never sent.
    Closed,
    /// The task ended without answering (it panicked, or was cancelled).
    Lost,
    /// No answer within the request's timeout.
    TimedOut,
    /// Sent, then the link dropped: the outcome is unknown.
    Disconnected,
    /// The task answered with its own error.
    App(E),
}

impl<E: fmt::Display> fmt::Display for Failure<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full => "the request queue is full",
            Self::Offline => "offline",
            Self::Closed => "the service has stopped",
            Self::Lost => "the request was lost",
            Self::TimedOut => "the request timed out",
            Self::Disconnected => "the connection dropped; the outcome is unknown",
            Self::App(error) => return error.fmt(f),
        })
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for Failure<E> {}

/// One request's state. `Default` is `Idle`, for any `T` and `E`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Remote<T, E> {
    /// Nothing asked, or the last request cancelled with no value to keep.
    #[default]
    Idle,
    /// Request `req` is in flight; `last` is the value it will replace.
    Pending {
        /// The pending request.
        req: ReqId,
        /// The value before it, shown until the answer lands.
        last: Option<T>,
    },
    /// Settled with a value.
    Ready {
        /// The request it last settled: the one that gave `value`, or one
        /// cancelled since, which kept it.
        req: ReqId,
        /// The value.
        value: T,
    },
    /// Settled with a failure.
    Failed {
        /// The request that failed.
        req: ReqId,
        /// Why.
        error: Failure<E>,
        /// The value before it, still shown.
        last: Option<T>,
    },
}

impl<T, E> Remote<T, E> {
    /// Request `req` is now pending, superseding any other. The value shown
    /// so far moves into `last`; a previous failure drops here.
    pub fn begin(&mut self, req: ReqId) {
        let last = match std::mem::take(self) {
            Self::Idle => None,
            Self::Pending { last, .. } | Self::Failed { last, .. } => last,
            Self::Ready { value, .. } => Some(value),
        };
        *self = Self::Pending { req, last };
    }

    /// Settle `req` with `result` when it is the pending request, dropping
    /// the value it replaces; false, and nothing changed, when it is stale.
    pub fn finish(&mut self, req: ReqId, result: Result<T, Failure<E>>) -> bool {
        let mut slot = Some(result);
        self.finish_in(req, &mut slot)
    }

    /// [`Self::finish`], pooled: takes the result out of `slot` when `req`
    /// is pending, and leaves in `slot` what it displaces (the `last` a
    /// value replaces, as `Some(Ok(last))`), so the caller can drop it off
    /// its own thread. A stale `req`, or an empty `slot`, changes neither.
    pub fn finish_in(&mut self, req: ReqId, slot: &mut Option<Result<T, Failure<E>>>) -> bool {
        let Self::Pending { req: pending, last } = self else {
            return false;
        };
        if *pending != req {
            return false;
        }
        let Some(result) = slot.take() else {
            return false;
        };
        let last = last.take();
        *self = match result {
            Ok(value) => {
                *slot = last.map(Ok);
                Self::Ready { req, value }
            }
            Err(error) => Self::Failed { req, error, last },
        };
        true
    }

    /// Drop the pending request: back to `Ready` with `last` when it held
    /// one, else `Idle`. Its answer, if one comes, is then stale. Returns
    /// the request it dropped, or `None` (and nothing changed) when none
    /// was pending.
    pub fn cancel(&mut self) -> Option<ReqId> {
        let Self::Pending { req, last } = self else {
            return None;
        };
        let req = *req;
        *self = match last.take() {
            Some(value) => Self::Ready { req, value },
            None => Self::Idle,
        };
        Some(req)
    }

    /// The value to show: the settled one, or the one kept through a
    /// refresh or a failure.
    #[must_use]
    pub const fn value(&self) -> Option<&T> {
        match self {
            Self::Ready { value, .. } => Some(value),
            Self::Pending { last, .. } | Self::Failed { last, .. } => last.as_ref(),
            Self::Idle => None,
        }
    }

    /// The failure, once one settled it.
    #[must_use]
    pub const fn error(&self) -> Option<&Failure<E>> {
        match self {
            Self::Failed { error, .. } => Some(error),
            _ => None,
        }
    }

    /// The pending request, if one is in flight.
    #[must_use]
    pub const fn pending(&self) -> Option<ReqId> {
        match self {
            Self::Pending { req, .. } => Some(*req),
            _ => None,
        }
    }

    /// Whether a request is in flight.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending { .. })
    }
}

/// A reply in a one-reply inbox: the request it answers, and its result,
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
    /// displaced (the inbox's next push frees it on the answering thread).
    /// A stale reply (cancelled, superseded) changes and marks nothing.
    /// Returns whether it settled the remote. Own the reply inbox with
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

/// The one-reply inbox's fold: keep the newer request's reply. Every push
/// folds, so the inbox is never full. Make the inbox with
/// `Inbox::new(changes, 1, Newer)`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Newer;

impl<T, E> Merge<Reply<T, E>> for Newer {
    const FOLDS: bool = true;

    fn fold(self, tail: &mut Reply<T, E>, new: &mut Reply<T, E>) -> bool {
        // Strictly newer: a `Lost` for a request already answered (an
        // answering end that drops after a panic in the answer's fill)
        // never replaces the answer.
        if new.req > tail.req {
            std::mem::swap(tail, new);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Remote<String, &'static str>;

    #[test]
    fn a_refresh_keeps_the_last_value_and_a_stale_answer_changes_nothing() {
        let mut remote = R::default();
        remote.begin(ReqId::new(1));
        assert!(remote.finish(ReqId::new(1), Ok("a".into())));
        remote.begin(ReqId::new(2));
        assert_eq!(remote.value().map(String::as_str), Some("a"));
        assert!(!remote.finish(ReqId::new(1), Ok("stale".into())));
        assert_eq!(remote.pending(), Some(ReqId::new(2)));
        let mut slot = Some(Ok("b".into()));
        assert!(remote.finish_in(ReqId::new(2), &mut slot));
        assert_eq!(
            slot,
            Some(Ok("a".into())),
            "the displaced value stays in the slot"
        );
        assert_eq!(
            remote,
            R::Ready {
                req: ReqId::new(2),
                value: "b".into()
            }
        );
    }

    #[test]
    fn a_failure_keeps_the_last_value_and_a_cancel_restores_it() {
        let mut remote = R::Ready {
            req: ReqId::new(1),
            value: "a".into(),
        };
        remote.begin(ReqId::new(2));
        assert!(remote.finish(ReqId::new(2), Err(Failure::App("denied"))));
        assert_eq!(remote.error(), Some(&Failure::App("denied")));
        assert_eq!(remote.value().map(String::as_str), Some("a"));
        remote.begin(ReqId::new(3));
        assert_eq!(remote.cancel(), Some(ReqId::new(3)));
        assert_eq!(
            remote,
            R::Ready {
                req: ReqId::new(3),
                value: "a".into()
            }
        );
        assert_eq!(remote.cancel(), None, "nothing pending");
        let mut idle = R::Idle;
        idle.begin(ReqId::new(4));
        assert_eq!(idle.cancel(), Some(ReqId::new(4)));
        assert_eq!(idle, R::Idle);
    }

    fn reply(n: u64, result: Result<String, Failure<&'static str>>) -> Reply<String, &'static str> {
        Reply {
            req: ReqId::new(n),
            result: Some(result),
        }
    }

    /// The fold keeps the strictly newer reply: an older one, or a second
    /// answer to the same request (a `Lost` after its value), folds away.
    #[test]
    fn the_fold_keeps_only_a_strictly_newer_reply() {
        let mut tail = reply(2, Ok("two".into()));
        for (n, result) in [(1, Ok("one".into())), (2, Err(Failure::Lost))] {
            let mut new = reply(n, result);
            assert!(Newer.fold(&mut tail, &mut new), "every push folds");
            assert_eq!(tail.req, ReqId::new(2));
            assert_eq!(tail.result, Some(Ok("two".into())), "the answer stays");
        }
        let mut new = reply(3, Ok("three".into()));
        assert!(Newer.fold(&mut tail, &mut new));
        assert_eq!(tail.req, ReqId::new(3));
        assert_eq!(tail.result, Some(Ok("three".into())));
        assert_eq!(
            new.req,
            ReqId::new(2),
            "the older reply goes back to the pusher"
        );
    }

    /// Applying the pending request's reply settles the remote, marks it
    /// once, and leaves the displaced value in the reply; a stale reply
    /// changes and marks nothing.
    #[test]
    fn an_apply_settles_only_the_pending_request_and_marks_only_then() {
        let mut remote = Local::tracked(
            R::Ready {
                req: ReqId::new(1),
                value: "old".into(),
            },
            7,
        );
        let mut marks = Marks::new();
        remote.edit(&mut marks, |r| r.begin(ReqId::new(2)));
        // A new run, so a second mark of the same local is not folded.
        let marked = marks.begin();
        let mut stale = reply(1, Ok("late".into()));
        assert!(!stale.apply(&mut remote, &mut marks));
        assert_eq!(marks.srcs().len(), marked, "a stale reply marks nothing");
        assert_eq!(
            stale.result,
            Some(Ok("late".into())),
            "and keeps its result"
        );
        let mut fresh = reply(2, Ok("new".into()));
        assert!(fresh.apply(&mut remote, &mut marks));
        assert_eq!(
            marks.srcs()[marked..],
            [7],
            "the apply marks the remote once"
        );
        assert_eq!(fresh.result, Some(Ok("old".into())), "the displaced value");
        assert_eq!(
            remote.current(),
            &R::Ready {
                req: ReqId::new(2),
                value: "new".into()
            }
        );
    }
}
