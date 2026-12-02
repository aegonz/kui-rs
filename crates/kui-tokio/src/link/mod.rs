//! The stream link: live server data, carried by subscription into a
//! window's sinks (MT-D1, the K2 amendment).
//!
//! A link holds one server stream open for a want, reopens it when it ends,
//! and tells the app where it is in one word, [`State`]: its [`Phase`]
//! (connecting, live, stale, reconnecting, closed), [`Why`] it is there, the
//! attempt it is on and the data generation ([`Gen`]) it last delivered.
//!
//! **The pieces.** The app gives a transport ([`Connect`]: one server
//! stream per request) and a protocol ([`Protocol`]: it builds each open's
//! request from the want, judges the items and delivers them and the
//! link's [`State`] into its sinks). [`Link::open`] starts one task, the
//! supervisor, in a child scope; the UI keeps the [`Link`] in the state
//! that owns the sinks and changes the want with [`Link::set_want`].
//!
//! **The state, three ways** (MT-D1 D2): the [`Probe`] reads it now, on
//! any thread, with no lock and no mark, and is what a press checks
//! ([`fresh_at_press`]); an optional `Latest` ([`Spec::publish`]) marks
//! the views that draw it; and [`Protocol::state`] delivers it in order
//! with the data, which is what a desk applies.
//!
//! **Order.** One task delivers every item and every state. A state that
//! leaves Live is published at once; a `Live` only once the ordered sink
//! took it, so a reader of the probe never sees a generation the sink has
//! not. A full sink stops the read (at most four entries wait); a sink
//! that closed counts its entry as delivered.
//!
//! **Wants.** [`Link::set_want`] reopens the stream with the newest want,
//! even an equal one: that is how an app renews a stream its server will
//! end (a lease's end it read from the open's item). By default the
//! reopen is make-before-break (KA4): the new stream opens while the old
//! one is still read and delivered, and at its open the old one drops,
//! then the next generation's `Live` and the open's item are delivered, so
//! the sinks see no gap when the open is an item ([`Spec::open_timeout`]
//! set; without one the new stream opens, and the old one drops, at the
//! connect). A new stream that fails takes the old one with it
//! and its end is classified; an old one that ends first retires
//! unclassified, the state still Live until the stale clock, counted from
//! its last item, says otherwise. One switch at a time: a want set during
//! one is taken when it ends. [`Spec::make_before_break`] off drops the
//! old stream first, for a server that refuses a second one.
//!
//! **Costs.** Nothing runs on a frame: the link has no frame hook. Per
//! item on the worker: one clock read, tokio's budget check, up to three
//! atomic stores and the protocol's calls, with no allocation and no lock
//! in KUI. A cancel is taken at the task's next poll, within a poll's 32
//! items. Per open, a switch's included: one box for the connect. During a
//! switch both streams are read, the new one first and, while the old one
//! is held, with at most half of each poll's reads.
//!
//! This module holds the link's rules as plain values:
//! - [`State`], the packed word, readable from any thread and storable in a
//!   one-word `Latest`;
//! - [`Retry`], what follows an [`End`]: the app's `classify` decides it
//!   (KA1) from a [`ClassifyCx`], and the link times it;
//! - [`Backoff`], full jitter between a base and a cap, its count reset only
//!   after a healthy run, a kick or a wake;
//! - [`Spec`], a link's limits: the connect and open timeouts (KA2), the
//!   connect's 10 s by default, and the per-link silence limits
//!   `stale_after` and `dead_after`, off unless the link sets them.
//!
//! The state machine behind them is pure: it takes one input at a time
//! (a connect's result, an item, the timer, a kick) with the time it
//! happened, and returns the next state, the word to publish, the action
//! and the next deadline. It reads no clock and runs no task.
//!
//! **Timing.** A backoff wait is a full-jitter draw in
//! `[0, min(cap, base·2^attempt)]`. A [`Retry::Now`] or [`Retry::After`] is
//! taken as given only at attempt 0, the first end after a healthy run; past
//! it the link waits at least the attempt's draw, so a protocol that always
//! answers `Now` cannot spin. The attempt returns to 0 at the end of a
//! healthy run, one open (Live or Stale) for `reset_after` since the first
//! open after the last end (a want's reopen keeps the run), at a kick (at
//! most once per `base`) and at a wake.
//!
//! **Silence.** `dead_after` counts from the last item read, and only while
//! the link reads: a full sink that pauses the read never reconnects a
//! working stream. `stale_after` counts whether or not the read is paused,
//! so a reader still learns the link is not fresh (`Stale(Silent)` while
//! reading, `Stale(Paused)` while a full sink holds the read). The stream is
//! kept, and the next item read makes it Live again.
//!
//! **Defaults** (k-design Q12, MT-D1 Q8): backoff 250 ms to 10 s, reset
//! after 60 s of Live; connect timeout 10 s; the stream counts as open at
//! connect; no silence limits, so a half-open connection is found only by
//! the transport's keepalive. One server's values, as an example: backoff
//! 1 s to 30 s, connect 10 s, open 5 s, stale 20 s, dead 45 s.

mod machine;
mod probe;
mod protocol;
mod state;
mod supervisor;

pub use machine::{Backoff, ClassifyCx, End, Retry, Spec, Stage};
pub use probe::{Probe, fresh_at_press};
pub use protocol::{Connect, Delivery, Gone, Open, Opening, Protocol, Rx, SinkId};
pub use state::{Gen, Phase, State, Why};
pub use supervisor::Link;
