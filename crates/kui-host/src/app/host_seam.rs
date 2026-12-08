//! The host seam's executors (host-seam note §3.2, §3.5).
//!
//! Where a window's requests to the OS run and answer. The data is
//! kui-types' (`kui_types::host`). B1a lands the seam headless: with
//! `testing`, the `FakeHost` that takes the place of both executors in
//! tests. The main-thread executor, the
//! host worker, `HostHandle` and `HostFuture` come with B1b.

#[cfg(any(test, feature = "testing"))]
pub use fake::{FakeHost, Seen};

#[cfg(any(test, feature = "testing"))]
mod fake {
    use std::ops::Deref;

    use kui_types::host::{Executor, HostError, HostJob, HostReply, HostRequest, Ticket};
    use parking_lot::{Mutex, MutexGuard};

    /// What the fake host saw, in arrival order ([`FakeHost::seen`]).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Seen {
        /// A request, held for the test.
        Request {
            /// Its ticket.
            ticket: Ticket,
            /// The executor it would run on.
            on: Executor,
        },
        /// A cancel of `ticket`: `held` when it found that job held, and
        /// took it out unanswered (as an executor's cancel removes a queued
        /// job); otherwise it did nothing.
        Cancel {
            /// The request it ends.
            ticket: Ticket,
            /// Whether that request was held.
            held: bool,
        },
    }

    /// The headless stand-in for both executors (host-seam note §3.5).
    ///
    /// It records every job a window hands it and holds each request for the
    /// test to answer ([`Self::answer`]), fail ([`Self::fail`]), drop
    /// ([`Self::drop_job`], which answers `Lost`) or take
    /// ([`Self::take`]). A cancel takes the job it names out unanswered.
    ///
    /// Each service's own fake (a recording opener, scripted panels, a
    /// memory keychain) joins it with that service's PR.
    #[derive(Debug, Default)]
    pub struct FakeHost {
        inner: Mutex<Inner>,
    }

    #[derive(Debug, Default)]
    struct Inner {
        held: Vec<HostJob>,
        seen: Vec<Seen>,
    }

    impl FakeHost {
        /// A fake host holding nothing.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Take `jobs` as the executors would, in order: each cancel takes
        /// the job it names out of the held ones, its sink dropped
        /// unanswered; every other job is held.
        pub fn receive(&self, jobs: impl IntoIterator<Item = HostJob>) {
            let mut cancelled = Vec::new();
            {
                let mut inner = self.inner.lock();
                for job in jobs {
                    if let HostRequest::Cancel { ticket, .. } = job.request {
                        let at = inner.held.iter().position(|held| held.ticket == ticket);
                        if let Some(at) = at {
                            let mut held = inner.held.remove(at);
                            held.forget();
                            cancelled.push(held);
                        }
                        inner.seen.push(Seen::Cancel {
                            ticket,
                            held: at.is_some(),
                        });
                        cancelled.push(job);
                    } else {
                        inner.seen.push(Seen::Request {
                            ticket: job.ticket,
                            on: job.executor(),
                        });
                        inner.held.push(job);
                    }
                }
            }
            // Past the lock: a request's own drop may run app code.
            drop(cancelled);
        }

        /// The requests held, in arrival order.
        pub fn jobs(&self) -> impl Deref<Target = [HostJob]> + '_ {
            MutexGuard::map(self.inner.lock(), |inner| inner.held.as_mut_slice())
        }

        /// Everything it saw so far, in arrival order: each request and
        /// each cancel.
        #[must_use]
        pub fn seen(&self) -> Vec<Seen> {
            self.inner.lock().seen.clone()
        }

        /// Take every held request out, in arrival order: the test then
        /// answers each ([`HostJob::answer`]) or drops it (which answers
        /// `Lost`).
        #[must_use]
        pub fn take(&self) -> Vec<HostJob> {
            std::mem::take(&mut self.inner.lock().held)
        }

        /// Answer held request `ticket` with `reply`. False when no such
        /// request is held.
        pub fn answer(&self, ticket: Ticket, reply: HostReply) -> bool {
            self.settle(ticket, Ok(reply))
        }

        /// Fail held request `ticket` with `error`. False when no such
        /// request is held.
        pub fn fail(&self, ticket: Ticket, error: HostError) -> bool {
            self.settle(ticket, Err(error))
        }

        /// Drop held request `ticket` unanswered, as work that ended with
        /// no answer: it answers `Lost`. False when no such request is
        /// held.
        pub fn drop_job(&self, ticket: Ticket) -> bool {
            let job = self.remove(ticket);
            let found = job.is_some();
            drop(job);
            found
        }

        fn settle(&self, ticket: Ticket, result: Result<HostReply, HostError>) -> bool {
            self.remove(ticket).is_some_and(|job| {
                job.answer(result);
                true
            })
        }

        /// Held request `ticket`, taken out under the lock and answered or
        /// dropped past it.
        fn remove(&self, ticket: Ticket) -> Option<HostJob> {
            let mut inner = self.inner.lock();
            let at = inner.held.iter().position(|job| job.ticket == ticket)?;
            Some(inner.held.remove(at))
        }
    }

    // A fake host shared with another thread (B1b's executors) needs this.
    const _: fn() = || {
        fn shared<T: Send + Sync>() {}
        shared::<FakeHost>();
    };

    #[cfg(test)]
    mod tests {
        use std::sync::{Arc, Mutex as StdMutex};

        use kui_types::host::{OpenUrl, ReplySink};

        use super::*;

        type Log = Arc<StdMutex<Vec<Result<HostReply, HostError>>>>;

        struct Record(Log);

        impl ReplySink for Record {
            fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
                self.0.lock().unwrap().push(result);
            }
        }

        fn job(log: &Log) -> HostJob {
            HostJob::new(
                OpenUrl::web("https://a.example").into(),
                Some(Box::new(Record(Arc::clone(log)))),
            )
        }

        fn cancel(job: &HostJob) -> HostJob {
            HostJob::new(
                HostRequest::Cancel {
                    ticket: job.ticket,
                    on: job.executor(),
                },
                None,
            )
        }

        /// Requests are held until answered, failed or dropped; each
        /// answers its own sink once.
        #[test]
        fn it_holds_requests_until_the_test_settles_them() {
            let log = Log::default();
            let host = FakeHost::new();
            let (a, b, c) = (job(&log), job(&log), job(&log));
            let tickets = [a.ticket, b.ticket, c.ticket];
            host.receive([a, b, c]);
            assert_eq!(
                host.jobs().iter().map(|j| j.ticket).collect::<Vec<_>>(),
                tickets
            );
            assert!(host.answer(tickets[1], HostReply::Done));
            assert!(!host.answer(tickets[1], HostReply::Done), "answered once");
            assert!(host.fail(tickets[0], HostError::NoHandler));
            assert!(host.drop_job(tickets[2]));
            assert!(host.jobs().is_empty());
            assert_eq!(
                *log.lock().unwrap(),
                [
                    Ok(HostReply::Done),
                    Err(HostError::NoHandler),
                    Err(HostError::Lost)
                ]
            );
        }

        /// A cancel takes its job out unanswered; one for a ticket no
        /// longer held does nothing. Both are seen, in order.
        #[test]
        fn a_cancel_takes_its_job_out_unanswered() {
            let log = Log::default();
            let host = FakeHost::new();
            let (a, b) = (job(&log), job(&log));
            let (ta, tb) = (a.ticket, b.ticket);
            let (cancel_a, cancel_b) = (cancel(&a), cancel(&b));
            host.receive([a, cancel_a]);
            host.receive([b]);
            let taken = host.take();
            host.receive([cancel_b]);
            assert_eq!(
                host.seen(),
                [
                    Seen::Request {
                        ticket: ta,
                        on: Executor::Main
                    },
                    Seen::Cancel {
                        ticket: ta,
                        held: true
                    },
                    Seen::Request {
                        ticket: tb,
                        on: Executor::Main
                    },
                    Seen::Cancel {
                        ticket: tb,
                        held: false
                    },
                ]
            );
            assert!(log.lock().unwrap().is_empty(), "a cancel answers nothing");
            assert_eq!(taken.len(), 1);
            drop(taken);
            assert_eq!(
                *log.lock().unwrap(),
                [Err(HostError::Lost)],
                "a taken job dropped by the test answers Lost"
            );
        }
    }
}
