//! The save thread: one per process, made with the first store that saves,
//! parked while every store is clean. It saves each store when its quiet
//! period or its ceiling comes, retries a failed save, and runs flushes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crate::store::{Flushed, ReadOnly, SaveError};
use crate::{caught, fs};

/// What the save thread needs of a store, whatever its type.
pub(crate) trait Job: Send + Sync {
    /// When the store next wants a save.
    fn due(&self, now: Tick, mode: Mode) -> Due;
    /// Saves it now, or [`Outcome::Busy`] while another thread holds its
    /// value: the thread never waits on a value's lock.
    fn save(&self) -> Outcome;
    /// Why the store holds a change it has not saved, if it does and a save
    /// failed or was refused.
    fn unsaved(&self) -> Option<SaveError>;
    /// Its folder.
    fn dir(&self) -> &Path;
    /// Its file.
    fn file(&self) -> &Path;
    /// Whether a flush of this store is waiting.
    fn wants_flush(&self) -> bool;
    /// `save_all_soon` reached the store while another thread held its
    /// value: it saves at its next try, its quiet period skipped.
    fn carry_soon(&self);
    /// A pass found its value held by another thread: how long until the
    /// thread tries it again. Doubles with each such pass, from
    /// [`BUSY_FIRST`] up to its ceiling (never under [`BUSY_FLOOR`]); an
    /// attempt that gets the value starts it over.
    fn backoff(&self) -> Duration;
    /// For a store whose last handle dropped: closes it once its change is
    /// saved, or given up (`give_up`, or a save refused for good). A change
    /// given up is in the lost list ([`lose`]) before the store leaves the
    /// count of unsaved stores.
    fn try_close(&self, give_up: bool) -> Closed;
}

/// Whether a store handed over by its last handle is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// Not yet: its change is still to be saved.
    No,
    /// Closed: its change saved, or given up and listed for the next flush
    /// of every store.
    Yes,
}

/// A time on the process's clock, in nanoseconds from its start; never 0,
/// which stands for "none".
pub(crate) type Tick = u64;

/// Now, on the process's clock.
pub(crate) fn now() -> Tick {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX - 1) + 1
}

pub(crate) fn ticks(d: Duration) -> Tick {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// When a store wants a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    /// Not until it changes (clean, or blocked until its next change).
    Idle,
    Now,
    At(Tick),
}

impl Due {
    pub(crate) const fn at(when: Tick, now: Tick) -> Self {
        if when <= now {
            Self::Now
        } else {
            Self::At(when)
        }
    }
}

/// What the save thread is doing this pass.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Mode {
    /// A flush pass: a store whose own flush is wanted saves now, a failed
    /// save included.
    pub(crate) flushing: bool,
    /// A flush of every store: each one saves now, as above.
    pub(crate) flush_all: bool,
    /// `save_all_soon`: skip the quiet period.
    pub(crate) soon: bool,
}

/// What one save did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Nothing had changed.
    Clean,
    /// The value serialized to the bytes already in the file: no write.
    Unchanged,
    Saved(Written),
    Failed(SaveError),
    /// Another thread holds the value; tried again shortly.
    Busy,
}

/// How a save that wrote ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Written {
    Durable,
    /// In order only (a barrier save): the next flush makes it durable.
    Ordered,
    /// The folder's sync failed after the rename; the next flush retries it.
    FolderNotSynced(std::io::ErrorKind),
}

/// Stores that hold a change the save thread has not written; a flush of
/// every store returns at once while it is 0 and no sync is owed, and
/// [`save_all_soon`] while it is 0. Kept by a store's change mark
/// (`mark.rs`): never below the stores unsaved, and above it only while a
/// step is under way.
pub(crate) static DIRTY_STORES: AtomicUsize = AtomicUsize::new(0);

struct Saver {
    thread: Thread,
    state: Mutex<State>,
    /// Signals a finished flush.
    flushed: Condvar,
}

