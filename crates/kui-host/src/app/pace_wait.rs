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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waited {
    /// When it started: its first clock read.
    pub from: Instant,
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
        let from = Instant::now();
        let mut waited = Waited {
            from,
            late: Duration::ZERO,
            spun: Duration::ZERO,
            sleeps: 0,
        };
        let mut now = from;
        loop {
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
                waited.spun <= PACE_MAX_SPIN + waited.late,
                "spun {:?} on a {lead:?} wait ({waited:?})",
                waited.spun
            );
            let left = deadline.saturating_duration_since(waited.from);
            assert_eq!(
                waited.sleeps >= 1,
                left > PACE_MAX_SPIN,
                "{left:?} left at the start of a {lead:?} wait: {waited:?}"
            );
            late.push(waited.late);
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
        assert!(wait.stretch() <= MAX_STRETCH);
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
        assert_eq!((waited.sleeps, waited.spun), (0, Duration::ZERO));
        let near = Instant::now() + Duration::from_micros(100);
        let waited = wait.until(near);
        assert_eq!(waited.sleeps, 0);
        assert!(Instant::now() >= near);
    }
}
