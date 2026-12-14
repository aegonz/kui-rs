//! The process-wide link thread (KUI v2 V1).
//!
//! One thread, `kui-link`, starts, stops and polls every window's
//! [`VsyncSource`] and fires the one-shot deadlines a window's frame loop
//! arms: the pointer late-latch L(k) and every other scheduler `WaitUntil`.
//! tokio's timer rounds each deadline up to a whole millisecond (tokio
//! `runtime/time/source.rs`, `deadline_to_tick`), which is MR-01's pacing
//! error, so the frame path never waits on a tokio timer: the link thread
//! calls the window's [`LinkSink`], and the sink wakes the window.
//!
//! On macOS the display link does not tick from this thread: a
//! `ViewDisplayLink` ticks on the sibling `kui-link-rl` run loop
//! (`LinkRunLoop`), calling the window's [`LinkSink`] directly. `kui-link`
//! only starts, stops and drops such a source, and still fires that
//! window's deadlines.
//!
//! Precision: the thread parks on a condvar, then spins the last
//! [`SPIN_TAIL`] to the earliest due instant with the registry unlocked.
//! macOS timer coalescing stretches a timed wait by a fraction of its length
//! (up to half was measured, at default and at user-interactive QoS), so one
//! wait for the whole lead of a deadline armed a frame ahead can fire it
//! milliseconds late. The park therefore never waits the whole way. It
//! waits the time left before the spin tail divided by `1 + stretch`, then
//! services and parks again for what remains, about two or three wakes per
//! due instant. `stretch` is the largest overshoot fraction recent timed
//! waits showed: it starts at a half, rises at once to any larger overshoot,
//! and decays slowly when the overshoot shrinks. In this module's tests a
//! deadline armed 8 ms ahead fires under a microsecond late at the median,
//! where one full-length wait fired it up to 1.75 ms late. A wait that
//! overshoots by more than the estimate still fires its deadline late by the
//! excess.
//!
//! The spin tail costs up to [`SPIN_TAIL`] of busy CPU per due instant:
//! about 5% of a core at 120 Hz, with a grid tick and an L(k) per frame. A
//! command a handle issues while the thread spins is applied when the spin
//! ends, up to [`SPIN_TAIL`] late, except a deadline: one armed during the
//! spin that is due before the spin's end ends the spin at it, so another
//! window's earlier deadline fires on time.
//!
//! A window may register a [`FrameStartHook`] (F-841: the GPU pre-warm).
//! When its loop arms a deadline as a paced frame's start
//! ([`LinkControl::arm_frame_start`]), the first pass that finds that start
//! [`PREWARM_MAX_LEAD`] or less ahead calls the hook once, with the registry
//! unlocked, and services again before it parks: a park wake, or the pass
//! before the spin tail, which the hook's lead always covers. A pass calls
//! one hook, the earliest marked start's; another window's comes on the
//! next pass. While a hook runs nothing fires, so a deadline that comes due
//! then fires late by the hook's duration.
//!
//! Commands are asynchronous: a [`LinkHandle`] records one and returns, and
//! the thread applies it on its next pass. A disarm does not wake the thread
//! (see [`LinkControl::disarm_deadline`]): a window that goes idle drops its
//! stale deadline without a fire, and without the spin tail unless the
//! disarm lands inside it.
//!
//! A source's `start`, `stop`, `poll` and `set_period`, a polled source's
//! tick and a sink's deadline run on this thread with the registry locked.
//! A sink must only record and notify (the window's `WakeSlot` does);
//! calling a [`LinkHandle`] method from a source or a sink deadlocks. A
//! removed registration is stopped and dropped with the registry unlocked,
//! so a source's or sink's `Drop` may use a [`LinkHandle`]. A panic on the
//! thread aborts the process, as release builds (`panic = "abort"`) do
//! anyway: every window depends on this thread, so it must not die silently.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::{LinkSink, VsyncSource};

#[cfg(target_os = "macos")]
mod cf_loop;
#[cfg(target_os = "macos")]
pub use cf_loop::LinkRunLoop;

/// How long before a due instant the link thread stops parking and spins.
pub const SPIN_TAIL: Duration = Duration::from_micros(200);

/// How far ahead of a marked frame start the link thread runs the window's
/// [`FrameStartHook`] (F-841 D2).
///
/// It runs at the first pass that finds the start
/// ([`LinkControl::arm_frame_start`]) this near. No pass is scheduled for
/// it: a thread parked toward the start wakes for the pass before its spin
/// tail, which finds the start at most [`SPIN_TAIL`] ahead (later by the
/// timer's stretch), so the hook runs on that pass, or on a timed wait's
/// wake this near before it. On the thread, 400 marks a run under load
/// (three runs) read the hook's lead at 182 to 187 µs at the 10th
/// percentile and 206 to 221 µs at the median, with one hook in 1,200
/// past its start. With 1 ms here, a fifth ran on an earlier wake, 0.8 to
/// 1 ms ahead: at the edge of the GPU's awake time after its last work
/// (1 to 2 ms, the F-822 probe), so their frames could find it asleep.
/// 400 µs keeps the hook to the spin tail's pass (manager ruling
/// 2026-12-13); F-841 P2 reads how many hooks then come past their start.
pub const PREWARM_MAX_LEAD: Duration = Duration::from_micros(400);

/// The least lead to a marked frame start a [`FrameStartHook`] commits its
/// work with (F-841 D2, R3).
///
/// Nearer the start it counts the frame unwarmed. At most [`SPIN_TAIL`],
/// so the pass before the spin, the last that can
/// find the start ahead, leaves enough. Provisional, as [`PREWARM_MAX_LEAD`]
/// is.
pub const PREWARM_MIN_LEAD: Duration = Duration::from_micros(50);

/// How soon another window's deadline is due for a pass to put it before
/// a [`FrameStartHook`] (F-841, manager ruling 2026-12-13).
///
/// Nothing fires while a hook runs, so a hook run just before another
/// window's start would make that start late by the hook's commit. The
/// hook then runs on a pass after that deadline fires, with less lead; a
/// deadline due at or after the hook's own start delays nothing (the hook
/// could only run past its start). Pre-registered for F-841 P2, which
/// reads a delayed hook among the short leads and past starts the hook
/// counts.
pub const HOOK_DEFER: Duration = Duration::from_micros(100);

const _: () = assert!(
    PREWARM_MIN_LEAD.as_nanos() <= SPIN_TAIL.as_nanos()
        && SPIN_TAIL.as_nanos() <= PREWARM_MAX_LEAD.as_nanos(),
    "the pass before the spin finds a marked start within the hook's leads"
);

/// The timer leeway a new thread allows for, as a fraction of a timed wait:
/// the most that was measured on macOS.
const INITIAL_STRETCH: f64 = 0.5;

/// How much of its leeway estimate the thread keeps per measured wait, so
/// the estimate falls back when the platform's leeway shrinks.
const STRETCH_DECAY: f64 = 0.98;

/// Ceiling on the leeway estimate: one wait delayed by a descheduled
/// thread must not make every later park wake many times.
const MAX_STRETCH: f64 = 4.0;

