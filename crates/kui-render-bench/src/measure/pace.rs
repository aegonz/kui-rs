//! Pacing: absolute deadlines at a display's period with real idle between
//! frames, or back to back.
//!
//! A paced frame starts at `start + k * period`; the thread sleeps until
//! then, so the GPU sees the idle a display-paced app gives it (paced, not
//! back to back, is what predicts a window). When the thread comes back for
//! its next frame a whole period or more past that frame's deadline, the
//! slots in between are skipped, as a display would. A
//! "paced" baseline once ran at 16-21 Hz without anyone noticing, so every
//! run reports its effective rate, and a paced run below [`VALID_FRACTION`]
//! of its target is INVALID.
//!
//! A missed slot is not a dropped present: a headless run presents nothing.
//! It says that the thread came back to wait a whole period or more late:
//! its frame ran long (in wait mode that includes the wait for the GPU, so a
//! slow GPU misses slots too), or the thread was held up. A late wake from
//! the pacer's own sleep is not counted at that wait ([`Start::late`] shows
//! it), only at the next one, if the thread is still a period late there.
//!
//! The pacer reads the time and waits through a [`Clock`]: [`SystemClock`]
//! in every run, and in the tests a clock that moves only when told to, so
//! a loaded machine cannot fail them (F-87, F-104).

use std::time::{Duration, Instant};

/// Where a [`Pacer`] reads the time and waits.
pub trait Clock {
    fn now(&self) -> Instant;
    /// Sleep for at least `duration`; a loaded machine wakes late.
    fn sleep(&self, duration: Duration);
    /// Busy-wait until `deadline`.
    fn spin_until(&self, deadline: Instant);
}

/// The real clock: [`Instant::now`], [`std::thread::sleep`] and a spin loop.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn spin_until(&self, deadline: Instant) {
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
    }
}

/// A paced run whose effective rate is below this fraction of its target is
/// INVALID (renderer-spine 3.3).
pub const VALID_FRACTION: f64 = 0.98;

/// How frames are started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// One frame per period, at absolute deadlines, sleeping in between.
    Paced { period: Duration },
    /// Each frame starts as soon as the previous one returns.
    BackToBack,
}

impl Pace {
    /// Paced at `hz` frames per second.
    pub fn hz(hz: f64) -> Self {
        Self::Paced {
            period: Duration::from_secs_f64(1.0 / hz),
        }
    }

    /// The target rate, or `None` back to back.
    pub fn target_hz(self) -> Option<f64> {
        self.period().map(|period| 1.0 / period.as_secs_f64())
    }

    /// The period, or `None` back to back.
    pub const fn period(self) -> Option<Duration> {
        match self {
            Self::Paced { period } => Some(period),
            Self::BackToBack => None,
        }
    }
}

/// A frame's start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub at: Instant,
    /// How long after its own deadline the frame started, whole missed
    /// periods included (zero back to back): whether the sleep woke on time,
    /// and how far an overrun pushed the frame.
    pub late: Duration,
    /// How long the wait spun before the deadline ([`Pacer::spin_before`]):
    /// zero when it slept through, or when the sleep woke after the
    /// deadline and there was nothing left to spin.
    pub spun: Duration,
}

/// Starts frames at their deadlines and counts what it saw.
#[derive(Debug)]
pub struct Pacer<C = SystemClock> {
    clock: C,
    pace: Pace,
    next: Instant,
    /// Slots skipped because the thread came to wait a whole period or more
    /// past its frame's deadline (the module docs: not dropped presents; a
    /// late wake from the wait's own sleep counts only if the next wait is a
    /// period late too).
    missed: u64,
    /// `missed` when measuring started.
    missed_before: u64,
    measuring: bool,
    /// Measured frames started.
    frames: u64,
    /// The starts of the first and the latest measured frame.
    first: Option<Instant>,
    last: Option<Instant>,
    /// Paused time between measured frame starts, and the pause not yet
    /// followed by a measured frame.
    excluded: Duration,
    pending: Duration,
    paused: Option<Instant>,
    /// Spin this long before each paced deadline instead of sleeping
    /// through it ([`Self::spin_before`]); zero sleeps.
    spin: Duration,
    /// Waits that spun before their deadline.
    spun: u64,
}

impl Pacer {
    pub fn new(pace: Pace) -> Self {
        Self::with_clock(pace, SystemClock)
    }
}

impl<C: Clock> Pacer<C> {
    /// A pacer on `clock`; the first frame's deadline is the clock's now.
    pub fn with_clock(pace: Pace, clock: C) -> Self {
        Self {
            next: clock.now(),
            clock,
            pace,
            missed: 0,
            missed_before: 0,
            measuring: false,
            frames: 0,
            first: None,
            last: None,
            excluded: Duration::ZERO,
            pending: Duration::ZERO,
            paused: None,
            spin: Duration::ZERO,
            spun: 0,
        }
    }

