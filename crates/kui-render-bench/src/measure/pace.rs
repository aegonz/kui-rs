//! Pacing: absolute deadlines at a display's period with real idle between
//! frames, or back to back.
//!
//! A paced frame starts at `start + k * period`; the thread sleeps until
//! then, so the GPU sees the idle a display-paced app gives it (paced, not
//! back to back, is what predicts a window). A frame that starts a whole
//! period or more late skips the slots it missed, as a display would. A
//! "paced" baseline once ran at 16-21 Hz without anyone noticing, so every
//! run reports its effective rate, and a paced run below [`VALID_FRACTION`]
//! of its target is INVALID.

use std::time::{Duration, Instant};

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
}

/// Starts frames at their deadlines and counts what it saw.
#[derive(Debug)]
pub struct Pacer {
    pace: Pace,
    next: Instant,
    /// Slots skipped because a frame started a whole period late.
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
    /// Waits that ended by spinning.
    spun: u64,
}

impl Pacer {
    pub fn new(pace: Pace) -> Self {
        Self {
            pace,
            next: Instant::now(),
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
    /// the wake-cost study's ramp-time arm (E4). The thread is running when
    /// the frame starts, so a clock that ramps within `spin` is up. Not for
    /// product use: it busy-waits on every frame.
    #[must_use]
    pub const fn spin_before(mut self, spin: Duration) -> Self {
        self.spin = spin;
        self
    }

    /// How many waits ended by spinning.
    pub const fn spun(&self) -> u64 {
        self.spun
    }

    pub const fn pace(&self) -> Pace {
        self.pace
    }

    /// Wait for the next frame's deadline (paced: the thread sleeps) and
    /// return when the frame starts.
    pub fn wait_next(&mut self) -> Start {
        let mut deadline = None;
        if let Pace::Paced { period } = self.pace {
            // Lateness is read from the frame's own deadline, before any
            // missed slots move it.
            deadline = Some(self.next);
            let now = Instant::now();
            if now < self.next && self.spin.is_zero() {
                std::thread::sleep(self.next - now);
            } else if now < self.next {
                let wake = self.next.checked_sub(self.spin).unwrap_or(now);
                if now < wake {
                    std::thread::sleep(wake - now);
                }
                while Instant::now() < self.next {
                    std::hint::spin_loop();
                }
                self.spun += 1;
            } else if now >= self.next + period {
                let late = (now - self.next).as_nanos() / period.as_nanos().max(1);
                let skipped = u32::try_from(late).unwrap_or(u32::MAX);
                self.missed += u64::from(skipped);
                self.next += period * skipped;
            }
            self.next += period;
        }
        let at = Instant::now();
        if self.measuring {
            self.frames += 1;
            self.first.get_or_insert(at);
            self.last = Some(at);
            self.excluded += std::mem::take(&mut self.pending);
        }
        Start {
            at,
            late: deadline.map_or(Duration::ZERO, |d| at.saturating_duration_since(d)),
        }
    }

    /// Stop the clock for an unmeasured interruption (a check, a probe).
    pub fn pause(&mut self) {
        self.paused = Some(Instant::now());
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
        let now = Instant::now();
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
    pub missed: u64,
    pub hz: f64,
    /// Back to back is always valid; paced needs `hz >= 0.98 * target`.
    pub valid: bool,
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn paced_frames_keep_their_rate_and_overruns_are_invalid() {
        // Real sleeps at 200 Hz, with a pause after 4 ms of a frame's work:
        // the interval across it must still read one period. The machine is
        // shared, so one clean run of three is the bar.
        let runs: Vec<Effective> = (0..3)
            .map(|_| {
                let mut pacer = Pacer::new(Pace::hz(200.0));
                pacer.wait_next();
                pacer.start_measuring();
                for i in 0..40 {
                    if i == 20 {
                        std::thread::sleep(Duration::from_millis(4));
                        pacer.pause();
                        std::thread::sleep(Duration::from_millis(20));
                        pacer.resume();
                    }
                    pacer.wait_next();
                }
                pacer.effective()
            })
            .collect();
        assert!(
            runs.iter()
                .any(|e| e.valid && (e.hz - 200.0).abs() < 2.0 && e.missed == 0),
            "{runs:?}"
        );

        let mut slow = Pacer::new(Pace::hz(200.0));
        slow.start_measuring();
        let mut latest = Duration::ZERO;
        for _ in 0..10 {
            latest = latest.max(slow.wait_next().late);
            std::thread::sleep(Duration::from_millis(12));
        }
        let bad = slow.effective();
        assert!(!bad.valid && bad.missed > 0, "{bad:?}");
        // A 12 ms frame at a 5 ms period starts the next one more than a
        // whole period after its own deadline.
        assert!(latest >= Duration::from_millis(5), "{latest:?}");
    }

    #[test]
    fn a_spin_before_the_slot_ends_every_early_wait_and_keeps_the_rate() {
        // 200 Hz with 2 ms of spin: every wait that started early spins
        // (all after the first, whose deadline is its start: the frames do
        // nothing), and the rate holds. Best of three, as above: a loaded
        // machine can wake the thread late.
        let runs: Vec<(u64, Effective)> = (0..3)
            .map(|_| {
                let mut pacer = Pacer::new(Pace::hz(200.0)).spin_before(Duration::from_millis(2));
                pacer.wait_next();
                pacer.start_measuring();
                for _ in 0..30 {
                    pacer.wait_next();
                }
                (pacer.spun(), pacer.effective())
            })
            .collect();
        assert!(
            runs.iter()
                .any(|(spun, e)| *spun == 30 && e.valid && (e.hz - 200.0).abs() < 2.0),
            "{runs:?}"
        );
        // Without it, nothing spins.
        let mut sleeping = Pacer::new(Pace::hz(200.0));
        for _ in 0..5 {
            sleeping.wait_next();
        }
        assert_eq!(sleeping.spun(), 0);
    }
}