/// Shorter timed waits do not update the leeway estimate: their overshoot
/// is mostly fixed wake latency, not leeway in proportion to the wait.
const MIN_MEASURED_WAIT: Duration = Duration::from_micros(500);

/// What a window's frame loop drives on its link. [`LinkHandle`] is the
/// production implementation; tests script their own.
pub trait LinkControl: Send {
    /// Start the source: ticks begin (the grid's first one period later).
    fn start(&self);
    /// Stop the source. An armed deadline still fires.
    ///
    /// It may return before the source stops, so a tick can still arrive
    /// after it: the frame loop must tolerate a stray one.
    fn stop(&self);
    /// Wake the sink at `at`, replacing any deadline armed earlier.
    fn arm_deadline(&self, at: Instant);
    /// [`Self::arm_deadline`] at a paced frame's start: the earliest its
    /// pacer lets it start ([`crate::Pacer::decide_with`]), with nothing
    /// else due before it. A link may wake the GPU just before it (F-841).
    /// `start` is the caller's name for it, handed to the window's
    /// [`FrameStartHook`] as it is. By default it only arms the deadline.
    fn arm_frame_start(&self, at: Instant, start: u64) {
        let _ = start;
        self.arm_deadline(at);
    }
    /// Drop the armed deadline, if any, so it never fires. A deadline
    /// that already came due may have reached the sink.
    fn disarm_deadline(&self);
    /// The display's refresh period changed.
    fn set_period(&self, period: Duration);
}

/// What a window runs on the link thread just before its paced frames
/// start (F-841: the GPU pre-warm), registered with
/// [`LinkThread::register_with_hook`].
pub trait FrameStartHook: Send + Sync {
    /// The paced frame's start marked as `start` by
    /// [`LinkControl::arm_frame_start`] is `lead_ns` ahead: at most
    /// [`PREWARM_MAX_LEAD`], and 0 or less when the first pass to find it
    /// came at or past it. Called once per mark, on the link thread with
    /// the registry unlocked: the window may have marked another start
    /// since this one's mark was taken, and it calls for that one too. It
    /// must return quickly: nothing fires while it runs. It may use a
    /// [`LinkHandle`]: a command it issues is applied on the next pass.
    fn before_start(&self, start: u64, lead_ns: i64);
}

/// A link thread. [`LinkThread::global`] is the process-wide one.
pub struct LinkThread {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// The end of the spin in progress, in nanoseconds after `epoch`: the
    /// instant the pass before it chose, or a deadline armed during it that
    /// is due sooner. Written only under the registry lock, with
    /// `State::spin_end`, and read unlocked by the spinning thread.
    spin_end: AtomicU64,
    epoch: Instant,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            spin_end: AtomicU64::new(u64::MAX),
            epoch: Instant::now(),
        }
    }

    /// `at` in nanoseconds after `epoch`: 0 for an instant before it, and
    /// never `u64::MAX`.
    fn nanos(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_nanos())
            .map_or(u64::MAX - 1, |nanos| nanos.min(u64::MAX - 1))
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    entries: Vec<Entry>,
    shutdown: bool,
    /// While the thread spins, the spin's end (`Shared::spin_end`); `None`
    /// otherwise, so an arm between spins touches no atomic.
    spin_end: Option<u64>,
}

struct Entry {
    id: u64,
    source: Box<dyn VsyncSource>,
    sink: Arc<dyn LinkSink>,
    want_running: bool,
    deadline: Option<Instant>,
    /// The name `deadline` was armed with as a paced frame's start, and
    /// that start, while its hook has not run for it
    /// ([`LinkControl::arm_frame_start`]); only with a hook. It outlives
    /// the deadline's fire, so a start that fired on the pass another
    /// entry's hook ran still runs its own on the next (late: counted past
    /// its start).
    mark: Option<(u64, Instant)>,
    hook: Option<Arc<dyn FrameStartHook>>,
    period: Option<Duration>,
    removed: bool,
}

/// A hook due on this pass: `hook` for the start marked `start`, at `at`.
struct HookDue {
    hook: Arc<dyn FrameStartHook>,
    start: u64,
    at: Instant,
}

impl LinkThread {
    /// The process-wide link thread, spawned on first use.
    ///
    /// It never exits: it is a process singleton, never joined. With no
    /// registration left it waits on its condvar with no timeout, and takes
    /// no wakes.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<LinkThread> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::spawn("kui-link"))
    }

    /// A private link thread named `name`. Dropping it stops every running
    /// source and ends the thread; the drop returns first and does not join
    /// the thread.
    pub fn spawn(name: &str) -> Self {
        let shared = Arc::new(Shared::new());
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let _abort = AbortOnPanic;
                run(&thread_shared);
            })
            .expect("spawn the link thread");
        Self { shared }
    }

    /// Drive `source` from this thread, and fire armed deadlines into `sink`.
    pub fn register(&self, source: Box<dyn VsyncSource>, sink: Arc<dyn LinkSink>) -> LinkHandle {
        self.register_entry(source, sink, None)
    }

    /// [`Self::register`], and run `hook` just before each marked frame
    /// start ([`FrameStartHook`]).
    pub fn register_with_hook(
        &self,
        source: Box<dyn VsyncSource>,
        sink: Arc<dyn LinkSink>,
        hook: Arc<dyn FrameStartHook>,
    ) -> LinkHandle {
        self.register_entry(source, sink, Some(hook))
    }

    fn register_entry(
        &self,
        source: Box<dyn VsyncSource>,
        sink: Arc<dyn LinkSink>,
        hook: Option<Arc<dyn FrameStartHook>>,
    ) -> LinkHandle {
        let mut state = lock(&self.shared.state);
        let id = state.next_id;
        state.next_id += 1;
        state.entries.push(Entry {
            id,
            source,
            sink,
            want_running: false,
            deadline: None,
            mark: None,
            hook,
            period: None,
            removed: false,
        });
        drop(state);
        self.shared.changed.notify_one();
        LinkHandle {
            shared: Arc::clone(&self.shared),
            id,
        }
    }
}

impl Drop for LinkThread {
    fn drop(&mut self) {
        lock(&self.shared.state).shutdown = true;
        self.shared.changed.notify_one();
    }
}

/// One registration on a [`LinkThread`].
///
/// Dropping it stops and removes the source on the link thread. The drop
/// returns first: a source that ticks from an OS callback may tick into the
/// sink until the thread stops it.
pub struct LinkHandle {
    shared: Arc<Shared>,
    id: u64,
}

impl LinkHandle {
    /// Apply `change` to this registration and wake the thread to act on it.
    fn update(&self, change: impl FnOnce(&mut Entry)) {
        self.apply(change);
        self.shared.changed.notify_one();
    }

    /// Apply `change` to this registration without waking the thread.
    fn apply(&self, change: impl FnOnce(&mut Entry)) {
        let mut state = lock(&self.shared.state);
        if let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == self.id) {
            change(entry);
        }
    }
}

impl LinkControl for LinkHandle {
    fn start(&self) {
        self.update(|entry| entry.want_running = true);
    }