#[derive(Default)]
struct State {
    /// The stores that save. An open adds its own and drops those of
    /// stores that are gone ([`enlist`]); each pass drops those too.
    jobs: Vec<Weak<dyn Job>>,
    /// Stores whose last handle dropped with a change unsaved, kept alive
    /// until they close.
    closing: Vec<Arc<dyn Job>>,
    /// Files of closing stores an open is waiting on, with the open's
    /// request: given up if a pass that began after the open asked tries
    /// their save and it fails, while the open still waits (an open that
    /// stops waiting takes its entry back).
    give_up: Vec<(PathBuf, u64)>,
    /// Flush requests made, and the last one a pass finished.
    requested: u64,
    done: u64,
    /// The last flush-every-store pass's answer, with the request it served
    /// up to.
    all_answer: Option<(u64, Pass)>,
    flush_all: bool,
    soon: bool,
}

static SAVER: OnceLock<Saver> = OnceLock::new();

/// How long a flush pass waits, polling, for a store whose value another
/// thread holds (a writer mid-`update`) before it answers without it; and
/// how often it looks.
const BUSY_BOUND: Duration = Duration::from_millis(20);
const BUSY_POLL: Duration = Duration::from_millis(1);
/// How soon a timed pass tries such a store again, doubling while its
/// writer holds it, up to the store's ceiling: a writer wedged in an
/// `update` costs one wake per ceiling. Each store backs off on its own,
/// so one held for long never delays another found busy once.
pub(crate) const BUSY_FIRST: Duration = Duration::from_millis(1);
/// The backoff's cap is never lower than this, whatever the ceiling (a
/// store whose ceiling is 0 would otherwise be tried a thousand times a
/// second while held).
pub(crate) const BUSY_FLOOR: Duration = Duration::from_millis(64);

/// What a flush pass tells its waiters.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pass {
    /// For a flush of every store: the pass's answer.
    pub(crate) answer: Flushed,
    /// A store's value was held by another thread past the pass's short
    /// wait: it is not saved yet, and a waiter with time left asks again.
    pub(crate) busy: bool,
    /// The pass wrote (or made earlier saves durable), whatever else it
    /// answered.
    pub(crate) wrote: bool,
}

/// Changes given up when their store closed, for the next [`flush_all`] to
/// report.
static LOST: Mutex<Vec<(PathBuf, SaveError)>> = Mutex::new(Vec::new());

/// Lists `file`'s change, given up as its store closes, for the next
/// [`flush_all`] to report. The store calls it before it leaves the count
/// of unsaved stores ([`DIRTY_STORES`]): a flush reads the count first and
/// this list after, so it never finds the count at 0 and the list empty
/// while a change is being given up.
pub(crate) fn lose(file: &Path, error: SaveError) {
    lock(&LOST).push((file.to_path_buf(), error));
}

/// The function the thread runs first, if the app set one.
static HOOK: Mutex<Option<fn()>> = Mutex::new(None);

/// The first read-only store that was changed: its changes are never
/// saved, and every [`flush_all`] says so.
static READ_ONLY_CHANGED: OnceLock<ReadOnly> = OnceLock::new();

/// A read-only store was changed (the first change of each such store).
pub(crate) fn read_only_changed(why: ReadOnly) {
    let _ = READ_ONLY_CHANGED.set(why);
}

