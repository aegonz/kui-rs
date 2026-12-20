//! The frame thread's wait for the pacer's present-call instant.
//!
//! The window's pacer ([`kui_frame::Pacer`]) gives each frame the instant
//! its present call goes, and the surface holds the call until then
//! ([`PaceWait::until`]). The pacer's docs set the wait the host must use:
//! no spin longer than [`PACE_MAX_SPIN`] (0.25 ms), and a sleep the kernel
//! times, `mach_wait_until` on macOS.
//!
//! macOS timer coalescing stretches a timed sleep by a fraction of its
//! length (up to half was measured, on the link thread's waits at
//! user-interactive QoS and on `mach_wait_until` in the vsync probe), so one
//! sleep for the whole wait can wake it late by that fraction. Each sleep
//! here therefore asks for the time left before the spin divided by
//! `1 + stretch`, then sleeps again for what remains, and only the last
//! [`PACE_MAX_SPIN`] or less is spun. `stretch` is the largest overshoot
//! fraction recent sleeps of at least [`MIN_MEASURED_SLEEP`] showed: it
//! starts at a half, rises at once to a larger overshoot, and decays by
//! 2 % a sleep when the overshoot shrinks (the link thread's rule,
//! `kui_frame::link_thread`). A wait of a few ms takes two or three sleeps.
//! The vsync probe's wait (halving naps, then up to 1.4 ms of spin: about
//! 40 % of a core at 165 Hz) is not this.
//!
//! The time-constraint policy is not used: the R1w rulings keep a frame
//! thread at user-interactive QoS and take the work interval only with its
//! own conditions (its work group, a self-check, an off switch).
//!
//! Off macOS the sleeps are `std::thread::sleep`.
//!
//! **Held wakes (F-497).** The UI thread holds the task wakes its frame's
//! sends made (`kui_types::wake_defer`). A wait with room for them wakes
//! them first ([`flush_room`]), after its first clock read: the frame's
//! readiness (`Waited::from`, the work estimate's end) leaves them out, and
//! the time they take comes out of the sleep, before the present call.
//!
//! **Counts (`metrics`).** The caller records each return's lateness and
//! spin (`Waited::late`, `Waited::spun`) with `PaceWait::count` once its
//! present call has returned, so nothing is added between the wait and the
//! present call. They go to kui-frame's `pace_counters` (`pace_late`,
//! `pace_spun`; that module says where each is taken), read through
//! `crate::metrics::pace_counters`. Without `metrics` nothing is recorded.

use std::time::{Duration, Instant};

#[cfg(feature = "metrics")]
use kui_frame::pace_counters::{PaceWaitCells, pace_wait_cells};
use kui_types::wake_defer;

pub use kui_frame::PACE_MAX_SPIN;

/// The sleep's overshoot fraction a new wait allows for: the most that was
/// measured on macOS.
const INITIAL_STRETCH: f64 = 0.5;

/// How much of its overshoot estimate a wait keeps per measured sleep.
const STRETCH_DECAY: f64 = 0.98;

/// Ceiling on the overshoot estimate: one sleep delayed by a descheduled
/// thread must not make every later wait sleep many times.
const MAX_STRETCH: f64 = 4.0;

/// Shorter sleeps do not update the estimate: their overshoot is mostly
/// fixed wake latency, not leeway in proportion to the sleep.
pub const MIN_MEASURED_SLEEP: Duration = Duration::from_micros(500);

/// The room a hold keeps for its held wakes, beyond the spin.
///
/// About ten times the worst single tokio wake read on a quiet machine
/// (48.5 µs, K1's window `k1-wake/w-1`), so waking them cannot push the
/// present call late.
pub const FLUSH_ROOM: Duration = Duration::from_micros(500);

/// The room each held wake adds to [`FLUSH_ROOM`]: a wake after the first
/// finds a worker awake (8-producer p99 0.7 µs in that window).
pub const FLUSH_ROOM_PER_WAKE: Duration = Duration::from_micros(10);

