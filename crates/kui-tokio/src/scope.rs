//! Scopes: every task belongs to one, and a state owns the scope (k-design
//! §2.1, R4, R13.6, R13.7).
//!
//! **What a scope holds.** A soft token (what its tasks see, as [`Cancel`]), a
//! hard token, a tokio-util `TaskTracker`, the app's runtime `Handle` and a
//! grace. A child's tokens are child tokens of its parent's.
//!
//! **A task** runs under its scope's hard token, spawned through the scope's
//! tracker, and holds a token of every ancestor's tracker. Each poll looks at
//! the hard token before the task's future (tokio-util's `run_until_cancelled`
//! polls the future first), so a task woken by the hard cancel ends at that
//! poll without running its own code again.
//! So a scope's soft cancel reaches its whole subtree, its hard cancel ends the
//! whole subtree, and its tracker counts the whole subtree ([`Scope::live`],
//! [`Scope::close`]), whether or not a child's `Scope` value is still alive. The
//! `JoinHandle` drops at once: nothing joins, and nothing is polled on the UI
//! thread.
//!
//! **The drop** (the owning state's drop, on the UI thread) ends the scope.
//! With no grace, or nothing live in the subtree, it cancels the hard token,
//! then the soft one: a task's one wake is the hard cancel's. Otherwise it
//! cancels the soft token and spawns one reaper, outside every tracker, which
//! cancels the hard token at the grace, or sooner once the subtree has ended or
//! an ancestor's hard token is cancelled. It never joins or waits.
//!
//! **Panics** are caught by tokio (under unwind) and logged once, on the
//! worker, by the poll that panicked. Under the workspace's release profile (`panic = "abort"`) a panic
//! ends the process: every recovery claim here holds under unwind only.
//!
//! A grace, and [`Scope::close`]'s bound, use the runtime's timers: build the
//! runtime with `enable_time` (or `enable_all`).

use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tokio_util::task::task_tracker::TaskTrackerToken;

/// Ancestors whose tracker tokens a task holds inline; deeper ones spill to
/// one `Vec`, allocated at the spawn.
const INLINE_ANCESTORS: usize = 4;

/// The tracker tree: a scope's tracker and its parent's node.
struct Node {
    tracker: TaskTracker,
    parent: Option<Arc<Node>>,
}

/// The tracker tokens a task holds for its scope's ancestors: each ancestor's
/// [`Scope::live`] and [`Scope::close`] count the task until it ends.
struct Ancestors {
    inline: [Option<TaskTrackerToken>; INLINE_ANCESTORS],
    spill: Vec<TaskTrackerToken>,
}

impl Ancestors {
    fn of(node: &Node) -> Self {
        let mut ancestors = Self {
            inline: Default::default(),
            spill: Vec::new(),
        };
        let mut up = node.parent.as_deref();
        let mut depth = 0;
        while let Some(node) = up {
            let token = node.tracker.token();
            if let Some(slot) = ancestors.inline.get_mut(depth) {
                *slot = Some(token);
            } else {
                ancestors.spill.push(token);
            }
            depth += 1;
            up = node.parent.as_deref();
        }
        ancestors
    }
}

/// Logs a task's panic once: made before each poll of the task's future and
/// forgotten after it, so it drops only when that poll unwinds (on the
/// worker). A task dropped while its thread unwinds for another reason logs
/// nothing. No cost on a poll that returns.
struct PanicLog;

impl Drop for PanicLog {
    fn drop(&mut self) {
        tracing::error!(target: "kui_tokio", "a scoped task panicked; its scope's other tasks run on");
    }
}

/// Run `future` until `hard` is cancelled, looking at `hard` first on every
/// poll: a task the hard cancel woke ends without polling its future again
/// (`CancellationToken::run_until_cancelled` is biased the other way).
async fn run_under(hard: CancellationToken, future: impl Future<Output = ()>) {
    let mut cancelled = pin!(hard.cancelled_owned());
    let mut future = pin!(future);
    std::future::poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(());
        }
        let log = PanicLog;
        let polled = future.as_mut().poll(cx);
        std::mem::forget(log);
        polled
    })
    .await;
}

