//! The UI's commands to the worker: latest-wins slots, one for the sort and
//! one for the query, and the generation the worker checks mid-work.
//!
//! - **Sort:** packed in an `AtomicU32` with a present bit; the worker
//!   swaps it out.
//! - **Query:** a pending command, `Option<Option<Query>>`, behind a
//!   `kui_sync::Lock` (a UI handler blocked on it lends the worker its
//!   priority). The outer `Option` is "a new command"; `Some(None)` clears
//!   the query. The worker only takes it out under the lock; a handler that
//!   replaces an unread command drops the old one after the lock.
//! - **Order:** a handler stores its slot, then bumps the generation, then
//!   nudges (the caller's nudge, past this module). The worker notes the
//!   generation, then reads both slots, on every turn ([`Reader::begin`]);
//!   mid-work it compares the generation and, only when it moved, looks at
//!   the slots ([`Reader::check`]); before a push it compares it once more
//!   ([`Reader::newer`]). A store is seen whenever its bump is.

// A pending query command is `Option<Option<Query>>`: the outer `Option`
// is "a new command", the inner the query it sets (`None` clears it).
#![allow(clippy::option_option)]

use kui_sync::Lock;

use crate::engine::Go;
use crate::spec::SortSpec;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// The sort slot's present bit.
const PRESENT: u32 = 1 << 31;

/// The two command slots, the generation and the stop flag.
pub(crate) struct Commands<Q> {
    sort: AtomicU32,
    query: Lock<Option<Option<Q>>>,
    generation: AtomicU64,
    stop: AtomicBool,
}

impl<Q> Commands<Q> {
    pub(crate) const fn new() -> Self {
        Self {
            sort: AtomicU32::new(0),
            query: Lock::new(None),
            generation: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        }
    }

    /// A handler's sort command: store it, then bump the generation.
    pub(crate) fn sort_by(&self, sort: SortSpec) {
        self.sort.store(PRESENT | sort.pack(), Ordering::SeqCst);
        step(Step::Stored);
        self.generation.fetch_add(1, Ordering::SeqCst);
        step(Step::Bumped);
    }

    /// A handler's query command: store it (`None` clears the query), then
    /// bump the generation. Returns the unread command it displaced, for
    /// the caller to drop past the lock.
    #[must_use]
    pub(crate) fn set_query(&self, query: Option<Q>) -> Option<Option<Q>> {
        let displaced = self.query.lock().replace(query);
        step(Step::Stored);
        self.generation.fetch_add(1, Ordering::SeqCst);
        step(Step::Bumped);
        displaced
    }

    /// Ask the worker to end.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether the worker was asked to end.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn take_sort(&self) -> Option<SortSpec> {
        let bits = self.sort.swap(0, Ordering::SeqCst);
        (bits & PRESENT != 0).then(|| SortSpec::unpack(bits))
    }

    fn take_query(&self) -> Option<Option<Q>> {
        self.query.lock().take()
    }

    /// Whether a sort other than `had` (packed) waits.
    fn sort_pending(&self, had: u32) -> bool {
        let bits = self.sort.load(Ordering::SeqCst);
        bits & PRESENT != 0 && bits != PRESENT | had
    }

    fn query_pending(&self) -> bool {
        self.query.lock().is_some()
    }
}

/// The worker's side: the generation it last acted on, and the sort it last
/// took.
#[derive(Debug)]
pub(crate) struct Reader {
    seen: u64,
    /// The last sort taken, packed: a command for the same one cancels
    /// nothing.
    sort: u32,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            seen: 0,
            sort: SortSpec::KEYS.pack(),
        }
    }
}

impl Reader {
    /// At the top of a turn: note the generation, then take both slots.
    pub(crate) fn begin<Q>(
        &mut self,
        commands: &Commands<Q>,
    ) -> (Option<SortSpec>, Option<Option<Q>>) {
        self.seen = commands.generation();
        let sort = commands.take_sort();
        if let Some(sort) = sort {
            self.sort = sort.pack();
        }
        (sort, commands.take_query())
    }

    /// Mid-work: what newer command waits, if the generation moved since
    /// [`Self::begin`] (or since a look that found nothing).
    pub(crate) fn check<Q>(&mut self, commands: &Commands<Q>) -> Go {
        if commands.stopped() {
            return Go::Stop;
        }
        let generation = commands.generation();
        if generation == self.seen {
            return Go::On;
        }
        match (commands.sort_pending(self.sort), commands.query_pending()) {
            (true, true) => Go::Both,
            (true, false) => Go::Sort,
            (false, true) => Go::Query,
            (false, false) => {
                // Nothing new: both slots were read at the turn's start (or
                // the sort is the one in hand).
                self.seen = generation;
                Go::On
            }
        }
    }

    /// Before a push: whether a command came since the work began.
    pub(crate) fn newer<Q>(&self, commands: &Commands<Q>) -> bool {
        commands.generation() != self.seen
    }
}

/// A point inside a handler (the tests' interleavings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The handler stored its slot.
    Stored,
    /// The handler bumped the generation.
    Bumped,
}

#[cfg(not(test))]
#[inline]
const fn step(_: Step) {}