/// Whether `left` of a hold has room to wake `held` held wakes first.
///
/// It has when more than [`PACE_MAX_SPIN`] plus [`FLUSH_ROOM`] plus
/// [`FLUSH_ROOM_PER_WAKE`] a wake is left, so the call is still made on
/// time. The headless surface's hold uses it too.
#[must_use]
pub fn flush_room(left: Duration, held: usize) -> bool {
    let per = FLUSH_ROOM_PER_WAKE.saturating_mul(u32::try_from(held).unwrap_or(u32::MAX));
    left > PACE_MAX_SPIN.saturating_add(FLUSH_ROOM).saturating_add(per)
}

/// What one [`PaceWait::until`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waited {
    /// When it started: its first clock read, before it woke any held wake.
    pub from: Instant,
    /// The deadline it waited for.
    pub deadline: Instant,
    /// The clock read it returned on: its first at or past the deadline.
    pub end: Instant,
    /// Its last clock read before its spin, when it spun.
    pub spin_from: Option<Instant>,
    /// The sleeps it took.
    pub sleeps: u32,
    /// Whether it woke held wakes before its sleep ([`flush_room`]).
    pub flushed: bool,
}

/// A frame thread's precise wait. Owned by the thread that waits; it reads
/// the clock, and allocates nothing.
#[derive(Clone, Debug)]
pub struct PaceWait {
    stretch: f64,
    #[cfg(target_os = "macos")]
    timebase: mach::Timebase,
    /// Where its returns are counted (`metrics`): the process-wide cells,
    /// or a test's own.
    #[cfg(feature = "metrics")]
    cells: &'static PaceWaitCells,
}

impl Waited {
    /// How long after the deadline it returned. Worked out when asked,
    /// not by the wait, which returns straight to its present call.
    #[must_use]
    pub fn late(&self) -> Duration {
        self.end.saturating_duration_since(self.deadline)
    }

    /// How long it spun, from the spin's start to its return; zero when
    /// it did not spin.
    #[must_use]
    pub fn spun(&self) -> Duration {
        self.spin_from.map_or(Duration::ZERO, |from| {
            self.end.saturating_duration_since(from)
        })
    }
}

impl Default for PaceWait {
    fn default() -> Self {
        Self::new()
    }
}

impl PaceWait {
    /// A wait that allows for the most overshoot measured, until its sleeps
    /// show less.
    pub fn new() -> Self {
        Self {
            stretch: INITIAL_STRETCH,
            #[cfg(target_os = "macos")]
            timebase: mach::Timebase::read(),
            #[cfg(feature = "metrics")]
            cells: pace_wait_cells(),
        }
    }

    /// Return at `deadline`: wake the thread's held wakes when there is room
    /// for them ([`flush_room`]), then sleep while more than
    /// [`PACE_MAX_SPIN`] is left, then spin. A deadline already past returns
    /// at once.
    pub fn until(&mut self, deadline: Instant) -> Waited {
        let from = Instant::now();
        let mut waited = Waited {
            from,
            deadline,
            end: from,
            spin_from: None,
            sleeps: 0,
            flushed: false,
        };
        let mut now = from;
        // One relaxed load when nothing defers; one thread-local access when
        // nothing is held. A clock read only after a wake: the sleep below
        // must start from the time the wakes took.
        if wake_defer::enabled()
            && let Some(left) = deadline.checked_duration_since(from)
            && wake_defer::flush_if(|held| flush_room(left, held))
        {
            waited.flushed = true;
            now = Instant::now();
        }
        loop {
            let Some(left) = deadline
                .checked_duration_since(now)
                .filter(|left| !left.is_zero())
            else {
                waited.end = now;
                return waited;
            };
            if left <= PACE_MAX_SPIN {
                waited.end = loop {
                    let end = Instant::now();
                    if end >= deadline {
                        break end;
                    }
                    std::hint::spin_loop();
                };
                waited.spin_from = Some(now);
                return waited;
            }
            let sleep = (left - PACE_MAX_SPIN).div_f64(1.0 + self.stretch);
            self.sleep(sleep);
            waited.sleeps += 1;
            let woke = Instant::now();
            if sleep >= MIN_MEASURED_SLEEP {
                let over = woke.saturating_duration_since(now + sleep).as_secs_f64();
                self.stretch = (self.stretch * STRETCH_DECAY)
                    .max(over / sleep.as_secs_f64())
                    .min(MAX_STRETCH);
            }
            now = woke;
        }
    }

