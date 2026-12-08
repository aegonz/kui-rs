//! The lease's two host methods and the window's outbox (B1a, B1b).
//!
//! A [`HostCall`] and its reply inbox, a request nobody waits on, and the
//! outbox the window's hand-off takes from (host-seam note §3.2). See
//! [`crate::host`].

use std::sync::Arc;

use super::{Lease, Phases};
use crate::host::{Ask, FromReply, HostCall, HostError, HostOutbox};
use crate::inbox::Inbox;
use crate::remote::{Newer, Reply};

impl Lease<'_> {
    /// A host call and its reply inbox. The call holds a handle to the
    /// window's host outbox; the state owns the inbox:
    /// `lease.own_inbox(replies, st, |s, marks, reply| { reply.apply(&mut
    /// s.opened, marks); })`. Start it with [`HostCall::start`] or
    /// [`HostCall::try_start`] from a handler, an inbox's apply or an
    /// update. The window hands its requests to the host at the end of
    /// each step that ran app code.
    ///
    /// Keep both: an inbox dropped unowned leaves every start pending for
    /// ever, and its executor drops each request unrun, since nobody can
    /// see its answer ([`crate::host`]'s "a request lives as long as its
    /// state").
    #[must_use = "the state owns the inbox; dropped, every start stays pending"]
    pub fn host_call<T: FromReply>(&mut self) -> (HostCall<T>, Inbox<Reply<T, HostError>>) {
        let (inbox, replies) = Inbox::new(self.changes(), 1, Newer);
        (
            HostCall::new(Arc::clone(self.phases.host.get()), replies),
            inbox,
        )
    }

    /// Queue `request` with no reply: open a link and forget it. Nothing is
    /// woken when its work ends, and its error is the executor's to log.
    /// Once the window's host has ended it drops here.
    pub fn host_send(&mut self, request: impl Ask) {
        let _ = self.phases.host.get().send(request);
    }
}

impl Phases {
    /// The window's host outbox: its hand-off takes the requests app code
    /// started ([`HostOutbox::take_into`]), and its host closes it as it
    /// ends ([`HostOutbox::close`]).
    #[must_use]
    pub const fn host_outbox(&self) -> &Arc<HostOutbox> {
        self.host.get()
    }
}
