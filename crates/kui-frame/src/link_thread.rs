//! The process-wide link thread (KUI v2 V1).
//!
//! One thread, `kui-link`, drives every window's [`VsyncSource`] and fires
//! the one-shot deadlines a window's frame loop arms: the pointer late-latch
//! L(k) and every other scheduler `WaitUntil`. tokio's timer rounds each
//! deadline up to a whole millisecond (tokio `runtime/time/source.rs`,
//! `deadline_to_tick`), which is MR-01's pacing error, so the frame path never
//! waits on a tokio timer: the link thread calls the window's [`LinkSink`],
//! and the sink wakes the window.
//!
//! Precision: the thread parks on a condvar until [`SPIN_TAIL`] before the
//! earliest due instant, then spins to it with the registry unlocked.
//!
//! Sources and sinks run on this thread with the registry locked. A sink must
//! only record and notify (the window's `WakeSlot` does); calling a
//! [`LinkHandle`] method from a sink deadlocks.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::{LinkSink, VsyncSource};

/// How long before a due instant the link thread stops parking and spins.
pub const SPIN_TAIL: Duration = Duration::from_micros(200);

/// What a window's frame loop drives on its link. [`LinkHandle`] is the
/// production implementation; tests script their own.
pub trait LinkControl: Send {
    /// Start the source: ticks begin (the grid's first one period later).
    fn start(&self);
    /// Stop the source. An armed deadline still fires.
    fn stop(&self);
    /// Wake the sink at `at`, replacing any deadline armed earlier.
    fn arm_deadline(&self, at: Instant);
    /// The display's refresh period changed.
    fn set_period(&self, period: Duration);
}

/// A link thread. [`LinkThread::global`] is the process-wide one.
pub struct LinkThread {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    next_id: u64,
    entries: Vec<Entry>,
    shutdown: bool,
}

struct Entry {
    id: u64,
    source: Box<dyn VsyncSource>,
    sink: Arc<dyn LinkSink>,
    want_running: bool,
    deadline: Option<Instant>,
    period: Option<Duration>,
    removed: bool,
}