    /// Record a return's lateness and spin (`metrics`). Called after the
    /// present call the wait was for, so the record costs that call nothing.
    #[cfg(feature = "metrics")]
    #[inline]
    pub fn count(&self, waited: &Waited) {
        self.cells.record(waited.late(), waited.spun());
    }

    /// Direct a test's wait counts to its own cells instead of the
    /// process-wide ones.
    #[cfg(all(test, feature = "metrics"))]
    pub(crate) fn set_cells(&mut self, cells: &'static PaceWaitCells) {
        self.cells = cells;
    }

    #[cfg(target_os = "macos")]
    fn sleep(&self, span: Duration) {
        mach::sleep(self.timebase, span);
    }

    #[cfg(not(target_os = "macos"))]
    fn sleep(&self, span: Duration) {
        std::thread::sleep(span);
    }
}

#[cfg(target_os = "macos")]
mod mach {
    use std::time::Duration;

    /// `mach_timebase_info_data_t` (`<mach/mach_time.h>`).
    #[repr(C)]
    #[derive(Clone, Copy, Debug)]
    pub(super) struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_wait_until(deadline: u64) -> i32;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    impl Timebase {
        /// The host's tick ratio; 1/1 (ns) if it cannot be read.
        pub(super) fn read() -> Self {
            let mut base = Self { numer: 0, denom: 0 };
            // SAFETY: writes the two fields of the live local passed.
            let status = unsafe { mach_timebase_info(&raw mut base) };
            if status != 0 || base.numer == 0 || base.denom == 0 {
                return Self { numer: 1, denom: 1 };
            }
            base
        }

        /// `span` in Mach absolute time units, rounded down.
        fn ticks(self, span: Duration) -> u64 {
            let ticks = span.as_nanos() * u128::from(self.denom) / u128::from(self.numer);
            u64::try_from(ticks).unwrap_or(u64::MAX)
        }
    }

