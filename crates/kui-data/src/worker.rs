//! The worker thread: one `std::thread` per row set, at the utility QoS
//! class, parked in the row table's wait when it has nothing to do (no
//! timer, no spinning), and the handle the UI's handlers command it
//! through ([`Worker`]).
//!
//! Each turn of its loop ([`Pump::turn`]) reads the commands, mirrors the
//! keys written since the last turn, does the work (asking at each point
//! whether a newer command cancels it), frees the keys whose publication
//! the UI applied, and pushes a publication if one is due and the last one
//! was applied. Before it parks it does everything that is due, and if it
//! waits on an apply it asks for a wake ([`crate::link`]).
//!
//! It exits when the row table closes (the UI dropped its feed: `wait`
//! returns false), when the inbox closes (a push or a check finds it
//! closed), or when [`Worker::stop`] (or the handle's drop) asks it to.

use std::sync::Arc;
#[cfg(any(test, feature = "testing"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use kui_core::cells::{RowTableTx, RowWorker};
use kui_core::inbox::{InboxTx, TryPushError};

use crate::commands::{Commands, Reader};
use crate::engine::{Engine, Go, Point, Ran};
use crate::link::{Link, Nudge};
use crate::publication::PubMsg;
use crate::qos;
use crate::spec::{RowSpec, SortSpec};

impl<R: Copy + PartialEq + Send> Nudge for RowTableTx<R> {
    fn nudge(&self) {
        Self::nudge(self);
    }
}

/// What one turn of the worker's loop left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// Nothing more now: settle, then park.
    Wait,
    /// A newer command came: turn again at once.
    Again,
    /// The worker ends.
    Exit,
}

/// Counts the tests read, shared with the handle.
#[derive(Debug, Default)]
struct Counters {
    turns: AtomicU64,
    pushes: AtomicU64,
    /// In the row table's wait (it may have been woken and not run yet).
    #[cfg(any(test, feature = "testing"))]
    waiting: AtomicBool,
}

/// The worker's loop body, drivable without the thread: the engine, the
/// row table's worker end, the inbox and the commands.
pub struct Pump<S: RowSpec> {
    engine: Engine<S>,
    rows: RowWorker<S::Row>,
    out: InboxTx<PubMsg>,
    link: Arc<Link>,
    commands: Arc<Commands<S::Query>>,
    reader: Reader,
    /// The last publication pushed (0 for none).
    last_pushed: u64,
    /// The keys the publication in flight released: freed once the UI
    /// applied it.
    frees: Vec<u32>,
    counters: Arc<Counters>,
}

/// The UI's commands to a worker: a sort, a query, the end.
pub struct Control<S: RowSpec> {
    commands: Arc<Commands<S::Query>>,
    tx: RowTableTx<S::Row>,
}

impl<S: RowSpec> Control<S> {
    /// Sort by `sort`: an atomic store and a nudge (which waits for at most
    /// the row table's bound, about 64 rows of the page in hand).
    pub fn sort_by(&self, sort: SortSpec) {
        self.commands.sort_by(sort);
        self.tx.nudge();
    }

    /// Keep the rows `query` matches (all with `None`). The caller clones
    /// the query; the handler swaps it into the slot under a short lock and
    /// nudges. An unread command it displaces is dropped here, past the
    /// lock.
    pub fn set_query(&self, query: Option<S::Query>) {
        let displaced = self.commands.set_query(query);
        self.tx.nudge();
        drop(displaced);
    }

    /// Ask the worker to end, and wake it.
    fn signal_stop(&self) {
        self.commands.stop();
        self.tx.nudge();
    }
}

impl<S: RowSpec> std::fmt::Debug for Control<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control").finish_non_exhaustive()
    }
}

impl<S: RowSpec> Pump<S> {
    /// A pump over `rows` for `spec`, pushing into `out` (the worker's
    /// alone), with the control its handlers send through. `tx` nudges the
    /// worker's wait.
    #[must_use]
    pub fn new(
        rows: RowWorker<S::Row>,
        tx: RowTableTx<S::Row>,
        spec: S,
        out: InboxTx<PubMsg>,
    ) -> (Self, Control<S>) {
        let commands = Arc::new(Commands::new());
        let link = Arc::new(Link::new(Box::new(tx.clone())));
        let pump = Self {
            engine: Engine::new(spec),
            rows,
            out,
            link,
            commands: Arc::clone(&commands),
            reader: Reader::default(),
            last_pushed: 0,
            frees: Vec::new(),
            counters: Arc::new(Counters::default()),
        };
        (pump, Control { commands, tx })
    }