/// The passes the save thread has run: each one is a wake.
#[cfg(any(test, feature = "testing"))]
static PASSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many passes the save thread has run in this process (each one a
/// wake), for tests that prove an idle app costs nothing. Built with the
/// `testing` feature only.
#[cfg(any(test, feature = "testing"))]
pub fn save_thread_passes() -> u64 {
    PASSES.load(Ordering::Relaxed)
}

thread_local! {
    /// Set on the save thread, first thing.
    static SAVE_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the caller is the save thread: a flush or an open's wait called
/// from it (from a pull, a hook, or an app's `Drop`) could only wait for
/// itself.
fn on_save_thread() -> bool {
    SAVE_THREAD.with(std::cell::Cell::get)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets a function for the save thread to run first, on itself.
///
/// KUI's app layer passes one that sets the thread's scheduling class.
/// `false` once the thread exists (it is made when the first store that
/// saves opens), and then the hook is not set. The hook runs before the
/// thread serves any store: it must not open, flush or wait on one.
pub fn set_thread_hook(hook: fn()) -> bool {
    let mut slot = lock(&HOOK);
    if SAVER.get().is_some() {
        return false;
    }
    *slot = Some(hook);
    true
}

/// Hands a store that saves to the save thread, making the thread first if
/// this is the process's first such store.
pub(crate) fn register(job: Weak<dyn Job>) -> std::io::Result<()> {
    let saver = match SAVER.get() {
        Some(saver) => saver,
        None => start()?,
    };
    enlist(&mut lock(&saver.state).jobs, job);
    Ok(())
}

/// Adds `job` to the save thread's list, first dropping the entries of
/// stores that are gone. A pass drops them too, but the thread runs none
/// while every store is clean: without this, each store that opens and
/// closes clean would leave its entry until the next save, with the
/// store's own block, which an entry keeps (not its value: the close
/// drops that), and the list would grow with the opens. Live entries keep
/// their order.
pub(crate) fn enlist(jobs: &mut Vec<Weak<dyn Job>>, job: Weak<dyn Job>) {
    jobs.retain(|entry| entry.strong_count() > 0);
    jobs.push(job);
}

fn start() -> std::io::Result<&'static Saver> {
    // The hook's lock is held while the thread is made, so a late
    // `set_thread_hook` cannot slip in after the thread read it.
    let hook = lock(&HOOK);
    if let Some(saver) = SAVER.get() {
        return Ok(saver);
    }
    let first = *hook;
    let handle = thread::Builder::new()
        .name("kui-persist".to_owned())
        .spawn(move || {
            SAVE_THREAD.with(|on| on.set(true));
            // A hook that panics must not take every store's saves with it.
            if let Some(first) = first {
                let _ = caught(first);
            }
            // Made before the thread was, so `run` always finds it.
            let saver = loop {
                if let Some(saver) = SAVER.get() {
                    break saver;
                }
                thread::park();
            };
            run(saver);
        })?;
    let saver = SAVER.get_or_init(|| Saver {
        thread: handle.thread().clone(),
        state: Mutex::new(State::default()),
        flushed: Condvar::new(),
    });
    saver.thread.unpark();
    drop(hook);
    Ok(saver)
}

/// Wakes the save thread: a store had its first change since its last
/// save began.
pub(crate) fn wake() {
    if let Some(saver) = SAVER.get() {
        saver.thread.unpark();
    }
}

/// Hands over a store whose last handle dropped with a change unsaved (or a
/// save under way): the thread saves it at once, then closes it. The
/// hand-over asks for a flush pass, so a change whose retries were spent
/// (a disk that was full) is tried again now, not at the next flush.
pub(crate) fn close_later(job: Arc<dyn Job>) {
    // A store that saves made the thread, so it exists.
    let Some(saver) = SAVER.get() else {
        // Closed for good: a change given up is listed by the close.
        let _ = job.try_close(true);
        return;
    };
    let mut state = lock(&saver.state);
    state.closing.push(job);
    state.requested += 1;
    drop(state);
    saver.thread.unpark();
}

/// Waits, at most `within`, for a closing store of `file` to close: a pass
/// saves it now and gives its change up if that save fails. Nothing to wait
/// for when no such store is closing, or on the save thread itself.
pub(crate) fn await_close(file: &Path, within: Duration) {
    let Some(saver) = SAVER.get() else {
        return;
    };
    if on_save_thread() {
        return;
    }
    let Some(wanted) = ask_close(file) else {
        return;
    };
    let served = wait_for(saver, lock(&saver.state), wanted, within).is_some();
    // Takes the entry back. Still there after a pass ran only when that
    // pass did not try the store (it was handed over during the pass).
    if !withdraw(file, wanted) && !served {
        // A pass took the entry up before the open stopped waiting: it is
        // closing the store now, its change saved or given up. Waits for
        // that pass, so the open finds the name free.
        let _ = wait_for(saver, lock(&saver.state), wanted, within);
    }
}

/// An open waits on the closing store of `file`: asks for a pass that
/// saves it now and gives its change up if that save fails. The request to
/// wait for (it names the open's entry), or `None` when no such store is
/// closing.
pub(crate) fn ask_close(file: &Path) -> Option<u64> {
    let saver = SAVER.get()?;
    let mut state = lock(&saver.state);
    if !state.closing.iter().any(|job| job.file() == file) {
        return None;
    }
    state.requested += 1;
    let wanted = state.requested;
    state.give_up.push((file.to_path_buf(), wanted));
    drop(state);
    saver.thread.unpark();
    Some(wanted)
}

/// The open that asked with request `wanted` stopped waiting: takes its
/// entry back, so no pass gives the change up for it. `false` when a pass
/// already took the entry up.
pub(crate) fn withdraw(file: &Path, wanted: u64) -> bool {
    let Some(saver) = SAVER.get() else {
        return false;
    };
    let mut state = lock(&saver.state);
    let Some(i) = state
        .give_up
        .iter()
        .position(|(f, w)| *w == wanted && f == file)
    else {
        return false;
    };
    state.give_up.swap_remove(i);
    true
}

/// Saves every change now, skipping the quiet periods (not the writes).
///
/// While no store holds an unsaved change it returns at once: one atomic
/// load, no lock, and no wake of the save thread.
pub fn save_all_soon() {
    // A store going dirty on another thread at this moment may still read
    // as clean here. Its first change wakes the save thread itself (after
    // the count goes up), so skipping the nudge then costs only the skip of
    // that change's quiet period: it saves when the period ends. A change
    // the calling thread made before the call is always counted.
    if DIRTY_STORES.load(Ordering::Acquire) == 0 {
        return;
    }
    if let Some(saver) = SAVER.get() {
        lock(&saver.state).soon = true;
        saver.thread.unpark();
    }
}

/// Flushes every open store in the process, waiting at most `within`.
///
/// Saves each change now (a failed save is tried again), waits for a save
/// already running, then makes ordering-only saves durable with one full
/// sync. It takes no store's lock, so a thread stuck inside a store's
/// `update` cannot hold it past `within`.
///
/// A process calls it before it exits (KUI's app layer does, at every end
/// of a run, with kui-app's `session` feature): the save thread is never
/// joined, so a change still unsaved when `main` returns, a dropped store's
/// included, is lost.
///
/// [`Flushed::Clean`] at once when nothing is unsaved; [`Flushed::Saved`]
/// when it wrote or made earlier saves durable; [`Flushed::Failed`] with the
/// first save that failed or was refused, else a change given up when its
/// store closed since the last such flush (reported once), else
/// [`SaveError::ReadOnly`] once any read-only store was changed (for the
/// rest of the run: those changes are never saved);
/// [`Flushed::TimedOut`] past `within`, and then each file holds its last
/// good save. Called on the save thread (from a pull or the thread's hook),
/// [`Flushed::TimedOut`] at once: the thread cannot wait for itself.
pub fn flush_all(within: Duration) -> Flushed {
    let read_only = READ_ONLY_CHANGED
        .get()
        .map(|why| Flushed::Failed(SaveError::ReadOnly(*why)));
    if DIRTY_STORES.load(Ordering::Acquire) == 0 && !owes_any() && lock(&LOST).is_empty() {
        return read_only.unwrap_or(Flushed::Clean);
    }
    let deadline = Instant::now().checked_add(within);
    let mut wrote = false;
    let answer = loop {
        let Some(pass) = flush(left(deadline), true) else {
            return Flushed::TimedOut;
        };
        // A pass that wrote and also failed or found a store busy still
        // wrote: a later clean pass answers Saved.
        wrote |= pass.wrote;
        // A store's value was held by another thread: ask again while time
        // is left (each such pass waits a little for it). Each pass reads
        // every store's failure afresh, so the last one's stands.
        if !pass.busy {
            break match pass.answer {
                Flushed::Clean if wrote => Flushed::Saved,
                answer => answer,
            };
        }
    };
    // A change given up when its store closed: reported once, to this
    // caller, and kept for the next call while another failure is the
    // answer.
    let mut lost = lock(&LOST);
    match answer {
        Flushed::Failed(_) => answer,
        _ if !lost.is_empty() => Flushed::Failed(lost.remove(0).1),
        _ => read_only.unwrap_or(answer),
    }
}

/// The time left until `deadline`; no deadline is no bound.
pub(crate) fn left(deadline: Option<Instant>) -> Duration {
    deadline.map_or(Duration::MAX, |d| {
        d.saturating_duration_since(Instant::now())
    })
}

/// Asks for a flush pass and waits for it, at most `within`. `all`: every
/// store; else only those whose own flush is wanted. `None` past `within`,
/// and at once on the save thread, which cannot wait for its own pass.
pub(crate) fn flush(within: Duration, all: bool) -> Option<Pass> {
    let clean = Pass {
        answer: Flushed::Clean,
        busy: false,
        wrote: false,
    };
    let Some(saver) = SAVER.get() else {
        return Some(clean);
    };
    if on_save_thread() {
        return None;
    }
    let mut state = lock(&saver.state);
    state.requested += 1;
    state.flush_all |= all;
    let wanted = state.requested;
    saver.thread.unpark();
    let state = wait_for(saver, state, wanted, within)?;
    // The pass that served this request ran for every store (the request
    // and its flag were taken together); a later one may have answered
    // since, and covers it too.
    Some(match state.all_answer {
        Some((served, pass)) if all && served >= wanted => pass,
        _ => clean,
    })
}

/// Waits until a pass has finished the request `wanted`, at most `within`
/// (no bound if `within` is too long to add to now). `None` past it.
fn wait_for<'a>(
    saver: &'a Saver,
    mut state: MutexGuard<'a, State>,
    wanted: u64,
    within: Duration,
) -> Option<MutexGuard<'a, State>> {
    let deadline = Instant::now().checked_add(within);
    while state.done < wanted {
        state = match deadline {
            None => saver
                .flushed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return None;
                }
                saver
                    .flushed
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
    }
    Some(state)
}