    fn stop(&self) {
        self.update(|entry| entry.want_running = false);
    }

    /// While the thread spins toward a later instant, also moves the spin's
    /// end to `at`, under the registry lock (see `Shared::spin_end`), so the
    /// spin ends at it. Between spins it touches no atomic.
    fn arm_deadline(&self, at: Instant) {
        self.arm(at, None);
    }

    /// With a hook ([`LinkThread::register_with_hook`]), marks `at` as
    /// `start`, so the hook runs once just before it; with none, only arms
    /// the deadline.
    fn arm_frame_start(&self, at: Instant, start: u64) {
        self.arm(at, Some(start));
    }

    /// Takes the registry lock without waking the thread. The thread fires
    /// a deadline only from a pass under that lock, so a disarm that takes
    /// the lock first always prevents the fire. A disarm makes nothing due
    /// sooner: a thread parked toward the deadline wakes once, when its
    /// timed wait ends, and finds nothing to fire. A mark goes with it.
    fn disarm_deadline(&self) {
        self.apply(|entry| {
            entry.deadline = None;
            entry.mark = None;
        });
    }

    fn set_period(&self, period: Duration) {
        self.update(|entry| entry.period = Some(period));
    }
}

impl LinkHandle {
    /// Arm `at`, marked `mark` when it is a frame's start (and the entry
    /// has a hook): [`LinkControl::arm_deadline`] and
    /// [`LinkControl::arm_frame_start`].
    fn arm(&self, at: Instant, mark: Option<u64>) {
        let shared = &*self.shared;
        {
            let mut guard = lock(&shared.state);
            let state = &mut *guard;
            if let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == self.id) {
                entry.deadline = Some(at);
                entry.mark = mark
                    .filter(|_| entry.hook.is_some())
                    .map(|start| (start, at));
                if let Some(end) = state.spin_end {
                    let nanos = shared.nanos(at);
                    if nanos < end {
                        state.spin_end = Some(nanos);
                        shared.spin_end.store(nanos, Ordering::Relaxed);
                    }
                }
            }
        }
        shared.changed.notify_one();
    }
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.update(|entry| entry.removed = true);
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Aborts the process when the thread that holds it unwinds: the `kui-link`
/// thread. The panic hook has already printed the panic; without this, a
/// dev build would leave every window waiting on a dead thread, or drop
/// every later link start and stop in silence.
struct AbortOnPanic;

impl Drop for AbortOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::abort();
        }
    }
}

fn run(shared: &Shared) {
    // ADR-047 rule 6: the link thread runs at user-interactive QoS. A failure
    // keeps the default QoS, which `grid_ticks_arrive_on_a_user_interactive_thread`
    // catches.
    let _ = crate::qos::set_current_thread_user_interactive();
    let mut state = lock(&shared.state);
    // The timer leeway `park` allows for, as a fraction of a timed wait.
    let mut stretch = INITIAL_STRETCH;
    loop {
        if state.shutdown {
            for entry in &mut state.entries {
                if entry.source.is_running() {
                    entry.source.stop();
                }
            }
            return;
        }
        let removed: Vec<Entry> = state
            .entries
            .extract_if(.., |entry| entry.removed)
            .collect();
        if !removed.is_empty() {
            // Unlocked, so a source's or sink's `Drop` may use a LinkHandle.
            drop(state);
            for mut entry in removed {
                if entry.source.is_running() {
                    entry.source.stop();
                }
            }
            state = lock(&shared.state);
            continue;
        }
        let (earliest, hook) = service(&mut state, Instant::now());
        if let Some(due) = hook {
            // Unlocked, then a new pass: what was armed meanwhile, and the
            // next window's hook, before any park.
            drop(state);
            due.run(Instant::now());
            state = lock(&shared.state);
            continue;
        }
        state = park(shared, state, earliest, &mut stretch);
    }
}

impl HookDue {
    /// Run the hook, its lead read at `now`; dropping the hook's clone
    /// here may drop the last one, on this thread.
    fn run(self, now: Instant) {
        let lead_ns = if self.at >= now {
            i64::try_from((self.at - now).as_nanos()).unwrap_or(i64::MAX)
        } else {
            i64::try_from((now - self.at).as_nanos()).map_or(i64::MIN, |late| -late)
        };
        self.hook.before_start(self.start, lead_ns);
    }
}

/// Apply pending commands, deliver due ticks and deadlines, and return the
/// earliest instant anything is due next, and the hook due on this pass:
/// the earliest marked start [`PREWARM_MAX_LEAD`] or less ahead (or one
/// fired on this pass), its mark taken. `run` has already taken out the
/// removed entries.
fn service(state: &mut State, now: Instant) -> (Option<Instant>, Option<HookDue>) {
    let mut earliest = None;
    // The entry whose marked start comes first among those due a hook.
    let mut marked: Option<(Instant, usize)> = None;
    for (index, entry) in state.entries.iter_mut().enumerate() {
        if let Some(period) = entry.period.take() {
            entry.source.set_period(period);
        }
        if entry.want_running && !entry.source.is_running() {
            entry.source.start();
        } else if !entry.want_running && entry.source.is_running() {
            entry.source.stop();
        }
        if entry.source.next_deadline().is_some_and(|due| due <= now) {
            entry.source.poll(now);
        }
        earliest = earlier(earliest, entry.source.next_deadline());
        if let Some((_, at)) = entry.mark
            && at <= now + PREWARM_MAX_LEAD
            && marked.is_none_or(|(first, _)| at < first)
        {
            marked = Some((at, index));
        }
        match entry.deadline {
            Some(at) if at <= now => {
                entry.deadline = None;
                entry.sink.deadline(at);
            }
            pending => earliest = earlier(earliest, pending),
        }
    }
    // Another entry's deadline due within HOOK_DEFER, and before the
    // hook's start, comes first: the hook waits for a pass after it
    // (F-841, manager ruling 2026-12-13). One due at or after the start
    // would only make the hook run past it.
    let defer = |index: usize, at: Instant| {
        at > now
            && state.entries.iter().enumerate().any(|(other, entry)| {
                other != index
                    && entry
                        .deadline
                        .is_some_and(|due| due <= now + HOOK_DEFER && due < at)
            })
    };
    let hook = marked
        .filter(|&(at, index)| !defer(index, at))
        .and_then(|(at, index)| {
            let entry = &mut state.entries[index];
            Some(HookDue {
                start: entry.mark.take()?.0,
                hook: Arc::clone(entry.hook.as_ref()?),
                at,
            })
        });
    (earliest, hook)
}

/// Wait toward `earliest` (or until a registry change).
///
/// Outside the last [`SPIN_TAIL`], one timed wait on the condvar covers the
/// time left before the spin tail divided by `1 + stretch`, and returns: the
/// caller services and parks again for what remains. A wait of at least
/// [`MIN_MEASURED_WAIT`] that times out updates `stretch` from its
/// overshoot. Inside the spin tail, spin to `earliest` with the registry
/// unlocked, or to an earlier deadline armed during the spin ([`spin`]).
fn park<'a>(
    shared: &'a Shared,
    state: MutexGuard<'a, State>,
    earliest: Option<Instant>,
    stretch: &mut f64,
) -> MutexGuard<'a, State> {
    park_within(shared, state, earliest, stretch, SPIN_TAIL)
}