    /// Sleep `span` in `mach_wait_until`.
    pub(super) fn sleep(timebase: Timebase, span: Duration) {
        // SAFETY: both calls take and return plain integers; an interrupted
        // wait returns early, which the caller's loop absorbs.
        unsafe {
            let deadline = mach_absolute_time().saturating_add(timebase.ticks(span));
            mach_wait_until(deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `waits` waits of 0.4 to 3.25 ms on one [`PaceWait`], each checked for
    /// what holds however loaded the machine is. A wait returns at or after
    /// its deadline. Its spin is at most [`PACE_MAX_SPIN`] plus however late
    /// it returned: the spin starts with the cap or less left. It sleeps
    /// first exactly when more than the cap was left at its start (a test
    /// thread descheduled before the wait can start it with less). Returns
    /// each wait's lateness, sorted.
    fn waits_hold_the_cap(wait: &mut PaceWait, waits: u32) -> Vec<Duration> {
        let mut late = Vec::new();
        for i in 0..waits {
            let lead = Duration::from_micros(400 + 150 * u64::from(i % 20));
            let before = Instant::now();
            let deadline = before + lead;
            let waited = wait.until(deadline);
            assert!(Instant::now() >= deadline);
            assert!(waited.from >= before);
            assert!(
                waited.spun() <= PACE_MAX_SPIN + waited.late(),
                "spun {:?} on a {lead:?} wait ({waited:?})",
                waited.spun()
            );
            let left = deadline.saturating_duration_since(waited.from);
            assert_eq!(
                waited.sleeps >= 1,
                left > PACE_MAX_SPIN,
                "{left:?} left at the start of a {lead:?} wait: {waited:?}"
            );
            late.push(waited.late());
        }
        late.sort_unstable();
        late
    }

    /// The wait spins only its last [`PACE_MAX_SPIN`], sleeps before it when
    /// more is left, and keeps its overshoot estimate under its ceiling.
    #[test]
    fn a_wait_sleeps_then_spins_no_more_than_the_cap() {
        let mut wait = PaceWait::new();
        waits_hold_the_cap(&mut wait, 40);
        assert!(wait.stretch <= MAX_STRETCH);
    }

    /// The median wait returns within the spin's own cap of its deadline (a
    /// sleep that overshot the whole spin window at the median fails it).
    ///
    /// A wall-clock bound, so the floor skips it (other builds share the
    /// machine there; S7a0's gate read a median of 398 µs). Run it in a quiet
    /// window: `cargo test --locked -p kui-host --lib -- --ignored --exact
    /// app::pace_wait::tests::a_waits_median_return_is_within_the_spin_cap`.
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn a_waits_median_return_is_within_the_spin_cap() {
        let mut wait = PaceWait::new();
        let late = waits_hold_the_cap(&mut wait, 40);
        assert!(
            late[late.len() / 2] < PACE_MAX_SPIN,
            "median lateness {:?} ({late:?})",
            late[late.len() / 2]
        );
    }

    /// A deadline already past returns at once, neither sleeping nor
    /// spinning; one inside the cap spins without a sleep.
    #[test]
    fn a_past_deadline_returns_at_once_and_a_near_one_only_spins() {
        let mut wait = PaceWait::new();
        let past = Instant::now();
        let waited = wait.until(past);
        assert!(waited.end >= past, "{waited:?}");
        assert_eq!((waited.sleeps, waited.spun()), (0, Duration::ZERO));
        let near = Instant::now() + Duration::from_micros(100);
        let waited = wait.until(near);
        assert_eq!(waited.sleeps, 0);
        assert!(waited.end >= near, "{waited:?}");
        assert!(Instant::now() >= near);
        // Its first read came before the deadline (unless the test thread
        // was descheduled past it): it spun from that read, and is late
        // only from the deadline, after the spin's start.
        if waited.from < near && !waited.flushed {
            assert_eq!(waited.spin_from, Some(waited.from), "{waited:?}");
            assert!(waited.spun() >= near - waited.from, "{waited:?}");
            assert!(waited.late() < waited.spun(), "{waited:?}");
        }
    }

    /// Each counted return records its lateness and its spin as it returned
    /// them (`metrics`), on cells of the test's own: other tests' waits count
    /// into the process-wide ones. A late frame's wait (spun 0), a wait
    /// that only spins and one that sleeps first. A return not yet counted
    /// records nothing.
    #[cfg(feature = "metrics")]
    #[test]
    fn each_return_counts_its_lateness_and_spin() {
        static CELLS: PaceWaitCells = PaceWaitCells::new();
        let mut wait = PaceWait {
            cells: &CELLS,
            ..PaceWait::new()
        };
        let past = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .expect("a clock past its first ms");
        let waits = [
            wait.until(past),
            wait.until(Instant::now() + Duration::from_micros(100)),
            wait.until(Instant::now() + Duration::from_millis(2)),
        ];
        assert_eq!(CELLS.late.read().count, 0, "until itself records nothing");
        for waited in &waits {
            wait.count(waited);
        }
        let ns = |value: Duration| u64::try_from(value.as_nanos()).expect("a short wait");
        for (read, field) in [
            (CELLS.late.read(), waits.map(|waited| ns(waited.late()))),
            (CELLS.spun.read(), waits.map(|waited| ns(waited.spun()))),
        ] {
            assert_eq!(read.count, 3);
            assert_eq!(read.total_ns, field.iter().sum::<u64>());
            assert_eq!(Some(read.max_ns), field.iter().copied().max());
            for value in field {
                let bucket = kui_frame::pace_counters::bucket_of(value);
                assert!(read.buckets[bucket] >= 1, "{value} ns in its bucket");
            }
        }
        assert_eq!(waits[0].spun(), Duration::ZERO, "the late frame's wait");
    }

    /// The room grows by [`FLUSH_ROOM_PER_WAKE`] a held wake, past the spin
    /// and [`FLUSH_ROOM`].
    #[test]
    fn the_room_for_held_wakes_grows_with_the_wakes() {
        let base = PACE_MAX_SPIN + FLUSH_ROOM;
        let tick = Duration::from_nanos(1);
        assert!(!flush_room(base, 0));
        assert!(flush_room(base + tick, 0));
        assert!(!flush_room(base + FLUSH_ROOM_PER_WAKE * 8, 8));
        assert!(flush_room(base + FLUSH_ROOM_PER_WAKE * 8 + tick, 8));
        assert!(flush_room(Duration::MAX, usize::MAX), "it saturates");
    }

    /// A waker whose wake spins `spin` and notes when it started.
    struct Slow {
        spin: Duration,
        at: std::sync::Mutex<Option<Instant>>,
    }

    impl std::task::Wake for Slow {
        fn wake(self: std::sync::Arc<Self>) {
            let start = Instant::now();
            *self.at.lock().expect("the note") = Some(start);
            while start.elapsed() < self.spin {
                std::hint::spin_loop();
            }
        }
    }

    /// The shipped wait wakes the thread's held wakes after its first clock
    /// read, so the frame's readiness (`Waited::from`) and its work estimate
    /// leave them out, and only when it has room for them; the time they
    /// take comes out of the sleep, and the call is still made at its
    /// deadline. A late frame's wait (its call's instant has passed) has no
    /// room: it leaves them held for the present call's return. Each wait
    /// is judged by the room its own first clock read saw, so a stop of
    /// the process before that read only makes a try with no room, which
    /// is made again.
    #[test]
    fn a_wait_with_room_wakes_what_is_held_after_its_first_clock_read() {
        /// Waits made before the test gives up on one having room.
        const TRIES: u32 = 20;
        wake_defer::enable();
        let slow = std::sync::Arc::new(Slow {
            spin: Duration::from_millis(1),
            at: std::sync::Mutex::new(None),
        });
        let woke = || *slow.at.lock().expect("the note");
        let mut wait = PaceWait::new();
        let open = wake_defer::scope();
        wake_defer::wake(std::task::Waker::from(std::sync::Arc::clone(&slow)));
        // Past by 1 ms: a late frame, no hold.
        let past = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .expect("a clock past its first ms");
        let waited = wait.until(past);
        assert!(!waited.flushed, "late: not woken in the wait");
        assert_eq!((woke(), wake_defer::counts().held), (None, 1));
        // 0.5 ms left: no room.
        let waited = wait.until(Instant::now() + Duration::from_micros(500));
        assert!(!waited.flushed);
        assert_eq!((woke(), wake_defer::counts().held), (None, 1));
        // 5 ms left: room, unless a stop took it before the first read.
        let mut tries = 0;
        let waited = loop {
            assert!(tries < TRIES, "no wait of {TRIES} had room");
            tries += 1;
            let deadline = Instant::now() + Duration::from_millis(5);
            let waited = wait.until(deadline);
            assert!(Instant::now() >= deadline, "the call is not made early");
            let room = deadline
                .checked_duration_since(waited.from)
                .is_some_and(|left| flush_room(left, 1));
            assert_eq!(
                waited.flushed, room,
                "woken as its first read had room: {waited:?}"
            );
            if waited.flushed {
                break waited;
            }
            assert_eq!(
                (woke(), wake_defer::counts().held),
                (None, 1),
                "no room: held"
            );
        };
        let woke = woke().expect("woken in the wait");
        assert!(
            waited.from <= woke,
            "the readiness is read before the wake ({waited:?}, woke {woke:?})"
        );
        assert_eq!(wake_defer::counts().held, 0);
        drop(open);
    }
}