fn run(saver: &Saver) {
    let mut jobs: Vec<Arc<dyn Job>> = Vec::new();
    // The stores this pass tried to save, by index.
    let mut tried: Vec<usize> = Vec::new();
    let mut done = 0;
    loop {
        #[cfg(any(test, feature = "testing"))]
        PASSES.fetch_add(1, Ordering::Relaxed);
        tried.clear();
        let (wanted, flush_all, soon, waiting, closing) = {
            let mut state = lock(&saver.state);
            state.jobs.retain(|job| job.strong_count() > 0);
            jobs.extend(state.jobs.iter().filter_map(Weak::upgrade));
            // The opens waiting when the pass began, and the stores closing
            // then: a store this pass saves and fails is given up for them
            // if it was closing already (no change can come after its try)
            // and they still wait.
            let closing: Vec<*const ()> = state
                .closing
                .iter()
                .map(|job| Arc::as_ptr(job).cast())
                .collect();
            let taken = (
                state.requested,
                state.flush_all,
                state.soon,
                state.give_up.clone(),
                closing,
            );
            state.flush_all = false;
            state.soon = false;
            taken
        };
        let flushing = wanted > done;
        let mode = Mode {
            flushing,
            flush_all: flush_all && flushing,
            soon,
        };
        let mut answer = Answer::default();
        // Stores whose value another thread holds, by index: the thread
        // never waits on a value's lock, so one writer stuck in its `update`
        // holds up no other store. A flush waits a little for them, polling.
        let mut busy: Vec<usize> = Vec::new();
        for (i, job) in jobs.iter().enumerate() {
            if job.due(now(), mode) == Due::Now {
                tried.push(i);
                match save(job.as_ref()) {
                    Outcome::Busy => busy.push(i),
                    outcome => answer.add(outcome),
                }
            }
        }
        // Only the stores a flush asked for are waited for; the others go
        // to the timed retry.
        let wanted_busy = |i: &usize| mode.flush_all || jobs[*i].wants_flush();
        if flushing {
            poll_busy(&jobs, &mut busy, wanted_busy, &mut answer);
        }
        // `save_all_soon` reached a store whose value was held: that store,
        // and only it, saves at its next try.
        if soon {
            for &i in &busy {
                jobs[i].carry_soon();
            }
        }
        if flushing {
            // Only the folders a flush asked for: another store's ordered
            // saves stay ordered until its own flush.
            let wanted_dirs: Vec<&Path> = jobs
                .iter()
                .filter(|job| mode.flush_all || job.wants_flush())
                .map(|job| job.dir())
                .collect();
            match settle_owed(&wanted_dirs, mode.flush_all) {
                Ok(settled) => answer.wrote |= settled,
                Err(e) => answer.fail(e),
            }
        }
        // A store still busy, or not yet closing when the pass began (handed
        // over, or changed after its try), was not tried for its close.
        close_done(saver, &waiting, |job| {
            let at = Arc::as_ptr(job).cast::<()>();
            closing.contains(&at)
                && tried
                    .iter()
                    .any(|&i| !busy.contains(&i) && Arc::as_ptr(&jobs[i]).cast::<()>() == at)
        });
        if flushing {
            if mode.flush_all {
                for job in &jobs {
                    if let Some(e) = job.unsaved() {
                        answer.fail(e);
                    }
                }
            }
            done = wanted;
            let mut state = lock(&saver.state);
            state.done = done;
            // The opens this pass served have their answer: an entry left
            // (its store not tried) must not give up a later store's change.
            state.give_up.retain(|&(_, asked)| asked > done);
            if mode.flush_all {
                let pass = Pass {
                    answer: answer.flushed(),
                    busy: busy.iter().any(wanted_busy),
                    wrote: answer.wrote,
                };
                state.all_answer = Some((wanted, pass));
            }
            saver.flushed.notify_all();
        }
        let next = next_wake(&jobs, &busy);
        // Each pass holds its stores only while it runs. A store whose
        // last handle dropped may be freed here, running the app's `Drop`
        // code: a panic there must not end the thread for every store.
        let _ = caught(|| jobs.clear());
        let asked = {
            let state = lock(&saver.state);
            state.requested > done || state.soon || state.flush_all
        };
        if asked {
            continue;
        }
        match next {
            None => thread::park(),
            Some(when) => {
                let now = now();
                if when > now {
                    thread::park_timeout(Duration::from_nanos(when - now));
                }
            }
        }
    }
}

