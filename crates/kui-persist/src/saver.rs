//! The save thread: one per process, made with the first store that saves,
//! parked while every store is clean. It saves each store when its quiet
//! period or its ceiling comes, retries a failed save, and runs flushes.

use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crate::fs;
use crate::store::{Flushed, SaveError};

/// What the save thread needs of a store, whatever its type.
pub(crate) trait Job: Send + Sync {
    /// When the store next wants a save.
    fn due(&self, now: Tick, mode: Mode) -> Due;
    /// Saves it now.
    fn save(&self) -> Outcome;
    /// Why the store holds a change it has not saved, if it does and a save
    /// failed or was refused.
    fn unsaved(&self) -> Option<SaveError>;
    /// Its folder.
    fn dir(&self) -> &Path;
    /// Whether a flush of this store is waiting.
    fn wants_flush(&self) -> bool;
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
/// every store returns at once while it is 0 and no sync is owed.
pub(crate) static DIRTY_STORES: AtomicUsize = AtomicUsize::new(0);

struct Saver {
    thread: Thread,
    state: Mutex<State>,
    /// Signals a finished flush.
    flushed: Condvar,
}

#[derive(Default)]
struct State {
    jobs: Vec<Weak<dyn Job>>,
    /// Flush requests made, and the last one a pass finished.
    requested: u64,
    done: u64,
    /// The finished pass's answer, for a flush of every store.
    answer: Option<Flushed>,
    flush_all: bool,
    soon: bool,
}

static SAVER: OnceLock<Saver> = OnceLock::new();

/// The function the thread runs first, if the app set one.
static HOOK: Mutex<Option<fn()>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets a function for the save thread to run first, on itself.
///
/// KUI's app layer passes one that sets the thread's scheduling class.
/// `false` once the thread exists (it is made when the first store that
/// saves opens), and then the hook is not set.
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
    lock(&saver.state).jobs.push(job);
    Ok(())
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
            if let Some(first) = first {
                first();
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

/// Saves every change now, skipping the quiet periods (not the writes).
pub fn save_all_soon() {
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
/// [`Flushed::Clean`] at once when nothing is unsaved; [`Flushed::Saved`]
/// when it wrote; [`Flushed::Failed`] with the first save that failed or was
/// refused; [`Flushed::TimedOut`] past `within`, and then each file holds
/// its last good save.
pub fn flush_all(within: Duration) -> Flushed {
    if DIRTY_STORES.load(Ordering::Acquire) == 0 && !owes_any() {
        return Flushed::Clean;
    }
    match flush(within, true) {
        Some(answer) => answer,
        None => Flushed::TimedOut,
    }
}

/// Asks for a flush pass and waits for it, at most `within`. `all`: every
/// store; else only those whose own flush is wanted. `None` past `within`.
pub(crate) fn flush(within: Duration, all: bool) -> Option<Flushed> {
    let Some(saver) = SAVER.get() else {
        return Some(Flushed::Clean);
    };
    let deadline = Instant::now() + within;
    let mut state = lock(&saver.state);
    state.requested += 1;
    state.flush_all |= all;
    let wanted = state.requested;
    saver.thread.unpark();
    while state.done < wanted {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        state = saver
            .flushed
            .wait_timeout(state, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    Some(state.answer.unwrap_or(Flushed::Clean))
}

fn run(saver: &Saver) {
    let mut jobs: Vec<Arc<dyn Job>> = Vec::new();
    let mut done = 0;
    loop {
        let (wanted, flush_all, soon) = {
            let mut state = lock(&saver.state);
            state.jobs.retain(|job| job.strong_count() > 0);
            jobs.extend(state.jobs.iter().filter_map(Weak::upgrade));
            let taken = (state.requested, state.flush_all, state.soon);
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
        for job in &jobs {
            if job.due(now(), mode) == Due::Now {
                // A panic here (a bug: each save already contains the app's
                // code) must not end the thread for every store.
                let outcome = panic::catch_unwind(AssertUnwindSafe(|| job.save()));
                answer.add(outcome.unwrap_or(Outcome::Failed(SaveError::Interrupted)));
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
            if let Err(e) = settle_owed(&wanted_dirs, mode.flush_all) {
                answer.fail(e);
            }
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
            state.answer = Some(answer.flushed());
            saver.flushed.notify_all();
        }
        // The next wake, from every store as it stands after the pass (so a
        // change made while it ran is seen).
        let mut next: Option<Tick> = None;
        for job in &jobs {
            let when = match job.due(now(), Mode::default()) {
                Due::Idle => continue,
                Due::Now => 0,
                Due::At(when) => when,
            };
            next = Some(next.map_or(when, |n| n.min(when)));
        }
        // Each pass holds its stores only while it runs.
        jobs.clear();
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
            Outcome::Clean | Outcome::Unchanged => {}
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
/// or renamed with a folder sync that failed.
struct Owed {
    dir: PathBuf,
    /// The last file a barrier save wrote there, for the full sync.
    last: Option<PathBuf>,
    /// Why the last flush could not settle it.
    failed: Option<std::io::ErrorKind>,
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
            });
            owed.last_mut().expect("just pushed")
        }
    };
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
/// files too), then the folder's sync. A folder whose sync fails stays
/// owed; one that is gone owes nothing.
fn settle_owed(dirs: &[&Path], all: bool) -> Result<(), SaveError> {
    let owed = {
        let mut owed = lock(&OWED);
        let (taken, left) = std::mem::take(&mut *owed)
            .into_iter()
            .partition(|o| all || dirs.contains(&o.dir.as_path()));
        *owed = left;
        taken
    };
    let mut failed = None;
    let mut kept: Vec<Owed> = Vec::new();
    for entry in owed {
        let synced = entry
            .last
            .as_deref()
            .map_or(Ok(()), fs::sync_full_at)
            .and_then(|()| fs::sync_folder(&entry.dir));
        match synced {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                failed.get_or_insert(SaveError::Io(e.kind()));
                kept.push(Owed {
                    failed: Some(e.kind()),
                    ..entry
                });
            }
            _ => {}
        }
    }
    if !kept.is_empty() {
        let mut owed = lock(&OWED);
        for entry in kept {
            if !owed.iter().any(|o| o.dir == entry.dir) {
                owed.push(entry);
            }
        }
    }
    failed.map_or(Ok(()), Err)
}