    /// Sleep until `spin` before each paced deadline, then spin until it:
    /// the wake study's ramp-time arm. The thread is running when
    /// the frame starts, so a clock that ramps within `spin` is up. Not for
    /// product use: it busy-waits on every frame.
    #[must_use]
    pub const fn spin_before(mut self, spin: Duration) -> Self {
        self.spin = spin;
        self
    }

    /// How many waits spun before their deadline (a sleep that woke after
    /// it does not count).
    pub const fn spun(&self) -> u64 {
        self.spun
    }

    pub const fn pace(&self) -> Pace {
        self.pace
    }

    /// Wait for the next frame's deadline (paced: the thread sleeps) and
    /// return when the frame starts.
    pub fn wait_next(&mut self) -> Start {
        let (mut deadline, mut spun) = (None, Duration::ZERO);
        if let Pace::Paced { period } = self.pace {
            // Lateness is read from the frame's own deadline, before any
            // missed slots move it.
            deadline = Some(self.next);
            let now = self.clock.now();
            if now < self.next && self.spin.is_zero() {
                self.clock.sleep(self.next - now);
            } else if now < self.next {
                let spin_from = self.next.checked_sub(self.spin).unwrap_or(now);
                if now < spin_from {
                    self.clock.sleep(spin_from - now);
                }
                let woke = self.clock.now();
                if woke < self.next {
                    self.clock.spin_until(self.next);
                    spun = self.next - woke;
                    self.spun += 1;
                }
            } else if now >= self.next + period {
                let late = (now - self.next).as_nanos() / period.as_nanos().max(1);
                let skipped = u32::try_from(late).unwrap_or(u32::MAX);
                self.missed += u64::from(skipped);
                self.next += period * skipped;
            }
            self.next += period;
        }
        let at = self.clock.now();
        if self.measuring {
            self.frames += 1;
            self.first.get_or_insert(at);
            self.last = Some(at);
            self.excluded += std::mem::take(&mut self.pending);
        }
        Start {
            at,
            late: deadline.map_or(Duration::ZERO, |d| at.saturating_duration_since(d)),
            spun,
        }
    }

    /// Stop the clock for an unmeasured interruption (a check, a probe).
    pub fn pause(&mut self) {
        self.paused = Some(self.clock.now());
    }

    /// Restart after [`Self::pause`]: the next frame starts one period from
    /// now, and the delay the pause added is left out of the effective rate.
    ///
    /// Paced, that delay is how far the next start moved: from the deadline
    /// it had (or from the pause, when the frame before it overran, so the
    /// overrun still counts) to one period after the resume. Back to back
    /// it is the pause itself.
    pub fn resume(&mut self) {
        let Some(paused) = self.paused.take() else {
            return;
        };
        let now = self.clock.now();
        let added = match self.pace {
            Pace::Paced { period } => {
                let natural = self.next.max(paused);
                self.next = now + period;
                self.next.saturating_duration_since(natural)
            }
            Pace::BackToBack => now - paused,
        };
        if self.measuring {
            self.pending += added;
        }
    }

    /// Mark the end of the warm-up: the effective rate and the missed slots
    /// count from the next frame on.
    pub fn start_measuring(&mut self) {
        self.measuring = true;
        self.missed_before = self.missed;
        self.frames = 0;
        self.first = None;
        self.last = None;
        self.excluded = Duration::ZERO;
        self.pending = Duration::ZERO;
    }

    /// The measured frames, their missed slots and their rate: frames after
    /// the first over the time from the first measured start to the last,
    /// pauses left out. Fewer than two frames give no rate.
    pub fn effective(&self) -> Effective {
        let span = match (self.first, self.last) {
            (Some(first), Some(last)) => last.saturating_duration_since(first),
            _ => Duration::ZERO,
        }
        .saturating_sub(self.excluded)
        .as_secs_f64();
        let hz = if self.frames >= 2 && span > 0.0 {
            (self.frames - 1) as f64 / span
        } else {
            0.0
        };
        Effective {
            frames: self.frames,
            missed: self.missed - self.missed_before,
            hz,
            valid: self
                .pace
                .target_hz()
                .is_none_or(|target| hz >= VALID_FRACTION * target),
        }
    }
}