/// Waits up to [`BUSY_BOUND`], polling, for the busy stores `wanted`
/// picks; each one saved leaves `busy`.
fn poll_busy(
    jobs: &[Arc<dyn Job>],
    busy: &mut Vec<usize>,
    wanted: impl Fn(&usize) -> bool,
    answer: &mut Answer,
) {
    let until = Instant::now() + BUSY_BOUND;
    while busy.iter().any(&wanted) && Instant::now() < until {
        thread::sleep(BUSY_POLL);
        busy.retain(|&i| {
            if !wanted(&i) {
                return true;
            }
            match save(jobs[i].as_ref()) {
                Outcome::Busy => true,
                outcome => {
                    answer.add(outcome);
                    false
                }
            }
        });
    }
}

/// The next wake, from every store as it stands after the pass (so a
/// change made while it ran is seen); a store found busy is tried again
/// after its own backoff.
fn next_wake(jobs: &[Arc<dyn Job>], busy: &[usize]) -> Option<Tick> {
    let mut next: Option<Tick> = None;
    for (i, job) in jobs.iter().enumerate() {
        if busy.contains(&i) {
            continue;
        }
        let when = match job.due(now(), Mode::default()) {
            Due::Idle => continue,
            Due::Now => 0,
            Due::At(when) => when,
        };
        next = Some(next.map_or(when, |n| n.min(when)));
    }
    for &i in busy {
        let when = now().saturating_add(ticks(jobs[i].backoff()));
        next = Some(next.map_or(when, |n| n.min(when)));
    }
    next
}