/// [`park`] with a spin tail of `tail`: tests spin for long enough to arm
/// a deadline during the spin for certain.
fn park_within<'a>(
    shared: &'a Shared,
    mut state: MutexGuard<'a, State>,
    earliest: Option<Instant>,
    stretch: &mut f64,
    tail: Duration,
) -> MutexGuard<'a, State> {
    let Some(due) = earliest else {
        return shared
            .changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner);
    };
    let now = Instant::now();
    if due > now + tail {
        let wait = (due - now - tail).div_f64(1.0 + *stretch);
        let (state, result) = shared
            .changed
            .wait_timeout(state, wait)
            .unwrap_or_else(PoisonError::into_inner);
        if result.timed_out() && wait >= MIN_MEASURED_WAIT {
            let overshoot = now.elapsed().saturating_sub(wait);
            *stretch = (*stretch * STRETCH_DECAY)
                .max(overshoot.as_secs_f64() / wait.as_secs_f64())
                .min(MAX_STRETCH);
        }
        return state;
    }
    // Under the lock: every deadline armed before this reached `service`,
    // which chose `due`; every one armed after, until the lock is taken
    // back, sees `spin_end` and moves the end if it is due sooner.
    let end = shared.nanos(due);
    state.spin_end = Some(end);
    shared.spin_end.store(end, Ordering::Relaxed);
    drop(state);
    spin(shared);
    let mut state = lock(&shared.state);
    state.spin_end = None;
    state
}

