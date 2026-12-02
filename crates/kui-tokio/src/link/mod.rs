//! The stream link: live server data, carried by subscription into a
//! window's sinks (MT-D1, the K2 amendment).
//!
//! A link holds one server stream open for a want, reopens it when it ends,
//! and tells the app where it is in one word, [`State`]: its [`Phase`]
//! (connecting, live, stale, reconnecting, closed), [`Why`] it is there, the
//! attempt it is on and the data generation ([`Gen`]) it last delivered.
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
//! answers `Now` cannot spin. The attempt returns to 0 when a stream that
//! was open (Live or Stale) for `reset_after` is dropped, at a kick (at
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
mod state;

pub use machine::{Backoff, ClassifyCx, End, Retry, Spec, Stage};
pub use state::{Gen, Phase, State, Why};