/// One save on the thread. A panic that escapes the store's own guards (a
/// bug) must not end the thread for every store.
fn save(job: &dyn Job) -> Outcome {
    caught(|| job.save()).unwrap_or(Outcome::Failed(SaveError::Interrupted))
}

/// Closes the closing stores that are done: saved, or given up. A store
/// is given up when its save is refused for good, or when this pass
/// `tried` its save and an open of its file was waiting when the pass
/// began (`waiting`) and still waits now. The entries this pass serves are
/// taken up here, under the state lock, so an open that stops waiting
/// first keeps the change for a later save; an entry whose store this pass
/// did not try stays for its open to take back. Each store stays listed
/// until it is closed, so an open looking for it finds it.
fn close_done(saver: &Saver, waiting: &[(PathBuf, u64)], tried: impl Fn(&Arc<dyn Job>) -> bool) {
    let (closing, give_up) = {
        let mut state = lock(&saver.state);
        let closing = state.closing.clone();
        let mut give_up: Vec<PathBuf> = Vec::new();
        state.give_up.retain(|entry| {
            let file = &entry.0;
            let served = waiting.contains(entry)
                && closing.iter().all(|job| job.file() != file || tried(job));
            if served {
                give_up.push(file.clone());
            }
            !served
        });
        (closing, give_up)
    };
    let mut closed: Vec<*const ()> = Vec::new();
    for job in &closing {
        let give_up = tried(job) && give_up.iter().any(|file| file == job.file());
        if job.try_close(give_up) == Closed::Yes {
            closed.push(Arc::as_ptr(job).cast());
        }
    }
    if !closed.is_empty() {
        lock(&saver.state)
            .closing
            .retain(|job| !closed.contains(&Arc::as_ptr(job).cast()));
    }
    // The last handle of a closed store may be this one: the app's `Drop`
    // code runs here, guarded as on the rest of the thread.
    let _ = caught(move || drop(closing));
}

