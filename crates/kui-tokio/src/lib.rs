//! kui-tokio: KUI's async edge on the app's tokio runtime (k-design, ADR-049
//! lane K, K1).
//!
//! Results reach the UI only through kui-core's sinks: a task pushes into a
//! window inbox ([`Sender`]), the push marks the window's `Changes`, and the
//! window's wake slot wakes the host's loop at most once a frame. There is no
//! event-loop proxy, and the UI side has no `async` method and no receive.
//!
//! - [`Scope`]: the tasks one owner runs, ended with it. A state owns it
//!   (`Untracked<Scope>`), so an unmount ends the work. That suits a read; see
//!   "Where a write runs" below.
//! - [`Sender`]: a task's async send into a window inbox; a full inbox parks
//!   the task, never a thread.
//! - [`outbox`]: the UI sends to a task without waiting (a queue, or one
//!   newest-wins slot).
//! - [`call`]: a request the UI starts and a task answers, its state a
//!   [`Remote`] the view reads (K1r).
//! - [`calls`]: calls by key, several at once, each row its own [`Remote`]
//!   (MT-5).
//! - [`latest_table`]: a keyed, fixed-capacity table of small `Copy` values
//!   written by one thread and read lock-free from any number of threads
//!   (MT-34).
//! - [`link`]: a server stream held open for a want and reopened when it
//!   ends, its state one word (K2, MT-D1).
//! - `adapt`: a link's transports, each behind its feature: `adapt::tonic`
//!   (feature `tonic`) for gRPC server streams (K3a).
//! - [`worker_start`]: the runtime's `on_thread_start`, which runs its
//!   workers at user-initiated QoS on macOS.
//!
//! The app owns the runtime: kui-tokio takes a `Handle` and never makes one,
//! and kui-core takes no runtime dependency (kui-core's `dependency_gate`).
//! A future kui-tokio hands out asserts in debug that it is not polled on a
//! frame-path thread.
//!
//! **Where a write runs.** A scope that ends stops its tasks part way, and
//! when a request is stopped part way the app cannot tell whether its server
//! took it. That is right for a read whose page has gone. It is wrong for a
//! write (a save, an upload, a payment). So serve a write in the window's
//! scope or the app's, never in the scope of a page, a sheet or a row. In the
//! window's or the app's scope, a [`Call`] that drops leaves its request to
//! finish, and one the server had not taken yet is still taken. A grace on a
//! page's scope is not enough, because after the soft cancel a server takes
//! no request that it has not started. Start a write with
//! [`Call::try_start`], in any scope: a second [`Call::start`] drops the
//! request that runs.
//!
//! **When the window closes, and at quit,** the window's states drop before
//! the run returns, so a scope that a state owns ends there, with a write in
//! flight. Keep a root scope in `main`, give the window a child of it with a
//! grace (`root.child().with_grace(..)`), and once the run has returned wait
//! for the root with a bound: `handle.block_on(root.close(..))`. A write that
//! had started then has the shorter of the grace and the bound to finish, and
//! a request that had not started is never sent. A limit that runs out, a
//! crash or a force quit still ends a write part way, so its server must be
//! able to take the same write twice.

mod call;
mod qos;
mod scope;
mod send;
mod sync;

#[cfg(feature = "tonic")]
pub mod adapt;
pub mod calls;
pub mod latest_table;
pub mod link;
pub mod outbox;

/// The readings' capture hook (F-497 bar 1): only with feature `readings`,
/// which only the readings test enables. Not an app's API.
#[cfg(all(feature = "readings", not(loom)))]
#[doc(hidden)]
pub mod readings;

pub use call::{Call, Refused, Serve, Server, call};
pub use kui_core::remote::{Failure, Remote, Reply, ReqId};
pub use latest_table::{LatestTable, LatestTableTx, OutOfRange};
pub use scope::{Cancel, Cancelled, Scope};
pub use send::{Ready, Sender};

/// The runtime's `on_thread_start`: user-initiated QoS for its threads on
/// macOS.
///
/// That is below the UI thread's user-interactive (k-design R10, Q4). Tokio
/// runs the hook on its blocking-pool threads too, so a `spawn_blocking` job
/// runs at user-initiated as well. Elsewhere it does nothing.
///
/// ```no_run
/// let runtime = tokio::runtime::Builder::new_multi_thread()
///     .on_thread_start(kui_tokio::worker_start)
///     .enable_all()
///     .build()?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn worker_start() {
    if !qos::set_current_thread_user_initiated() && cfg!(target_os = "macos") {
        tracing::warn!(target: "kui_tokio", "a runtime thread could not take user-initiated QoS");
    }
}

/// Debug check: a future kui-tokio hands out is never polled on a
/// frame-path thread (the UI thread, the render thread).
#[track_caller]
pub(crate) fn off_frame_path() {
    debug_assert!(
        kui_types::FramePath::current().is_none(),
        "a kui-tokio future was polled on a frame-path thread ({:?}); \
         run it on the app's runtime",
        kui_types::FramePath::current(),
    );
}

/// The loom models' branch counters live in the loom test crate; the
/// library's own unit tests count nothing.
#[cfg(all(test, loom))]
mod reached {
    pub(crate) fn count(_: crate::sync::Branch) {}
}

/// The loom model crate includes `kui-core`'s `seqlock.rs` against loom; the
/// library's own unit-test build uses `kui-core`'s type directly.
#[cfg(all(test, loom))]
mod seqlock {
    pub(crate) use kui_core::cells::WordGroup;
}