/// The scope a task runs in has been cancelled: the task was dropped
/// unpolled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the scope has been cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A task's view of its scope's cancellation: the soft token.
///
/// A task that sends a goodbye (a WebSocket close frame) watches it, and has
/// its scope's grace to finish; one that does not is ended at the hard
/// cancel anyway.
#[derive(Clone)]
pub struct Cancel(CancellationToken);

impl Cancel {
    /// Wait for the scope's cancel.
    pub async fn cancelled(&self) {
        crate::off_frame_path();
        self.0.cancelled().await;
    }

    /// Whether the scope has been cancelled (takes tokio-util's token lock).
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// The cancel as an owned future, for a task written as one poll
    /// function (a link's supervisor).
    pub(crate) fn owned(&self) -> tokio_util::sync::WaitForCancellationFutureOwned {
        self.0.clone().cancelled_owned()
    }
}

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancel")
            .field("cancelled", &self.0.is_cancelled())
            .finish()
    }
}

/// The tasks one owner runs, ended with it. Keep it in the state that owns
/// the work (`Untracked<Scope>`): the state's drop is the scope's drop.
///
/// Every method returns at once; none waits for a task. [`Self::spawn`] and
/// the drop run on event frames only (a mount, a click, an unmount), never
/// each frame: steady traffic goes through an outbox to a task already
/// running. Their costs on the UI thread: tokio's spawn (its task cell, its
/// task-list shard and injection locks), tokio-util's token locks (two at a
/// spawn, more at a cancel), and one wake a task at the hard cancel.
pub struct Scope {
    handle: Handle,
    soft: CancellationToken,
    hard: CancellationToken,
    node: Arc<Node>,
    grace: Duration,
    /// Cancelled, closed or dropped: no spawn from here on.
    ended: bool,
}

impl Scope {
    /// A root scope on the app's runtime (an app's or a window's).
    pub fn new(handle: &Handle) -> Self {
        Self {
            handle: handle.clone(),
            soft: CancellationToken::new(),
            hard: CancellationToken::new(),
            node: Arc::new(Node {
                tracker: TaskTracker::new(),
                parent: None,
            }),
            grace: Duration::ZERO,
            ended: false,
        }
    }

    /// The runtime's clock now, as a `std` instant: tokio's clock, read in
    /// the runtime's context (its paused clock in tests).
    pub(crate) fn now(&self) -> Instant {
        let _context = self.handle.enter();
        tokio::time::Instant::now().into_std()
    }

    /// A scope that ends with this one (a tile's in a window's, a link's in
    /// a tile's), with no grace of its own. Its tasks count in this scope's
    /// [`Self::live`] and [`Self::close`] too.
    pub fn child(&self) -> Self {
        Self {
            handle: self.handle.clone(),
            soft: self.soft.child_token(),
            hard: self.hard.child_token(),
            node: Arc::new(Node {
                tracker: TaskTracker::new(),
                parent: Some(Arc::clone(&self.node)),
            }),
            grace: Duration::ZERO,
            ended: false,
        }
    }