/// A flush pass's answer.
#[derive(Default)]
struct Answer {
    wrote: bool,
    failed: Option<SaveError>,
}

impl Answer {
    fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Saved(_) => self.wrote = true,
            Outcome::Failed(e) => self.fail(e),
            Outcome::Clean | Outcome::Unchanged | Outcome::Busy => {}
        }
    }

    fn fail(&mut self, e: SaveError) {
        self.failed.get_or_insert(e);
    }

    fn flushed(&self) -> Flushed {
        match (self.failed, self.wrote) {
            (Some(e), _) => Flushed::Failed(e),
            (None, true) => Flushed::Saved,
            (None, false) => Flushed::Clean,
        }
    }
}

/// Folders whose last saves are not yet durable: written with a barrier,
/// or renamed with a folder sync that failed. An entry stays listed while a
/// flush syncs it, and leaves only once its syncs succeed, so a flush that
/// starts meanwhile never reads "nothing owed" too early.
struct Owed {
    dir: PathBuf,
    /// The last file a barrier save wrote there, for the full sync.
    last: Option<PathBuf>,
    /// Why the last flush could not settle it.
    failed: Option<std::io::ErrorKind>,
    /// Counts the saves that owed it: a sync that began before the latest
    /// one does not settle it.
    owings: u64,
}

static OWED: Mutex<Vec<Owed>> = Mutex::new(Vec::new());

/// A barrier save wrote `file` in `dir`: a full sync and a folder sync are
/// owed there.
pub(crate) fn owe(dir: &Path, file: Option<&Path>) {
    let mut owed = lock(&OWED);
    let entry = match owed.iter().position(|o| o.dir == dir) {
        Some(i) => &mut owed[i],
        None => {
            owed.push(Owed {
                dir: dir.to_path_buf(),
                last: None,
                failed: None,
                owings: 0,
            });
            owed.last_mut().expect("just pushed")
        }
    };
    entry.owings += 1;
    if let Some(file) = file {
        entry.last = Some(file.to_path_buf());
    }
}