impl LinkThread {
    /// The process-wide link thread, spawned on first use. It never exits.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<LinkThread> = OnceLock::new();
        GLOBAL.get_or_init(|| Self::spawn("kui-link"))
    }

    /// A private link thread named `name`. Dropping it stops every running
    /// source and ends the thread.
    pub fn spawn(name: &str) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                run(&thread_shared);
            })
            .expect("spawn the link thread");
        Self { shared }
    }

    /// Drive `source` from this thread, and fire armed deadlines into `sink`.
    pub fn register(&self, source: Box<dyn VsyncSource>, sink: Arc<dyn LinkSink>) -> LinkHandle {
        let mut state = lock(&self.shared.state);
        let id = state.next_id;
        state.next_id += 1;
        state.entries.push(Entry {
            id,
            source,
            sink,
            want_running: false,
            deadline: None,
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

/// One registration on a [`LinkThread`]. Dropping it stops and removes the
/// source on the link thread.
pub struct LinkHandle {
    shared: Arc<Shared>,
    id: u64,
}

impl LinkHandle {
    fn update(&self, change: impl FnOnce(&mut Entry)) {
        let mut state = lock(&self.shared.state);
        if let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == self.id) {
            change(entry);
        }
        drop(state);
        self.shared.changed.notify_one();
    }
}

impl LinkControl for LinkHandle {
    fn start(&self) {
        self.update(|entry| entry.want_running = true);
    }

    fn stop(&self) {
        self.update(|entry| entry.want_running = false);
    }

    fn arm_deadline(&self, at: Instant) {
        self.update(|entry| entry.deadline = Some(at));
    }

    fn set_period(&self, period: Duration) {
        self.update(|entry| entry.period = Some(period));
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

fn run(shared: &Shared) {
    let mut state = lock(&shared.state);
    loop {
        if state.shutdown {
            for entry in &mut state.entries {
                if entry.source.is_running() {
                    entry.source.stop();
                }
            }
            return;
        }
        let earliest = service(&mut state, Instant::now());
        state = park(shared, state, earliest);
    }
}

/// Apply pending commands, deliver due ticks and deadlines, and return the
/// earliest instant anything is due next.
fn service(state: &mut State, now: Instant) -> Option<Instant> {
    let mut earliest = None;
    state.entries.retain_mut(|entry| {
        if entry.removed {
            if entry.source.is_running() {
                entry.source.stop();
            }
            return false;
        }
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
        match entry.deadline {
            Some(at) if at <= now => {
                entry.deadline = None;
                entry.sink.deadline(at);
            }
            pending => earliest = earlier(earliest, pending),
        }
        true
    });
    earliest
}

/// Wait until `earliest` (or a registry change): park on the condvar until
/// [`SPIN_TAIL`] before it, then spin to it with the registry unlocked.
fn park<'a>(
    shared: &'a Shared,
    state: MutexGuard<'a, State>,
    earliest: Option<Instant>,
) -> MutexGuard<'a, State> {
    let Some(due) = earliest else {
        return shared
            .changed
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner);
    };
    let now = Instant::now();
    if due > now + SPIN_TAIL {
        return shared
            .changed
            .wait_timeout(state, due - now - SPIN_TAIL)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    drop(state);
    while Instant::now() < due {
        std::hint::spin_loop();
    }
    lock(&shared.state)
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

    impl LinkSink for Log {
        fn tick(&self, tick: LinkTick) {
            self.ticks.lock().expect("ticks").push(tick);
        }

        fn deadline(&self, at: Instant) {
            self.deadlines
                .lock()
                .expect("deadlines")
                .push((at, Instant::now()));
        }
    }

    impl Log {
        fn tick_count(&self) -> usize {
            self.ticks.lock().expect("ticks").len()
        }

        fn wait_deadlines(&self, count: usize, timeout: Duration) -> Vec<(Instant, Instant)> {
            let end = Instant::now() + timeout;
            loop {
                let fired = self.deadlines.lock().expect("deadlines").clone();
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

    #[test]
    fn an_armed_deadline_fires_once_near_its_instant() {
        let thread = LinkThread::spawn("kui-link-test-deadline");
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        let at = Instant::now() + Duration::from_millis(5);
        handle.arm_deadline(at);
        let fired = log.wait_deadlines(1, Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(
            log.wait_deadlines(2, Duration::ZERO).len(),
            1,
            "a deadline fires once"
        );
        let (armed, woke) = fired[0];
        assert_eq!(armed, at);
        assert!(woke >= at, "never early");
        assert!(
            woke - at < Duration::from_millis(2),
            "late by {:?}",
            woke - at
        );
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

    #[test]
    fn a_started_grid_ticks_every_period_until_stopped() {
        let thread = LinkThread::spawn("kui-link-test-grid");
        let log = Arc::new(Log::default());
        let period = Duration::from_millis(4);
        let handle = thread.register(
            Box::new(DeadlineGrid::new(period, log.clone())),
            log.clone(),
        );
        handle.start();
        std::thread::sleep(Duration::from_millis(42));
        handle.stop();
        std::thread::sleep(Duration::from_millis(5));
        let stopped_at = log.tick_count();
        assert!(
            (6..=11).contains(&stopped_at),
            "{stopped_at} ticks in 42 ms at 4 ms"
        );
        for pair in log.ticks.lock().expect("ticks").windows(2) {
            let gap = pair[1].timestamp - pair[0].timestamp;
            assert_eq!(
                gap.as_nanos() % period.as_nanos(),
                0,
                "grid instants stay on the grid"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(log.tick_count(), stopped_at, "a stopped grid does not tick");
    }

    #[test]
    fn dropping_the_handle_stops_the_source() {
        let thread = LinkThread::spawn("kui-link-test-drop");
        let log = Arc::new(Log::default());
        let handle = thread.register(
            Box::new(DeadlineGrid::new(Duration::from_millis(2), log.clone())),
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

    #[test]
    fn deadline_lateness_is_sub_millisecond() {
        let thread = LinkThread::spawn("kui-link-test-precision");
        let log = Arc::new(Log::default());
        let handle = thread.register(idle_source(&log), log.clone());
        let mut lateness = Vec::with_capacity(100);
        for n in 1..=100 {
            let at = Instant::now() + Duration::from_millis(2);
            handle.arm_deadline(at);
            let fired = log.wait_deadlines(n, Duration::from_secs(2));
            let (armed, woke) = fired[n - 1];
            assert_eq!(armed, at);
            lateness.push(woke - at);
        }
        lateness.sort();
        let (p50, p99, max) = (lateness[50], lateness[98], lateness[99]);
        eprintln!("link-thread deadline lateness over 100: p50 {p50:?}, p99 {p99:?}, max {max:?}");
        assert!(p50 <= Duration::from_micros(250), "p50 lateness {p50:?}");
    }

    #[test]
    fn the_global_link_thread_is_one_thread() {
        assert!(std::ptr::eq(LinkThread::global(), LinkThread::global()));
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
}