    /// This scope with `grace`: its drop or cancel cancels the soft token
    /// at once and ends its subtree's tasks `grace` later (a link sending
    /// its close). Needs the runtime's timers.
    pub const fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// Run the future `task` makes, under this scope. `task` gets the
    /// scope's [`Cancel`] and runs here (it only builds the future); the
    /// future runs on the runtime.
    ///
    /// Once this scope or an ancestor has been cancelled, returns
    /// [`Cancelled`] and drops `task` (and whatever it captured) unpolled.
    ///
    /// The future is `Send + 'static`: a task borrows nothing of the UI
    /// thread's (k-design B6). It owns what it uses, its channel ends
    /// included:
    ///
    /// ```
    /// # let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    /// let mut scope = kui_tokio::Scope::new(runtime.handle());
    /// let order = String::from("buy 1");
    /// scope.spawn(move |_| async move { drop(order) }).unwrap();
    /// ```
    ///
    /// A future that borrows a value the UI thread owns (a state's field,
    /// reached through `&mut S`) does not compile:
    ///
    /// ```compile_fail,E0597
    /// # let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    /// let mut scope = kui_tokio::Scope::new(runtime.handle());
    /// let order = String::from("buy 1");
    /// let field = &order;
    /// scope.spawn(move |_| async move { let _ = field.len(); }).unwrap();
    /// ```
    ///
    /// Nor does one that holds the window's `Lease`:
    ///
    /// ```compile_fail
    /// # use kui_app::testing::{Env, Harness};
    /// # let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    /// let mut scope = kui_tokio::Scope::new(runtime.handle());
    /// let mut harness = Harness::with_config(Env::PANEL, kui_core::phase::Config::default(), ());
    /// harness.edit(|lease| {
    ///     scope.spawn(move |_| async move { let _lease = lease; }).unwrap();
    /// });
    /// ```
    ///
    /// The same window, with the task owning its data, compiles:
    ///
    /// ```
    /// # use kui_app::testing::{Env, Harness};
    /// # let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    /// let mut scope = kui_tokio::Scope::new(runtime.handle());
    /// let mut harness = Harness::with_config(Env::PANEL, kui_core::phase::Config::default(), ());
    /// harness.edit(|_lease| {
    ///     let order = String::from("buy 1");
    ///     scope.spawn(move |_| async move { drop(order) }).unwrap();
    /// });
    /// ```
    pub fn spawn<F, Fut>(&mut self, task: F) -> Result<(), Cancelled>
    where
        F: FnOnce(Cancel) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.ended || self.soft.is_cancelled() {
            return Err(Cancelled);
        }
        let future = task(Cancel(self.soft.clone()));
        let hard = self.hard.clone();
        let ancestors = Ancestors::of(&self.node);
        drop(self.node.tracker.spawn_on(
            async move {
                // Dropped after the future: the ancestors count the task
                // until its own values have dropped.
                let _ancestors = ancestors;
                run_under(hard, future).await;
            },
            &self.handle,
        ));
        Ok(())
    }

    /// End this scope now, as its drop would; permanently: a later
    /// [`Self::spawn`] returns [`Cancelled`].
    pub fn cancel(&mut self) {
        self.end();
    }

    /// Tasks alive in this scope's subtree.
    pub fn live(&self) -> usize {
        self.node.tracker.len()
    }

    /// Cancel the soft token, wait until the subtree's tasks have ended or
    /// `within` has passed, then cancel the hard token. For an exit hook
    /// (`handle.block_on(scope.close(..))` on the main thread) and tests;
    /// never on a frame-path thread (it asserts so in debug). A subtree that
    /// ends at once returns at once. Needs the runtime's timers.
    pub fn close(mut self, within: Duration) -> impl Future<Output = ()> + Send + 'static {
        self.ended = true;
        self.soft.cancel();
        let tracker = self.node.tracker.clone();
        // `wait` completes only on a closed tracker.
        tracker.close();
        // Made here, not in the future: a close dropped unpolled, or part
        // way, still ends the subtree.
        let end = self.hard.clone().drop_guard();
        async move {
            crate::off_frame_path();
            let _end = end;
            let _ = tokio::time::timeout(within, tracker.wait()).await;
        }
    }

    fn end(&mut self) {
        if self.ended {
            return;
        }
        self.ended = true;
        if self.grace.is_zero() || self.node.tracker.is_empty() {
            // Hard first: a task's next poll ends it without running its
            // code (see `run_under`), and the soft cancel's wake finds it
            // already woken.
            self.hard.cancel();
            self.soft.cancel();
            return;
        }
        self.soft.cancel();
        let tracker = self.node.tracker.clone();
        tracker.close();
        let hard = self.hard.clone();
        let grace = self.grace;
        // The reaper, outside every tracker: neither `live` nor a close
        // counts it. Its drop guard, made here and not in the future, ends
        // the subtree however the reaper ends (the grace, the subtree's end,
        // an ancestor's hard cancel, a panic, the runtime's shutdown, or a
        // drop before its first poll).
        let end = self.hard.clone().drop_guard();
        drop(self.handle.spawn(async move {
            let _end = end;
            hard.run_until_cancelled(tokio::time::timeout(grace, tracker.wait()))
                .await;
        }));
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.end();
    }
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope")
            .field("live", &self.live())
            .field("grace", &self.grace)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}
