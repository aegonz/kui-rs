//! Pacing: absolute deadlines at a display's period with real idle between
//! frames, or back to back.
//!
//! A paced frame starts at `start + k * period`; the thread sleeps until
//! then, so the GPU sees the idle a display-paced app gives it (counsel 1,
//! item 7: paced, not back to back, predicts a window). A frame that starts
//! a whole period or more late skips the slots it missed, as a display would.
//! P1's "paced" baseline really ran at 16-21 Hz (`P1:197-201`), so every run
//! reports its effective rate, and a paced run below
//! [`VALID_FRACTION`] of its target is INVALID.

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
        match self {
            Self::Paced { period } => Some(1.0 / period.as_secs_f64()),
            Self::BackToBack => None,
        }
    }
}

/// Starts frames at their deadlines and counts what it saw.
#[derive(Debug)]
pub struct Pacer {
    pace: Pace,
    next: Instant,
    /// Slots skipped because a frame started a whole period late.
    missed: u64,
    /// Frames started.
    frames: u64,
    /// The start of the first frame after [`Self::start_measuring`].
    measured_from: Option<(Instant, u64, u64)>,
}

impl Pacer {
    pub fn new(pace: Pace) -> Self {
        Self {
            pace,
            next: Instant::now(),
            missed: 0,
            frames: 0,
            measured_from: None,
        }
    }

    pub const fn pace(&self) -> Pace {
        self.pace
    }

    /// Wait for the next frame's deadline (paced: the thread sleeps) and
    /// return the instant the frame starts.
    pub fn wait_next(&mut self) -> Instant {
        if let Pace::Paced { period } = self.pace {
            let now = Instant::now();
            if now < self.next {
                std::thread::sleep(self.next - now);
            } else if now >= self.next + period {
                let late = (now - self.next).as_nanos() / period.as_nanos().max(1);
                let skipped = u32::try_from(late).unwrap_or(u32::MAX);
                self.missed += u64::from(skipped);
                self.next += period * skipped;
            }
            self.next += period;
        }
        self.frames += 1;
        Instant::now()
    }

    /// Restart the deadlines after an unmeasured interruption: the next
    /// frame starts one period from now (the prototype re-anchors so after
    /// its inline pixel check; its adapter does the same through this).
    pub fn reanchor(&mut self) {
        if let Pace::Paced { period } = self.pace {
            self.next = Instant::now() + period;
        }
    }

    /// Mark the end of the warm-up: the effective rate and the missed slots
    /// count from the next frame on.
    pub fn start_measuring(&mut self) {
        self.measured_from = Some((Instant::now(), self.frames, self.missed));
    }

    /// Frames started, missed slots and the effective rate since
    /// [`Self::start_measuring`] (or since the start), read at `end`.
    pub fn effective(&self, end: Instant) -> Effective {
        let (from, frames0, missed0) = self.measured_from.unwrap_or((end, 0, 0));
        let frames = self.frames - frames0;
        let seconds = end.saturating_duration_since(from).as_secs_f64();
        let hz = if seconds > 0.0 {
            frames as f64 / seconds
        } else {
            0.0
        };
        Effective {
            frames,
            missed: self.missed - missed0,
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
    fn paced_frames_keep_their_rate_and_overruns_are_invalid() {
        // The machine is shared: a loaded moment may cost a slot, so one
        // clean run of three is the bar.
        let runs: Vec<Effective> = (0..3)
            .map(|_| {
                let mut pacer = Pacer::new(Pace::hz(500.0));
                pacer.wait_next();
                pacer.start_measuring();
                for _ in 0..50 {
                    pacer.wait_next();
                }
                pacer.effective(Instant::now())
            })
            .collect();
        assert!(
            runs.iter()
                .any(|ok| ok.valid && ok.hz > 490.0 && ok.missed == 0),
            "{runs:?}"
        );

        let mut slow = Pacer::new(Pace::hz(500.0));
        slow.start_measuring();
        for _ in 0..10 {
            slow.wait_next();
            std::thread::sleep(Duration::from_millis(5));
        }
        let bad = slow.effective(Instant::now());
        assert!(!bad.valid && bad.missed > 0, "{bad:?}");
    }
}