/// What a run's pacing achieved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effective {
    pub frames: u64,
    /// Slots skipped (the module docs): no presents.
    pub missed: u64,
    pub hz: f64,
    /// Back to back is always valid; paced needs `hz >= 0.98 * target`.
    pub valid: bool,
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn the_rate_counts_frame_starts_and_leaves_pauses_out() {
        // Synthetic starts: 11 frames 10 ms apart with a 50 ms pause between
        // two of them read 100 Hz with no missed slot.
        let t0 = Instant::now();
        let ms = |n: u64| Duration::from_millis(n);
        let mut pacer = Pacer::new(Pace::hz(100.0));
        pacer.start_measuring();
        pacer.frames = 11;
        pacer.first = Some(t0);
        pacer.last = Some(t0 + ms(150));
        pacer.excluded = ms(50);
        let e = pacer.effective();
        assert!(
            (e.hz - 100.0).abs() < 1e-6 && e.valid && e.missed == 0,
            "{e:?}"
        );
        // The same frames with the pause counted are INVALID.
        pacer.excluded = Duration::ZERO;
        assert!(!pacer.effective().valid);
        // One frame has no rate.
        pacer.frames = 1;
        assert!(pacer.effective().hz == 0.0 && !pacer.effective().valid);
    }

    /// A clock that moves only when the test or a sleep moves it. Every
    /// sleep wakes `oversleep` late, as on a loaded machine.
    #[derive(Clone, Debug)]
    struct FakeClock {
        now: Rc<Cell<Instant>>,
        oversleep: Duration,
    }

    impl FakeClock {
        fn new(oversleep: Duration) -> Self {
            Self {
                now: Rc::new(Cell::new(Instant::now())),
                oversleep,
            }
        }

        /// A frame's work, or a pause.
        fn advance(&self, by: Duration) {
            self.now.set(self.now.get() + by);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.now.get()
        }

        fn sleep(&self, duration: Duration) {
            self.advance(duration + self.oversleep);
        }

        fn spin_until(&self, deadline: Instant) {
            self.now.set(self.now.get().max(deadline));
        }
    }

    #[test]
    fn paced_frames_keep_their_rate_and_overruns_are_invalid() {
        // On a fake clock, so the machine's load cannot fail it (F-87,
        // F-104). 200 Hz, every sleep waking 1 ms late, and a pause after
        // 4 ms of a frame's work: the interval across the pause still reads
        // one period, and a wake under a period late misses no slot.
        let ms = Duration::from_millis;
        let clock = FakeClock::new(ms(1));
        let mut pacer = Pacer::with_clock(Pace::hz(200.0), clock.clone());
        pacer.wait_next();
        pacer.start_measuring();
        for i in 0..40 {
            if i == 20 {
                clock.advance(ms(4));
                pacer.pause();
                clock.advance(ms(20));
                pacer.resume();
            }
            pacer.wait_next();
        }
        let e = pacer.effective();
        assert!(
            e.valid && e.frames == 40 && e.missed == 0 && (e.hz - 200.0).abs() < 1e-6,
            "{e:?}"
        );

        // 12 ms frames at a 5 ms period: ten starts 12 ms apart span 108 ms
        // and take 22 slots, 12 of them missed, at 1000 / 12 Hz. The latest
        // start is 11 ms after its own deadline, more than a whole period.
        let clock = FakeClock::new(Duration::ZERO);
        let mut slow = Pacer::with_clock(Pace::hz(200.0), clock.clone());
        slow.start_measuring();
        let mut latest = Duration::ZERO;
        for _ in 0..10 {
            latest = latest.max(slow.wait_next().late);
            clock.advance(ms(12));
        }
        let bad = slow.effective();
        assert!(
            !bad.valid && bad.missed == 12 && (bad.hz - 1000.0 / 12.0).abs() < 1e-6,
            "{bad:?}"
        );
        assert_eq!(latest, ms(11));
    }

    #[test]
    fn a_spin_before_the_slot_ends_every_early_wait_and_keeps_the_rate() {
        // On a fake clock, 100 Hz with 6 ms of spin and frames that do
        // nothing: every wait after the first (whose deadline is its start)
        // sleeps until 6 ms before its deadline, wakes 1 ms late and spins
        // the other 5 ms. The count is the waits that spun, and the rate
        // holds.
        let ms = Duration::from_millis;
        let spin_run = |spin: Duration, oversleep: Duration| {
            let clock = FakeClock::new(oversleep);
            let mut pacer = Pacer::with_clock(Pace::hz(100.0), clock).spin_before(spin);
            pacer.wait_next();
            pacer.start_measuring();
            let done: Vec<Duration> = (0..20).map(|_| pacer.wait_next().spun).collect();
            (pacer.spun(), done, pacer.effective())
        };
        let (spun, done, e) = spin_run(ms(6), ms(1));
        assert!(
            spun == 20 && done.iter().all(|d| *d == ms(5)),
            "{spun} {done:?}"
        );
        assert!(
            e.valid && e.missed == 0 && (e.hz - 100.0).abs() < 1e-6,
            "{e:?}"
        );
        // A sleep that wakes later than the spin finds the deadline passed:
        // those waits spun nothing and are not counted.
        let (spun, done, e) = spin_run(ms(6), ms(7));
        assert!(
            spun == 0 && done.iter().all(Duration::is_zero),
            "{spun} {done:?}"
        );
        assert!(e.valid && e.missed == 0, "{e:?}");
        // Without it, nothing spins.
        let mut sleeping = Pacer::with_clock(Pace::hz(200.0), FakeClock::new(ms(1)));
        for _ in 0..5 {
            sleeping.wait_next();
        }
        assert_eq!(sleeping.spun(), 0);
        // The real clock's spin returns at its deadline, never before.
        let deadline = Instant::now() + ms(1);
        SystemClock.spin_until(deadline);
        assert!(Instant::now() >= deadline);
    }
}
