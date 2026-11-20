//! The frame thread's wait for the pacer's present-call instant (PACE-2).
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

use std::time::{Duration, Instant};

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

/// What one [`PaceWait::until`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waited {
    /// How long after the deadline it returned.
    pub late: Duration,
    /// How long it spun, from the spin's start to its return.
    pub spun: Duration,
    /// The sleeps it took.
    pub sleeps: u32,
}

/// A frame thread's precise wait. Owned by the thread that waits; it reads
/// the clock, and allocates nothing.
#[derive(Clone, Debug)]
pub struct PaceWait {
    stretch: f64,
    #[cfg(target_os = "macos")]
    timebase: mach::Timebase,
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
        }
    }

    /// The overshoot fraction the sleeps allow for now.
    pub const fn stretch(&self) -> f64 {
        self.stretch
    }

    /// Return at `deadline`: sleep while more than [`PACE_MAX_SPIN`] is
    /// left, then spin. A deadline already past returns at once.
    pub fn until(&mut self, deadline: Instant) -> Waited {
        let mut waited = Waited::default();
        loop {
            let now = Instant::now();
            let Some(left) = deadline
                .checked_duration_since(now)
                .filter(|left| !left.is_zero())
            else {
                waited.late = now.saturating_duration_since(deadline);
                return waited;
            };
            if left <= PACE_MAX_SPIN {
                while Instant::now() < deadline {
                    std::hint::spin_loop();
                }
                let end = Instant::now();
                waited.spun = end - now;
                waited.late = end - deadline;
                return waited;
            }
            let sleep = (left - PACE_MAX_SPIN).div_f64(1.0 + self.stretch);
            self.sleep(sleep);
            waited.sleeps += 1;
            if sleep >= MIN_MEASURED_SLEEP {
                let over = Instant::now()
                    .saturating_duration_since(now + sleep)
                    .as_secs_f64();
                self.stretch = (self.stretch * STRETCH_DECAY)
                    .max(over / sleep.as_secs_f64())
                    .min(MAX_STRETCH);
            }
        }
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

/// The calling thread's CPU time (user and system), or `None` where it
/// cannot be read (off macOS). For the frame thread's CPU reports.
pub fn thread_cpu_time() -> Option<Duration> {
    #[cfg(target_os = "macos")]
    return mach::thread_cpu_time();
    #[cfg(not(target_os = "macos"))]
    None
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

    /// `CLOCK_THREAD_CPUTIME_ID` (`<time.h>`).
    const CLOCK_THREAD_CPUTIME_ID: u32 = 16;

    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_wait_until(deadline: u64) -> i32;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
        fn clock_gettime_nsec_np(clock_id: u32) -> u64;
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

    pub(super) fn thread_cpu_time() -> Option<Duration> {
        // SAFETY: a plain call on a clock id; it returns 0 on failure.
        let ns = unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) };
        (ns > 0).then(|| Duration::from_nanos(ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wait spins only its last [`PACE_MAX_SPIN`]: the spin's wall time
    /// is at most the cap plus however late the wait returned, and every
    /// wait longer than the cap sleeps first. Its median return is within
    /// 0.1 ms of the deadline (a loose bound: other tests share the
    /// machine).
    #[test]
    fn a_wait_sleeps_then_spins_no_more_than_the_cap() {
        let mut wait = PaceWait::new();
        let mut late = Vec::new();
        for i in 0..40_u32 {
            let lead = Duration::from_micros(400 + 150 * u64::from(i % 20));
            let deadline = Instant::now() + lead;
            let waited = wait.until(deadline);
            assert!(Instant::now() >= deadline);
            assert!(
                waited.spun <= PACE_MAX_SPIN + waited.late,
                "spun {:?} on a {lead:?} wait ({waited:?})",
                waited.spun
            );
            assert!(
                waited.sleeps >= 1,
                "a {lead:?} wait sleeps first: {waited:?}"
            );
            late.push(waited.late);
        }
        late.sort_unstable();
        assert!(
            late[late.len() / 2] < Duration::from_micros(100),
            "median lateness {:?} ({late:?})",
            late[late.len() / 2]
        );
        assert!(wait.stretch() <= MAX_STRETCH);
    }

    /// A deadline already past returns at once, neither sleeping nor
    /// spinning; one inside the cap spins without a sleep.
    #[test]
    fn a_past_deadline_returns_at_once_and_a_near_one_only_spins() {
        let mut wait = PaceWait::new();
        let past = Instant::now();
        let waited = wait.until(past);
        assert_eq!((waited.sleeps, waited.spun), (0, Duration::ZERO));
        let near = Instant::now() + Duration::from_micros(100);
        let waited = wait.until(near);
        assert_eq!(waited.sleeps, 0);
        assert!(Instant::now() >= near);
    }

    /// The frame thread's CPU time reads on macOS and grows with work.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_threads_cpu_time_grows_with_its_work() {
        let before = thread_cpu_time().expect("a thread CPU time");
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(5) {
            std::hint::spin_loop();
        }
        let after = thread_cpu_time().expect("a thread CPU time");
        assert!(
            after - before >= Duration::from_millis(3),
            "{before:?} -> {after:?}"
        );
    }
}