    /// The engine.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub const fn engine(&self) -> &Engine<S> {
        &self.engine
    }

    /// The last publication pushed (0 for none).
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub const fn last_pushed(&self) -> u64 {
        self.last_pushed
    }

    /// The last publication the UI applied.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn applied(&self) -> u64 {
        self.link.applied()
    }

    /// The nudges the UI's applies sent.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn nudges(&self) -> u64 {
        self.link.nudges()
    }

    /// The turns taken.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn turns(&self) -> u64 {
        self.counters.turns.load(Ordering::Relaxed)
    }

    /// The publications pushed.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn pushes(&self) -> u64 {
        self.counters.pushes.load(Ordering::Relaxed)
    }

    /// One turn: commands, rows, work, then what is due. `hook` is called
    /// at each [`Point`] of the work, before the worker's own check there.
    pub fn turn(&mut self, hook: &mut dyn FnMut(Point)) -> Turn {
        self.counters.turns.fetch_add(1, Ordering::Relaxed);
        // The inbox too: with a publication in flight no push would find it
        // closed.
        if self.commands.stopped() || self.out.is_closed() {
            return Turn::Exit;
        }
        let (sort, query) = self.reader.begin(&self.commands);
        if let Some(sort) = sort {
            self.engine.set_sort(sort);
        }
        if let Some(query) = query {
            self.engine.set_query(query);
        }
        self.engine.take(&mut self.rows);
        let (reader, commands, out) = (&mut self.reader, &*self.commands, &self.out);
        let ran = self.engine.run(&mut |point| {
            hook(point);
            if out.is_closed() {
                return Go::Stop;
            }
            reader.check(commands)
        });
        match ran {
            Ran::Done => self.due(),
            Ran::Restart => Turn::Again,
            Ran::Stopped => Turn::Exit,
        }
    }

    /// Free the keys of the applied publication, then push a publication if
    /// one is due and the last one was applied.
    fn due(&mut self) -> Turn {
        let applied = self.link.applied();
        if !self.frees.is_empty() && self.last_pushed <= applied {
            // Each was taken as removed: none is skipped.
            let _ = self.rows.free(&self.frees);
            self.frees.clear();
        }
        if self.engine.changed() && applied == self.last_pushed {
            if self.reader.newer(&self.commands) {
                return Turn::Again;
            }
            let seq = self.last_pushed + 1;
            let (engine, link) = (&mut self.engine, &self.link);
            let pushed = self.out.try_push_with(|msg| {
                engine.fill(&mut msg.0, seq);
                msg.0.link_to(link);
            });
            match pushed {
                Ok(()) => {
                    self.engine.accept(&mut self.frees);
                    self.last_pushed = seq;
                    self.counters.pushes.fetch_add(1, Ordering::Relaxed);
                }
                Err(TryPushError::Closed(())) => return Turn::Exit,
                Err(TryPushError::Full(())) => {
                    // The gate keeps one publication in flight, so only
                    // another producer on this inbox fills it. The filled
                    // box stays the spare; try again in a while.
                    debug_assert!(
                        self.out.is_closed(),
                        "the worker's inbox is its own: one in flight never fills it"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        Turn::Wait
    }

    /// Whether something is due at `applied`: frees, or the gated push.
    fn due_at(&self, applied: u64) -> bool {
        (!self.frees.is_empty() && self.last_pushed <= applied)
            || (self.engine.changed() && applied == self.last_pushed)
    }

    /// Before parking: true if the worker should turn again (something is
    /// due, or an apply landed while it asked for a wake). False: park; if
    /// it waits on an apply, the apply nudges it.
    pub fn settle(&mut self) -> bool {
        let applied = self.link.applied();
        if self.due_at(applied) {
            return true;
        }
        let waits =
            applied != self.last_pushed && (self.engine.changed() || !self.frees.is_empty());
        waits && self.link.arm(applied)
    }

    /// Park until a write, a nudge or the close: false once the row table
    /// is closed (the UI dropped its feed).
    pub fn wait(&mut self) -> bool {
        #[cfg(any(test, feature = "testing"))]
        self.counters.waiting.store(true, Ordering::SeqCst);
        let open = self.rows.wait();
        #[cfg(any(test, feature = "testing"))]
        self.counters.waiting.store(false, Ordering::SeqCst);
        open
    }

    /// The loop, until the worker ends.
    pub fn run(mut self) {
        loop {
            match self.turn(&mut |_| {}) {
                Turn::Exit => break,
                Turn::Again => {}
                Turn::Wait => {
                    if self.settle() {
                        continue;
                    }
                    if !self.wait() {
                        break;
                    }
                }
            }
        }
    }
}

impl<S: RowSpec> std::fmt::Debug for Pump<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pump")
            .field("engine", &self.engine)
            .field("last_pushed", &self.last_pushed)
            .field("frees", &self.frees.len())
            .finish_non_exhaustive()
    }
}

/// The handle of a data worker thread: sort and query commands, and its
/// end.
///
/// The thread mirrors the row table through `rows`, sorts, filters and
/// totals off the UI thread, and pushes [`crate::Publication`]s into `out`,
/// one in flight at a time: it fills the next only once the UI applied the
/// last ([`PubMsg::take_into`]). The inbox should hold 3 events: the
/// first push after a drain then wakes a covered window at its slow rate,
/// not at once.
pub struct Worker<S: RowSpec> {
    control: Control<S>,
    thread: Option<JoinHandle<()>>,
    /// The test reads.
    #[cfg(any(test, feature = "testing"))]
    link: Arc<Link>,
    #[cfg(any(test, feature = "testing"))]
    counters: Arc<Counters>,
}

impl<S: RowSpec> Worker<S> {
    /// Start the thread (named `kui-data`, at the utility QoS class on
    /// macOS) over the row table's worker end `rows` and writer end `tx`,
    /// for `spec`, pushing into `out`, which must be the worker's alone.
    ///
    /// It starts in key order with no query and publishes nothing while the
    /// table is empty: a UI that shows another worker's publication should
    /// start again from a default one.
    ///
    /// # Panics
    ///
    /// If the OS refuses a thread.
    #[must_use]
    pub fn spawn(
        rows: RowWorker<S::Row>,
        tx: RowTableTx<S::Row>,
        spec: S,
        out: InboxTx<PubMsg>,
    ) -> Self {
        let (pump, control) = Pump::new(rows, tx, spec, out);
        #[cfg(any(test, feature = "testing"))]
        let (link, counters) = (Arc::clone(&pump.link), Arc::clone(&pump.counters));
        let thread = std::thread::Builder::new()
            .name("kui-data".to_owned())
            .spawn(move || {
                qos::set_current_thread_utility();
                pump.run();
            })
            .expect("the OS refused the kui-data thread");
        Self {
            control,
            thread: Some(thread),
            #[cfg(any(test, feature = "testing"))]
            link,
            #[cfg(any(test, feature = "testing"))]
            counters,
        }
    }

    /// Sort by `sort`: an atomic store and a nudge (which waits for at most
    /// the row table's bound, about 64 rows of the page in hand). A newer
    /// sort cancels a sort or a merge in progress.
    pub fn sort_by(&self, sort: SortSpec) {
        self.control.sort_by(sort);
    }

    /// Keep the rows `query` matches (all with `None`): the caller clones
    /// the query; a short lock and a nudge. A newer query cancels only a
    /// filter in progress, never a sort.
    pub fn set_query(&self, query: Option<S::Query>) {
        self.control.set_query(query);
    }

    /// End the thread and wait for it. Dropping the handle ends it too, but
    /// does not wait.
    pub fn stop(mut self) {
        self.control.signal_stop();
        if let Some(thread) = self.thread.take() {
            // A panic on the worker ended it already.
            let _ = thread.join();
        }
    }

    /// Whether the thread has ended.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// The nudges the UI's applies sent (tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn nudges(&self) -> u64 {
        self.link.nudges()
    }

    /// The turns the thread took (tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn turns(&self) -> u64 {
        self.counters.turns.load(Ordering::Relaxed)
    }

    /// Whether the thread is in its wait, or woken from it and not run yet
    /// (tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.counters.waiting.load(Ordering::SeqCst)
    }

    /// The publications the thread pushed (tests).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    #[must_use]
    pub fn pushes(&self) -> u64 {
        self.counters.pushes.load(Ordering::Relaxed)
    }
}

impl<S: RowSpec> Drop for Worker<S> {
    /// Ask the thread to end; do not wait.
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.control.signal_stop();
        }
    }
}

impl<S: RowSpec> std::fmt::Debug for Worker<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}