/// Whether a sync is owed in `dir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Debt {
    None,
    Owed,
    /// The last flush tried to settle it, and failed so.
    Failed(std::io::ErrorKind),
}

/// Whether a sync is owed in `dir`.
pub(crate) fn owed(dir: &Path) -> Debt {
    match lock(&OWED).iter().find(|o| o.dir == dir) {
        None => Debt::None,
        Some(Owed { failed: None, .. }) => Debt::Owed,
        Some(Owed {
            failed: Some(kind), ..
        }) => Debt::Failed(*kind),
    }
}

fn owes_any() -> bool {
    !lock(&OWED).is_empty()
}

/// Makes the owed saves in `dirs` (every folder, if `all`) durable: one
/// full sync of the last file a barrier save wrote in each folder (a full
/// sync flushes the drive's whole cache, so it covers the folder's other
/// files too), then the folder's sync. Each entry stays listed while it is
/// synced: one whose syncs succeed leaves, unless a save owed it again
/// meanwhile; one whose sync fails stays, marked. A folder that is gone
/// owes nothing, and a file that is gone still has its folder synced.
/// `Ok(true)` when it settled any.
fn settle_owed(dirs: &[&Path], all: bool) -> Result<bool, SaveError> {
    let owed: Vec<(PathBuf, Option<PathBuf>, u64)> = lock(&OWED)
        .iter()
        .filter(|o| all || dirs.contains(&o.dir.as_path()))
        .map(|o| (o.dir.clone(), o.last.clone(), o.owings))
        .collect();
    let mut settled = false;
    let mut failed = None;
    for (dir, last, owings) in owed {
        let file = match last.as_deref().map_or(Ok(()), fs::sync_full_at) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
        let synced = file.and_then(|()| match fs::sync_folder(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        });
        let mut owed = lock(&OWED);
        let Some(i) = owed.iter().position(|o| o.dir == dir) else {
            continue;
        };
        match synced {
            Ok(()) => {
                settled = true;
                if owed[i].owings == owings {
                    owed.swap_remove(i);
                } else {
                    // Owed again by a save during the sync (a save on
                    // another thread, which only the tests make today):
                    // that save's own sync is still owed.
                    owed[i].failed = None;
                }
            }
            Err(e) => {
                failed.get_or_insert(SaveError::Io(e.kind()));
                owed[i].failed = Some(e.kind());
            }
        }
    }
    failed.map_or(Ok(settled), Err)
}

/// For each store of `file` that left the count of unsaved stores with a
/// change unsaved: whether that change was listed as lost then, as a flush
/// on another thread could read the two at that instant (the tests).
#[cfg(test)]
static LISTED_WHEN_LEFT: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

/// Notes, for [`listed_when_left`], a store of `file` that left the count
/// of unsaved stores (`left`: it held a change unsaved); `listed`: whether
/// its loss was listed, read right before it left.
#[cfg(test)]
pub(crate) fn note_left(file: &Path, left: bool, listed: bool) {
    if left {
        lock(&LISTED_WHEN_LEFT).push((file.to_path_buf(), listed));
    }
}

/// For each time a store of `file` left the count of unsaved stores with a
/// change unsaved, in order: whether its loss was listed by then.
#[cfg(test)]
pub(crate) fn listed_when_left(file: &Path) -> Vec<bool> {
    lock(&LISTED_WHEN_LEFT)
        .iter()
        .filter(|(left, _)| left == file)
        .map(|&(_, listed)| listed)
        .collect()
}

/// The change given up for `file` when its store closed, if one was and no
/// flush has reported it yet.
#[cfg(test)]
pub(crate) fn lost(file: &Path) -> Option<SaveError> {
    lock(&LOST)
        .iter()
        .find(|(lost, _)| lost == file)
        .map(|(_, e)| *e)
}