/// Spin until the spin's end (`Shared::spin_end`), which a deadline armed
/// during the spin moves sooner. A deadline disarmed after it moved the end
/// only ends the spin early: the next pass finds nothing to fire and parks
/// again.
fn spin(shared: &Shared) {
    while shared.nanos(Instant::now()) < shared.spin_end.load(Ordering::Relaxed) {
        std::hint::spin_loop();
    }
}

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{DeadlineGrid, LinkTick, VsyncKind};

    #[derive(Default)]
    struct Log {
        ticks: Mutex<Vec<LinkTick>>,
        deadlines: Mutex<Vec<(Instant, Instant)>>,
    }

    // The sink runs on the link thread, where a panic aborts the test binary,
    // so it ignores a poisoned lock instead of panicking.
    impl LinkSink for Log {
        fn tick(&self, tick: LinkTick) {
            self.ticks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(tick);
        }

        fn deadline(&self, at: Instant) {
            self.deadlines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((at, Instant::now()));
        }
    }

    impl Log {
        fn ticks(&self) -> Vec<LinkTick> {
            self.ticks.lock().expect("ticks").clone()
        }

        fn tick_count(&self) -> usize {
            self.ticks.lock().expect("ticks").len()
        }

        fn deadlines(&self) -> Vec<(Instant, Instant)> {
            self.deadlines.lock().expect("deadlines").clone()
        }

        fn deadline_count(&self) -> usize {
            self.deadlines.lock().expect("deadlines").len()
        }

        fn wait_deadlines(&self, count: usize, timeout: Duration) -> Vec<(Instant, Instant)> {
            let end = Instant::now() + timeout;
            loop {
                let fired = self.deadlines();
                if fired.len() >= count || Instant::now() >= end {
                    return fired;
                }
                std::thread::sleep(Duration::from_micros(200));
            }
        }
    }

    fn idle_source(log: &Arc<Log>) -> Box<dyn VsyncSource> {
        Box::new(DeadlineGrid::new(Duration::from_millis(8), log.clone()))
    }

    /// A source that ticks from an OS callback, as a display link does: the
    /// link thread never polls it, so only its `stop` ends its ticks.
    struct CallbackSource(Arc<AtomicBool>);

    impl VsyncSource for CallbackSource {
        fn start(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }

        fn stop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }

        fn is_running(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }

        fn kind(&self) -> VsyncKind {
            VsyncKind::ViewDisplayLink
        }
    }

    /// Whether `done` holds within 2 s.
    fn wait_until(done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(2);
        while !done() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        true
    }

    /// Each armed deadline fires exactly once, with the instant it was armed
    /// with, and never early. How near its instant it fires is a wall-clock
    /// bound that a loaded machine breaks: the quiet-run tests
    /// `median_deadline_lateness_is_sub_millisecond` and
    /// `a_frame_length_lead_fires_within_the_spin_tail` hold it.
    #[test]
    fn an_armed_deadline_fires_once_and_never_early() {
        let thread = LinkThread::spawn("kui-link-test-deadline");
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        for n in 1..=3 {
            let at = Instant::now() + Duration::from_millis(5);
            handle.arm_deadline(at);
            log.wait_deadlines(n, Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(10));
            let fired = log.deadlines();
            assert_eq!(fired.len(), n, "a deadline fires once");
            let (armed, woke) = fired[n - 1];
            assert_eq!(armed, at);
            assert!(woke >= at, "never early");
        }
    }

    #[test]
    fn rearming_replaces_the_pending_deadline() {
        let thread = LinkThread::spawn("kui-link-test-rearm");
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        let late = Instant::now() + Duration::from_millis(40);
        let early = Instant::now() + Duration::from_millis(5);
        handle.arm_deadline(late);
        handle.arm_deadline(early);
        std::thread::sleep(Duration::from_millis(80));
        let fired = log.wait_deadlines(1, Duration::ZERO);
        assert_eq!(fired.len(), 1, "one deadline per handle");
        assert_eq!(fired[0].0, early);
    }

    /// A window that goes idle disarms the deadline it no longer waits for.
    /// The disarm does not notify the thread, which drops the deadline on
    /// its next pass, before the spin tail, whether the disarm arrived
    /// before its park or during it.
    ///
    /// Each deadline lies `LEAD` ahead, so a test thread descheduled under
    /// load for a while still disarms it before it comes due, and each
    /// check waits until `PAST` after it.
    #[test]
    fn a_disarmed_deadline_never_fires() {
        const LEAD: Duration = Duration::from_millis(50);
        const PAST: Duration = Duration::from_millis(25);
        let thread = LinkThread::spawn("kui-link-test-disarm");
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());

        let at = Instant::now() + LEAD;
        handle.arm_deadline(at);
        handle.disarm_deadline();
        std::thread::sleep((at + PAST).saturating_duration_since(Instant::now()));
        assert_eq!(log.deadline_count(), 0, "disarmed before the park");

        let at = Instant::now() + LEAD;
        handle.arm_deadline(at);
        // The thread is parked toward `at` now.
        std::thread::sleep(LEAD / 5);
        handle.disarm_deadline();
        std::thread::sleep((at + PAST).saturating_duration_since(Instant::now()));
        assert_eq!(log.deadline_count(), 0, "disarmed during the park");

        let at = Instant::now() + Duration::from_millis(2);
        handle.arm_deadline(at);
        let fired = log.wait_deadlines(1, Duration::from_secs(2));
        assert_eq!(fired.len(), 1, "the registration takes a new deadline");
        assert_eq!(fired[0].0, at);
    }

    /// Every window registers on the one global thread, so registrations
    /// must stay apart: each handle drives its own entry, and one window's
    /// slower grid does not set the park for another window's deadline.
    #[test]
    fn registrations_on_one_thread_stay_independent() {
        let thread = LinkThread::spawn("kui-link-test-two-windows");
        let (log_a, log_b) = (Arc::new(Log::default()), Arc::new(Log::default()));
        let handle_a = thread.register(
            Box::new(DeadlineGrid::new(Duration::from_millis(3), log_a.clone())),
            log_a.clone(),
        );
        let period_b = Duration::from_millis(50);
        let handle_b = thread.register(
            Box::new(DeadlineGrid::new(period_b, log_b.clone())),
            log_b.clone(),
        );

        handle_b.arm_deadline(Instant::now() + Duration::from_millis(1));
        assert!(
            wait_until(|| log_b.deadline_count() >= 1),
            "B's deadline fires into B's sink"
        );
        assert_eq!(log_a.deadline_count(), 0, "A's sink gets none of B's");

        handle_b.start();
        let at = Instant::now() + Duration::from_millis(3);
        handle_a.arm_deadline(at);
        assert!(
            wait_until(|| log_a.deadline_count() >= 1 && log_b.tick_count() >= 1),
            "A's deadline and B's first tick arrive"
        );
        let (armed, woke) = log_a.deadlines()[0];
        let first_b = log_b.ticks()[0];
        assert_eq!(armed, at);
        assert!(woke >= at, "never early");
        // B's first tick is due about 47 ms after A's deadline, so A may fire
        // up to 45 ms late (a loaded machine) and still pass. A thread that
        // parked on B's grid alone would wake at most SPIN_TAIL before it and
        // only then fire A's deadline.
        let lead = first_b.timestamp.saturating_duration_since(woke);
        assert!(
            lead > Duration::from_millis(2),
            "A's deadline fired {:?} late, {lead:?} before B's first tick",
            woke - at
        );
        assert_eq!(first_b.period, period_b);

        handle_b.stop();
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(log_a.tick_count(), 0, "starting B does not start A");
        assert_eq!(log_a.deadline_count(), 1, "A's deadline fires once");
        assert_eq!(log_b.deadline_count(), 1, "B's deadline fires once");
    }

    #[test]
    fn a_started_grid_ticks_every_period_until_stopped() {
        let thread = LinkThread::spawn("kui-link-test-grid");
        let log = Arc::new(Log::default());
        let period = Duration::from_millis(4);
        let handle = thread.register(
            Box::new(DeadlineGrid::new(period, log.clone())),
            log.clone(),
        );
        let started = Instant::now();
        handle.start();
        // A late poll delivers one tick for the grid points it passed, so a
        // starved link thread delivers fewer than the time allows: wait for
        // six rather than for a fixed time.
        assert!(wait_until(|| log.tick_count() >= 6), "the grid ticks");
        handle.stop();
        std::thread::sleep(Duration::from_millis(5));
        // The ceiling comes from the time that really passed: each tick is a
        // distinct grid point `start + n·T` (n ≥ 1, the grid's `start` after
        // `started`), delivered at or after it and before `elapsed` is read.
        let stopped_at = log.tick_count();
        let elapsed = started.elapsed();
        let ceiling = elapsed.as_nanos() / period.as_nanos();
        assert!(stopped_at >= 6, "{stopped_at} ticks in {elapsed:?} at 4 ms");
        assert!(
            stopped_at as u128 <= ceiling,
            "{stopped_at} ticks in {elapsed:?} at 4 ms, over {ceiling}"
        );
        for pair in log.ticks().windows(2) {
            let gap = pair[1].timestamp - pair[0].timestamp;
            assert!(
                gap >= period && gap.as_nanos() % period.as_nanos() == 0,
                "grid instants stay on the grid, a period or more apart: {gap:?}"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(log.tick_count(), stopped_at, "a stopped grid does not tick");
    }

    /// A started 4 ms grid ticks at its rate: 6 ticks or more in 42 ms (the
    /// floor's grid test waits for its ticks, so a grid that ticked at a
    /// multiple of its period passes there). A rate, which a starved link
    /// thread breaks, so the floor skips it. Run it in a quiet window:
    /// `cargo test --locked -p kui-frame --lib -- --ignored --exact
    /// link_thread::tests::a_started_grid_ticks_at_its_rate`.
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn a_started_grid_ticks_at_its_rate() {
        let thread = LinkThread::spawn("kui-link-test-grid-rate");
        let log = Arc::new(Log::default());
        let handle = thread.register(
            Box::new(DeadlineGrid::new(Duration::from_millis(4), log.clone())),
            log.clone(),
        );
        handle.start();
        std::thread::sleep(Duration::from_millis(42));
        handle.stop();
        let ticks = log.tick_count();
        assert!(ticks >= 6, "{ticks} ticks in 42 ms at 4 ms");
    }

    #[test]
    fn dropping_the_handle_stops_the_source() {
        let thread = LinkThread::spawn("kui-link-test-drop");
        let log = Arc::new(Log::default());
        let handle = thread.register(
            Box::new(DeadlineGrid::new(crate::vsync::MIN_PERIOD, log.clone())),
            log.clone(),
        );
        handle.start();
        std::thread::sleep(Duration::from_millis(10));
        drop(handle);
        std::thread::sleep(Duration::from_millis(5));
        let after_drop = log.tick_count();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(log.tick_count(), after_drop);
    }

    /// Arm `samples` deadlines `lead` ahead, one after another, on a fresh
    /// thread, and return how late each one fired, sorted.
    fn deadline_lateness(name: &str, lead: Duration, samples: usize) -> Vec<Duration> {
        let thread = LinkThread::spawn(name);
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        let mut lateness = Vec::with_capacity(samples);
        for n in 1..=samples {
            let at = Instant::now() + lead;
            handle.arm_deadline(at);
            let fired = log.wait_deadlines(n, Duration::from_secs(2));
            let (armed, woke) = fired[n - 1];
            assert_eq!(armed, at);
            lateness.push(woke - at);
        }
        lateness.sort();
        lateness
    }

    /// The precision evidence. Only the median is asserted: the tail depends
    /// on the machine's load as well as on this code.
    ///
    /// A wall-clock bound, so the floor skips it (other builds share the
    /// machine there). Run it in a quiet window:
    /// `cargo test --locked -p kui-frame --lib -- --ignored --exact
    /// link_thread::tests::median_deadline_lateness_is_sub_millisecond`.
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn median_deadline_lateness_is_sub_millisecond() {
        let lateness = deadline_lateness("kui-link-test-precision", Duration::from_millis(2), 100);
        let (p50, p99, max) = (lateness[50], lateness[98], lateness[99]);
        eprintln!("link-thread deadline lateness over 100: p50 {p50:?}, p99 {p99:?}, max {max:?}");
        assert!(p50 <= Duration::from_micros(250), "p50 lateness {p50:?}");
    }

    /// A frame loop arms L(k) most of a frame ahead. Timer coalescing
    /// stretches a timed wait by a fraction of its length (see the module
    /// doc), so a park that took the whole lead in one wait fired this up to
    /// 1.75 ms late, with a median of half a millisecond or more.
    ///
    /// A wall-clock bound, so the floor skips it. Run it in a quiet window:
    /// `cargo test --locked -p kui-frame --lib -- --ignored --exact
    /// link_thread::tests::a_frame_length_lead_fires_within_the_spin_tail`.
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn a_frame_length_lead_fires_within_the_spin_tail() {
        let lateness = deadline_lateness("kui-link-test-frame-lead", Duration::from_millis(8), 20);
        let (p50, max) = (lateness[10], lateness[19]);
        eprintln!("link-thread 8 ms lead lateness over 20: p50 {p50:?}, max {max:?}");
        assert!(p50 <= Duration::from_micros(250), "p50 lateness {p50:?}");
    }

    #[test]
    fn the_global_link_thread_is_one_thread() {
        assert!(std::ptr::eq(LinkThread::global(), LinkThread::global()));
    }

    /// Another window's deadline, armed while the thread spins toward a
    /// later instant, ends the spin at it: it fires on time, not at the
    /// spin's end. A third window's later deadline, armed after it, does
    /// not move the end back. No link thread runs here; the test parks on a
    /// thread of its own with a spin tail longer than the wait, so it spins
    /// toward an end far off, and arms once the spin has begun.
    #[test]
    fn a_deadline_armed_mid_spin_ends_the_spin_at_it() {
        let shared = Arc::new(Shared::new());
        let thread = LinkThread {
            shared: Arc::clone(&shared),
        };
        let log = Arc::new(Log::default());
        let other = thread.register(idle_source(&log), log.clone());
        let third = thread.register(idle_source(&log), log.clone());
        let end = Instant::now() + Duration::from_secs(2);
        let spinner = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                let mut stretch = INITIAL_STRETCH;
                let state = lock(&shared.state);
                let state = park_within(
                    &shared,
                    state,
                    Some(end),
                    &mut stretch,
                    Duration::from_secs(3),
                );
                let ended = Instant::now();
                assert_eq!(state.spin_end, None, "a park leaves no spin end behind");
                ended
            })
        };
        // An arm moves the end only once the spin has begun.
        while lock(&shared.state).spin_end.is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(5));
        let armed = Instant::now() + Duration::from_millis(5);
        other.arm_deadline(armed);
        third.arm_deadline(end - Duration::from_millis(100));
        let ended = spinner.join().expect("the spin");
        assert!(
            ended >= armed,
            "the spin ended {:?} before the deadline armed during it",
            armed - ended
        );
        assert!(
            ended + Duration::from_secs(1) < end,
            "the spin ran {:?} past the deadline armed during it, toward a later one",
            ended - armed
        );
    }

    /// A spin's end is the instant the pass before it chose: an end left
    /// from an earlier spin, long past, must not end this one early.
    #[test]
    fn a_spin_is_not_cut_short_by_an_earlier_spin_end() {
        let shared = Shared::new();
        shared.spin_end.store(0, Ordering::Relaxed);
        let due = Instant::now() + Duration::from_millis(50);
        let mut stretch = INITIAL_STRETCH;
        let state = park_within(
            &shared,
            lock(&shared.state),
            Some(due),
            &mut stretch,
            Duration::from_millis(100),
        );
        assert!(Instant::now() >= due, "the spin ended before its end");
        assert_eq!(state.spin_end, None, "a park leaves no spin end behind");
    }

    /// Between spins an arm leaves the spin's end alone.
    #[test]
    fn an_arm_between_spins_leaves_the_spin_end_alone() {
        let shared = Arc::new(Shared::new());
        let thread = LinkThread {
            shared: Arc::clone(&shared),
        };
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        shared.spin_end.store(u64::MAX, Ordering::Relaxed);
        handle.arm_deadline(Instant::now());
        assert_eq!(shared.spin_end.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(lock(&shared.state).spin_end, None);
    }

    #[test]
    fn set_period_reaches_the_source() {
        let thread = LinkThread::spawn("kui-link-test-period");
        let log = Arc::new(Log::default());
        let handle = thread.register(
            Box::new(DeadlineGrid::new(Duration::from_millis(4), log.clone())),
            log.clone(),
        );
        let period = Duration::from_millis(6);
        handle.set_period(period);
        handle.start();
        assert!(wait_until(|| log.tick_count() >= 1), "the grid ticks");
        handle.stop();
        let first = log.ticks.lock().expect("ticks")[0];
        assert_eq!(first.period, period);
        assert_eq!(first.target - first.timestamp, period);
    }

    #[test]
    fn dropping_the_handle_stops_a_callback_source() {
        let thread = LinkThread::spawn("kui-link-test-callback-drop");
        let running = Arc::new(AtomicBool::new(false));
        let handle = thread.register(
            Box::new(CallbackSource(running.clone())),
            Arc::new(Log::default()),
        );
        handle.start();
        assert!(wait_until(|| running.load(Ordering::SeqCst)), "started");
        drop(handle);
        assert!(
            wait_until(|| !running.load(Ordering::SeqCst)),
            "a dropped handle stops its source"
        );
    }

    /// A sink that owns another registration's handle, as a window's shared
    /// state might.
    struct HandleOwner {
        _handle: LinkHandle,
    }

    impl LinkSink for HandleOwner {
        fn tick(&self, _tick: LinkTick) {}
    }

    #[test]
    fn a_removed_entry_may_drop_a_handle_on_the_link_thread() {
        let thread = LinkThread::spawn("kui-link-test-drop-in-drop");
        let running = Arc::new(AtomicBool::new(false));
        let inner = thread.register(
            Box::new(CallbackSource(running.clone())),
            Arc::new(Log::default()),
        );
        inner.start();
        assert!(wait_until(|| running.load(Ordering::SeqCst)), "started");
        let log = Arc::new(Log::default());
        let outer = thread.register(idle_source(&log), Arc::new(HandleOwner { _handle: inner }));
        // The link thread drops the outer sink, and with it the inner handle.
        drop(outer);
        let stopped = wait_until(|| !running.load(Ordering::SeqCst));
        if !stopped {
            // The link thread deadlocked holding the registry: dropping the
            // LinkThread would block on it too.
            std::mem::forget(thread);
        }
        assert!(stopped, "the inner handle's drop reaches the link thread");
    }

    #[test]
    fn dropping_the_thread_stops_its_running_sources() {
        let thread = LinkThread::spawn("kui-link-test-shutdown");
        let running = Arc::new(AtomicBool::new(false));
        let handle = thread.register(
            Box::new(CallbackSource(running.clone())),
            Arc::new(Log::default()),
        );
        handle.start();
        assert!(wait_until(|| running.load(Ordering::SeqCst)), "started");
        drop(thread);
        assert!(
            wait_until(|| !running.load(Ordering::SeqCst)),
            "shutting the thread down stops a running source"
        );
        drop(handle);
    }

    /// The frame-start hooks' calls: (frame, lead).
    #[derive(Default)]
    struct Hooks(Mutex<Vec<(u64, i64)>>);

    // Runs on the link thread, where a panic aborts the test binary.
    impl FrameStartHook for Hooks {
        fn before_start(&self, frame: u64, lead_ns: i64) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((frame, lead_ns));
        }
    }

    impl Hooks {
        fn calls(&self) -> Vec<(u64, i64)> {
            self.0.lock().expect("calls").clone()
        }
    }

    /// A registry with one hooked entry per hook, serviced by hand.
    fn hooked_state(log: &Arc<Log>, hooks: &[&Arc<Hooks>]) -> State {
        let mut state = State::default();
        for (id, hook) in (0..).zip(hooks) {
            state.entries.push(Entry {
                id,
                source: idle_source(log),
                sink: log.clone(),
                want_running: false,
                deadline: None,
                mark: None,
                hook: Some(Arc::clone(*hook) as Arc<dyn FrameStartHook>),
                period: None,
                removed: false,
            });
        }
        state
    }

    fn mark(state: &mut State, index: usize, at: Instant, frame: u64) {
        let entry = &mut state.entries[index];
        entry.deadline = Some(at);
        entry.mark = Some((frame, at));
    }

    /// A pass calls a marked start's hook once it is the hook's lead or
    /// less ahead, never before, and once per mark.
    #[test]
    fn a_marked_start_is_due_its_hook_once_within_the_lead() {
        let log = Arc::new(Log::default());
        let hooks = Arc::new(Hooks::default());
        let mut state = hooked_state(&log, &[&hooks]);
        let now = Instant::now();
        let start = now + PREWARM_MAX_LEAD * 3;
        mark(&mut state, 0, start, 7);
        let (earliest, due) = service(&mut state, now);
        assert_eq!(earliest, Some(start));
        assert!(due.is_none(), "a start further ahead than the lead waits");
        let near = start - PREWARM_MAX_LEAD;
        let (_, due) = service(&mut state, near);
        let due = due.expect("a start the lead ahead is due its hook");
        assert_eq!((due.start, due.at), (7, start));
        due.run(near);
        assert_eq!(hooks.calls(), [(7, ns(PREWARM_MAX_LEAD))]);
        assert!(service(&mut state, near).1.is_none(), "once per mark");
        assert_eq!(
            state.entries[0].deadline,
            Some(start),
            "the deadline stays armed"
        );
        assert_eq!(log.deadline_count(), 0);
    }

    /// Another entry's deadline due within [`HOOK_DEFER`] comes before a
    /// hook: the pass fires nothing early and runs no hook; the pass after
    /// that deadline fired runs it, with the lead left. A deadline further
    /// off delays no hook, nor does one due at or after the hook's own
    /// start, or any once that start has come.
    #[test]
    fn a_hook_waits_for_another_entrys_deadline_due_within_the_defer() {
        let log = Arc::new(Log::default());
        let (hooks, other) = (Arc::new(Hooks::default()), Arc::new(Hooks::default()));
        let mut state = hooked_state(&log, &[&hooks, &other]);
        let now = Instant::now();
        let start = now + Duration::from_micros(300);
        mark(&mut state, 0, start, 5);
        state.entries[1].deadline = Some(now + HOOK_DEFER);
        let (_, due) = service(&mut state, now);
        assert!(due.is_none(), "another deadline due within the defer first");
        let fired = now + HOOK_DEFER;
        let (_, due) = service(&mut state, fired);
        assert_eq!(log.deadline_count(), 1, "the other deadline fired");
        due.expect("the hook after it").run(fired);
        assert_eq!(hooks.calls(), [(5, ns(Duration::from_micros(200)))]);
        mark(&mut state, 0, fired + Duration::from_micros(300), 6);
        state.entries[1].deadline = Some(fired + HOOK_DEFER + Duration::from_micros(1));
        let (_, due) = service(&mut state, fired);
        assert_eq!(
            due.map(|due| due.start),
            Some(6),
            "a deadline past the defer delays no hook"
        );
        let soon = fired + Duration::from_micros(50);
        mark(&mut state, 0, soon, 7);
        state.entries[1].deadline = Some(soon);
        let (_, due) = service(&mut state, fired);
        assert_eq!(
            due.map(|due| due.start),
            Some(7),
            "a deadline due at the hook's own start delays no hook"
        );
        mark(&mut state, 0, fired, 8);
        state.entries[1].deadline = Some(fired + Duration::from_micros(1));
        let (_, due) = service(&mut state, fired);
        assert_eq!(
            due.map(|due| due.start),
            Some(8),
            "a hook whose start has come is not delayed"
        );
    }

    /// Two marked starts that fire on one pass: the earlier's hook runs on
    /// it, the other's on the next, each with no lead left.
    #[test]
    fn two_marks_fired_on_one_pass_each_run_their_hook() {
        let log = Arc::new(Log::default());
        let (first, second) = (Arc::new(Hooks::default()), Arc::new(Hooks::default()));
        let mut state = hooked_state(&log, &[&first, &second]);
        let now = Instant::now();
        mark(&mut state, 0, now, 1);
        mark(&mut state, 1, now + Duration::from_micros(5), 2);
        let late = now + Duration::from_micros(10);
        let (_, due) = service(&mut state, late);
        assert_eq!(log.deadline_count(), 2, "both deadlines fired");
        due.expect("the earlier mark's hook").run(late);
        let (_, due) = service(&mut state, late);
        due.expect("the other mark's hook, a pass later").run(late);
        assert!(service(&mut state, late).1.is_none(), "once per mark");
        assert_eq!(first.calls(), [(1, -10_000)]);
        assert_eq!(second.calls(), [(2, -5_000)]);
    }

    /// A mark first found as its deadline fires still runs the hook, with
    /// no lead left, after the fire.
    #[test]
    fn a_mark_found_at_its_fire_runs_the_hook_with_no_lead() {
        let log = Arc::new(Log::default());
        let hooks = Arc::new(Hooks::default());
        let mut state = hooked_state(&log, &[&hooks]);
        let now = Instant::now();
        mark(&mut state, 0, now, 3);
        let late = now + Duration::from_micros(10);
        let (earliest, due) = service(&mut state, late);
        assert_eq!(earliest, None);
        assert_eq!(log.deadline_count(), 1, "the deadline fired");
        due.expect("the fired mark's hook").run(late);
        assert_eq!(hooks.calls(), [(3, -10_000)]);
    }

    /// Of two windows' marks due on one pass, the earlier start's hook runs
    /// first and the other's on the next pass.
    #[test]
    fn two_marks_due_together_run_each_hook_once_earliest_first() {
        let log = Arc::new(Log::default());
        let (first, second) = (Arc::new(Hooks::default()), Arc::new(Hooks::default()));
        let mut state = hooked_state(&log, &[&second, &first]);
        let now = Instant::now();
        mark(&mut state, 0, now + Duration::from_micros(350), 1);
        mark(&mut state, 1, now + Duration::from_micros(250), 2);
        for _ in 0..3 {
            if let (_, Some(due)) = service(&mut state, now) {
                due.run(now);
            }
        }
        assert_eq!(first.calls(), [(2, 250_000)]);
        assert_eq!(second.calls(), [(1, 350_000)]);
    }

    /// An unmarked deadline (one armed plain over a mark too), or a mark on
    /// an entry with no hook, runs no hook; marking it on the thread arms
    /// the deadline all the same.
    #[test]
    fn only_a_marked_start_on_a_hooked_entry_runs_a_hook() {
        let thread = LinkThread::spawn("kui-link-test-unmarked");
        let log = Arc::new(Log::default());
        let hooks = Arc::new(Hooks::default());
        let hooked = thread.register_with_hook(idle_source(&log), log.clone(), hooks.clone());
        let plain = thread.register(idle_source(&log), log.clone());
        hooked.arm_frame_start(Instant::now() + Duration::from_millis(60), 8);
        hooked.arm_deadline(Instant::now() + Duration::from_millis(2));
        plain.arm_frame_start(Instant::now() + Duration::from_millis(2), 9);
        log.wait_deadlines(2, Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(log.deadline_count(), 2);
        assert_eq!(hooks.calls(), []);
        assert!(
            lock(&thread.shared.state)
                .entries
                .iter()
                .all(|entry| entry.mark.is_none()),
            "a hookless entry keeps no mark"
        );
    }

    /// On the thread: each mark runs the hook once, a mark replaced before
    /// its hook ran runs none, and a start marked again runs it again.
    #[test]
    fn each_mark_runs_the_hook_once_on_the_thread() {
        let thread = LinkThread::spawn("kui-link-test-hook");
        let log = Arc::new(Log::default());
        let hooks = Arc::new(Hooks::default());
        let handle = thread.register_with_hook(idle_source(&log), log.clone(), hooks.clone());
        handle.arm_frame_start(Instant::now() + Duration::from_millis(60), 4);
        handle.arm_frame_start(Instant::now() + Duration::from_millis(10), 5);
        log.wait_deadlines(1, Duration::from_secs(2));
        handle.arm_frame_start(Instant::now() + Duration::from_millis(10), 5);
        log.wait_deadlines(2, Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(5));
        let frames: Vec<u64> = hooks.calls().iter().map(|&(frame, _)| frame).collect();
        assert_eq!(frames, [5, 5], "{:?}", hooks.calls());
        assert!(
            hooks
                .calls()
                .iter()
                .all(|&(_, lead)| lead <= ns(PREWARM_MAX_LEAD)),
            "{:?}",
            hooks.calls()
        );
    }

    /// A hook that has entered and not returned until told to.
    struct HeldHook {
        entered: AtomicBool,
        leave: AtomicBool,
    }

    // Runs on the link thread, where a panic aborts the test binary.
    impl FrameStartHook for HeldHook {
        fn before_start(&self, _start: u64, _lead_ns: i64) {
            self.entered.store(true, Ordering::SeqCst);
            while !self.leave.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
    }

    /// A deadline armed while a hook runs fires only once the hook has
    /// returned, though it is due already. A window whose start moved during
    /// its hook's commit relies on it (F-877): it asks for a wake at the
    /// start it left, to mark the new one after the commit.
    #[test]
    fn a_deadline_armed_during_a_hook_fires_after_it() {
        let thread = LinkThread::spawn("kui-link-test-held-hook");
        let log = Arc::new(Log::default());
        let hook = Arc::new(HeldHook {
            entered: AtomicBool::new(false),
            leave: AtomicBool::new(false),
        });
        let handle = thread.register_with_hook(idle_source(&log), log.clone(), hook.clone());
        handle.arm_frame_start(Instant::now() + Duration::from_millis(5), 1);
        let entered = wait_until(|| hook.entered.load(Ordering::SeqCst));
        // On a loaded machine the thread's pass can come past the start, and
        // fires that before it runs the hook.
        let before = log.deadline_count();
        let due = Instant::now();
        handle.arm_deadline(due);
        std::thread::sleep(Duration::from_millis(20));
        let during = log.deadline_count();
        // Let go before any assert: the thread's drop waits for the hook.
        hook.leave.store(true, Ordering::SeqCst);
        assert!(entered, "the hook ran");
        assert_eq!(during, before, "held back by the hook");
        let fired = log.wait_deadlines(before + 1, Duration::from_secs(2));
        let last = fired.last().map(|&(at, _)| at);
        assert_eq!(last, Some(due), "and fired after it");
    }

    /// The hook's lead on a thread of its own, 400 starts marked 3 to 9 ms
    /// ahead (F-841: D3's constant and the warm keep read it, pre-registered
    /// for P2). A measurement, run by hand with `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn the_hooks_lead_on_the_thread() {
        let thread = LinkThread::spawn("kui-link-test-lead");
        let log = Arc::new(Log::default());
        let hooks = Arc::new(Hooks::default());
        let handle = thread.register_with_hook(idle_source(&log), log.clone(), hooks.clone());
        let marks = 400_u64;
        for frame in 1..=marks {
            let ahead = Duration::from_micros(3_000 + (frame * 7_919) % 6_000);
            handle.arm_frame_start(Instant::now() + ahead, frame);
            log.wait_deadlines(
                usize::try_from(frame).expect("small"),
                Duration::from_secs(2),
            );
        }
        let mut leads: Vec<i64> = hooks.calls().iter().map(|&(_, lead)| lead).collect();
        leads.sort_unstable();
        let at = |share: f64| leads[((leads.len() - 1) as f64 * share).round() as usize];
        eprintln!(
            "hook lead ns: n {} min {} p10 {} p50 {} p90 {} p99 {} max {}",
            leads.len(),
            leads[0],
            at(0.1),
            at(0.5),
            at(0.9),
            at(0.99),
            leads[leads.len() - 1]
        );
    }

    fn ns(duration: Duration) -> i64 {
        i64::try_from(duration.as_nanos()).expect("a short duration")
    }
}

#[cfg(all(test, target_os = "macos"))]
mod qos_tests {
    use std::sync::{Arc, Mutex, PoisonError, mpsc};
    use std::time::Duration;

    use super::{LinkControl, LinkThread};
    use crate::{DeadlineGrid, LinkSink, LinkTick};

    struct QosProbe(Mutex<Option<mpsc::Sender<bool>>>);

    impl LinkSink for QosProbe {
        fn tick(&self, _tick: LinkTick) {
            let interactive = crate::qos::current_thread_is_user_interactive();
            let sender = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(sender) = sender {
                let _ = sender.send(interactive);
            }
        }
    }

    #[test]
    fn grid_ticks_arrive_on_a_user_interactive_thread() {
        let (tx, rx) = mpsc::channel();
        let probe: Arc<dyn LinkSink> = Arc::new(QosProbe(Mutex::new(Some(tx))));
        let grid = DeadlineGrid::new(crate::vsync::MIN_PERIOD, Arc::clone(&probe));
        let thread = LinkThread::spawn("kui-link-test-qos");
        let handle = thread.register(Box::new(grid), probe);
        handle.start();
        let interactive = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("a grid tick within 2 s");
        handle.stop();
        assert!(interactive, "the link thread runs at user-interactive QoS");
    }
}