#[cfg(test)]
fn step(at: Step) {
    tests::HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(at);
        }
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::{Commands, Reader, Step};
    use crate::engine::Go;
    use crate::spec::SortSpec;

    /// A test's look at the handler between its steps.
    type Hook = Option<Box<dyn FnMut(Step)>>;

    thread_local! {
        /// Called at each [`Step`] of a handler on this thread.
        pub(super) static HOOK: RefCell<Hook> = const { RefCell::new(None) };
    }

    fn hooked(hook: impl FnMut(Step) + 'static, run: impl FnOnce()) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        run();
        HOOK.with(|h| *h.borrow_mut() = None);
    }

    /// Where the worker reads, relative to the handler.
    #[derive(Clone, Copy, Debug)]
    enum At {
        Before,
        Step(Step),
        After,
    }

    const POINTS: [At; 4] = [
        At::Before,
        At::Step(Step::Stored),
        At::Step(Step::Bumped),
        At::After,
    ];

    /// What the worker did with the commands over one scripted turn: the
    /// sort and query it ended up with before it pushed.
    struct Worker {
        reader: Reader,
        sort: SortSpec,
        query: Option<u32>,
        restarts: u32,
    }

    impl Worker {
        fn begin(&mut self, commands: &Commands<u32>) {
            let (sort, query) = self.reader.begin(commands);
            if let Some(sort) = sort {
                self.sort = sort;
            }
            if let Some(query) = query {
                self.query = query;
            }
        }

        /// A mid-work check; a sort or a query waiting restarts the turn.
        fn check(&mut self, commands: &Commands<u32>) {
            if matches!(self.reader.check(commands), Go::Sort | Go::Query | Go::Both) {
                self.restarts += 1;
                self.begin(commands);
            }
        }

        /// The push: first read again if a command came since.
        fn push(&mut self, commands: &Commands<u32>) -> (SortSpec, Option<u32>) {
            if self.reader.newer(commands) {
                self.begin(commands);
            }
            (self.sort, self.query)
        }
    }

    /// `sort_by` and `set_query` interleaved with the worker's reads
    /// at every point of the handler (its turn start, a mid-work check);
    /// the publication the worker pushes after the handler returned carries
    /// the command, whatever the point. `set_query(Some)` then
    /// `set_query(None)` before the worker looks gives an unfiltered
    /// publication.
    #[test]
    fn commands_never_missed() {
        let old = SortSpec::asc(1);
        let new = SortSpec::desc(2);
        for at in POINTS {
            for read in ["begin", "check"] {
                for command in ["sort", "query"] {
                    let commands = std::rc::Rc::new(Commands::<u32>::new());
                    let worker = std::rc::Rc::new(RefCell::new(Worker {
                        reader: Reader::default(),
                        sort: old,
                        query: Some(5),
                        restarts: 0,
                    }));
                    worker.borrow_mut().begin(&commands);
                    let read_now = {
                        let (commands, worker) = (commands.clone(), worker.clone());
                        move || {
                            let mut worker = worker.borrow_mut();
                            if read == "begin" {
                                worker.begin(&commands);
                            } else {
                                worker.check(&commands);
                            }
                        }
                    };
                    if matches!(at, At::Before) {
                        read_now();
                    }
                    let handler = {
                        let commands = commands.clone();
                        move || {
                            if command == "sort" {
                                commands.sort_by(new);
                            } else {
                                let _ = commands.set_query(Some(9));
                            }
                        }
                    };
                    let mut read_once = Some(read_now.clone());
                    hooked(
                        move |step| {
                            if matches!(at, At::Step(s) if s == step)
                                && let Some(read) = read_once.take()
                            {
                                read();
                            }
                        },
                        handler,
                    );
                    if matches!(at, At::After) {
                        read_now();
                    }
                    // The rest of the work: one more check, then the push.
                    worker.borrow_mut().check(&commands);
                    let pushed = worker.borrow_mut().push(&commands);
                    let want = if command == "sort" {
                        (new, Some(5))
                    } else {
                        (old, Some(9))
                    };
                    assert_eq!(pushed, want, "{command} read by {read} at {at:?}");
                }
            }
        }
        // A query set and cleared before the worker looks: unfiltered.
        let commands = Commands::<u32>::new();
        let mut worker = Worker {
            reader: Reader::default(),
            sort: old,
            query: Some(5),
            restarts: 0,
        };
        worker.begin(&commands);
        let _ = commands.set_query(Some(9));
        let _ = commands.set_query(None);
        worker.check(&commands);
        assert_eq!(worker.push(&commands), (old, None));
        assert_eq!(worker.restarts, 1, "the query restarted the work");
        // A sort, then a query, before the worker looks: both land.
        commands.sort_by(new);
        let _ = commands.set_query(Some(3));
        assert_eq!(worker.reader.check(&commands), Go::Both);
        worker.check(&commands);
        assert_eq!(worker.push(&commands), (new, Some(3)));
        // The sort in hand again: nothing to cancel.
        let restarts = worker.restarts;
        commands.sort_by(new);
        worker.check(&commands);
        assert_eq!(worker.restarts, restarts, "the same sort restarts nothing");
        assert_eq!(worker.push(&commands), (new, Some(3)));
    }
}
