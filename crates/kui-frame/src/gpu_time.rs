//! The predicted GPU time of the next frame (ADR-050, F-165): what the
//! pacer plans the frame's GPU end from.
//!
//! The host measures each frame's G-time, from its submit's return to the
//! frame's GPU end (by default the latest end of its own command buffers,
//! else a sentinel committed after it: kui-host's `gpu_completion`), and a
//! later frame's present reads it back.
//! [`GpuTimes`] keeps the newest [`GPU_TIMES`] of them in a fixed ring. The
//! prediction for the next frame is
//!
//! `max(min(q of the newest 64, max of the newest 16), median of the newest 8)`
//!
//! with q the 0.9 quantile ([`GPU_QUANTILE_PERMILLE`]), once at least
//! [`GPU_KNOWN_MIN`] times are known; before that there is none, and the
//! pacer plans the frame at its key's start (a cold frame).
//! The evidence is PACE-4's window runs (in the orchestrator's audits,
//! `first-light/pace4`: plan 2's `runs-arms` and `runs-arms-2`, plan 3's
//! `runs-plan3`), read offline by `f165-proof.md`.
//! - **The quantile** is the base the offline proof read (f165-proof.md
//!   section 2): its error, the frame's G-time less the prediction, had a
//!   p99 of 172, 94 and 116 us on plan 2's panel, DELL and LG frames.
//! - **The rise** (the median of the newest [`GPU_RISE_FRAMES`]) follows a
//!   step up once half of them hold it, not a tenth of the window: on the
//!   proof's 400 us step it took the panel's expected misses over the 128
//!   frames after it from 0.80 to 0.51, and the DELL's from 25.6 to 17.9.
//! - **The cap** (the max of the newest [`GPU_CAP_FRAMES`]) lets a GPU event
//!   go once 16 frames after it are known, not 64: uncapped, plan 3's
//!   full-screen run on the panel held 9.1 % of its frames at the 3/4 T
//!   ceiling, 159 of them with a normal GPU time of their own; capped, 6.9 %
//!   and 81. Sixteen frames are 133, 97 and 213 ms on the panel, the DELL and
//!   the LG (F-183 asks for 0.25 s). Picked on held-out frames
//!   (`evidence/f165/predictor-pick.md`): at equal risk on plan 3, the capped
//!   predictor called 208, 19 and 16 us later than the fixed m (panel, DELL,
//!   LG) where the uncapped one called 160, 9 and 5 us later, and the 400 us
//!   step cost 0.88, 17.9 and 0.23 expected misses.
//!
//! The ring allocates nothing; a prediction copies at most 64 values to the
//! stack and selects two order statistics in them.

/// G-times the ring keeps (the quantile's window).
pub const GPU_TIMES: usize = 64;

/// The quantile of the window the prediction starts from, in thousandths.
pub const GPU_QUANTILE_PERMILLE: usize = 900;

/// The newest G-times whose maximum caps the quantile.
pub const GPU_CAP_FRAMES: usize = 16;

/// The newest G-times whose median the prediction is at least.
pub const GPU_RISE_FRAMES: usize = 8;

/// G-times known before there is a prediction.
pub const GPU_KNOWN_MIN: usize = 8;

/// Predictions after a clear whose median is the one-sided plan's g_ref.
///
/// The plan ([`crate::PacePlan::OneSided`]) takes as its slow baseline the
/// median of the first 256 predictions, as the offline proof did
/// (f165-proof.md section 11; about 2.2 s at 120 Hz). The median of the
/// newest 64 G-times, which it took before (F-245), is not the same
/// baseline: a prediction sits near the window's 0.9 quantile, above the
/// median G-time, and the fallback added that gap to its frames' lead (a
/// mean 217, 94 and 80 µs on the panel, the DELL and the LG in the F-165
/// window, against the proof's 32, 7 and 46 µs).
pub const GPU_REF_FRAMES: u32 = 256;

/// The newest G-times of one window's frames, oldest overwritten first.
#[derive(Clone, Debug)]
pub struct GpuTimes {
    ring: [u64; GPU_TIMES],
    len: usize,
    /// The slot the next time goes to.
    next: usize,
    /// Times pushed since the last clear, saturating.
    pushed: u32,
}

impl Default for GpuTimes {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuTimes {
    /// No time known.
    pub const fn new() -> Self {
        Self {
            ring: [0; GPU_TIMES],
            len: 0,
            next: 0,
            pushed: 0,
        }
    }

    /// One frame's G-time, ns.
    pub const fn push(&mut self, gpu_ns: u64) {
        self.ring[self.next] = gpu_ns;
        self.next = (self.next + 1) % GPU_TIMES;
        if self.len < GPU_TIMES {
            self.len += 1;
        }
        self.pushed = self.pushed.saturating_add(1);
    }

    /// Forget every time: a new display or presentation path has another
    /// surface, and its GPU work is not the old one's.
    pub const fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
        self.pushed = 0;
    }

    /// Times pushed since the last clear (saturating).
    pub const fn pushed(&self) -> u32 {
        self.pushed
    }

    /// Times known.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether none is known.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The newest `n` times (at most those known), oldest first, copied to
    /// `out`; returns how many.
    fn newest(&self, n: usize, out: &mut [u64; GPU_TIMES]) -> usize {
        let n = n.min(self.len);
        let start = (self.next + GPU_TIMES - n) % GPU_TIMES;
        let first = n.min(GPU_TIMES - start);
        out[..first].copy_from_slice(&self.ring[start..start + first]);
        out[first..n].copy_from_slice(&self.ring[..n - first]);
        n
    }

    /// The median of the newest [`GPU_TIMES`], ns; `None` while fewer than
    /// [`GPU_KNOWN_MIN`] are known.
    pub fn median_ns(&self) -> Option<u64> {
        if self.len < GPU_KNOWN_MIN {
            return None;
        }
        let mut times = [0; GPU_TIMES];
        let n = self.newest(GPU_TIMES, &mut times);
        Some(order_statistic(&mut times[..n], 500))
    }

    /// The predicted G-time of the next frame, ns: see the module docs.
    /// `None` while fewer than [`GPU_KNOWN_MIN`] are known.
    pub fn predict_ns(&self) -> Option<u64> {
        self.predict().map(|prediction| prediction.predicted_ns)
    }

    /// The prediction and the median it is at least ([`GpuPrediction`]);
    /// `None` while fewer than [`GPU_KNOWN_MIN`] are known.
    pub fn predict(&self) -> Option<GpuPrediction> {
        if self.len < GPU_KNOWN_MIN {
            return None;
        }
        let mut times = [0; GPU_TIMES];
        let n = self.newest(GPU_TIMES, &mut times);
        // The newest are at the end; read the cap and the rise before the
        // selection reorders them.
        let cap = times[n.saturating_sub(GPU_CAP_FRAMES)..n]
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let mut rise = [0; GPU_RISE_FRAMES];
        let rise_n = n.min(GPU_RISE_FRAMES);
        rise[..rise_n].copy_from_slice(&times[n - rise_n..n]);
        let median = order_statistic(&mut rise[..rise_n], 500);
        let quantile = order_statistic(&mut times[..n], GPU_QUANTILE_PERMILLE);
        Some(GpuPrediction {
            predicted_ns: quantile.min(cap).max(median),
            recent_median_ns: median,
        })
    }
}

/// The next frame's predicted G-time, with the median of the newest
/// [`GPU_RISE_FRAMES`] that it is at least.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuPrediction {
    /// g_hat, ns (see the module docs).
    pub predicted_ns: u64,
    /// The median of the newest [`GPU_RISE_FRAMES`] G-times, ns: what an
    /// end-lead key anchors E from (two slow frames among the first eight
    /// to sixteen move it not at all, where they set the 0.9 quantile).
    pub recent_median_ns: u64,
}

/// The `permille` quantile of `values` by the nearest rank,
/// `round(q·(n − 1))`, as the offline proof reads it; reorders `values`.
pub(crate) fn order_statistic(values: &mut [u64], permille: usize) -> u64 {
    let Some(last) = values.len().checked_sub(1) else {
        return 0;
    };
    let rank = (permille * last + 500) / 1_000;
    *values.select_nth_unstable(rank).1
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: u64 = 1_000;

    fn filled(times: &[u64]) -> GpuTimes {
        let mut ring = GpuTimes::new();
        for &time in times {
            ring.push(time);
        }
        ring
    }

    #[test]
    fn nothing_is_predicted_before_eight_times() {
        let mut ring = GpuTimes::new();
        for _ in 1..GPU_KNOWN_MIN {
            ring.push(US);
            assert_eq!(ring.predict_ns(), None);
        }
        ring.push(US);
        assert_eq!(ring.predict_ns(), Some(US));
        ring.clear();
        assert!(ring.is_empty());
        assert_eq!(ring.predict_ns(), None);
    }

    /// The prediction is the window's 0.9 quantile (rank round(0.9 · 63) =
    /// 57 of 64), unless the newest 16 all sit below it.
    #[test]
    fn the_quantile_holds_unless_the_newest_sixteen_sit_below_it() {
        let run = |time: u64, n: usize| std::iter::repeat_n(time * US, n);
        // Ranks 57..=62 hold 2 ms, and the newest 16 hold a 3 ms frame.
        let times: Vec<u64> = run(2_000, 7)
            .chain(run(1_000, 41))
            .chain(run(3_000, 1))
            .chain(run(1_000, 15))
            .collect();
        assert_eq!(filled(&times).predict_ns(), Some(2_000 * US));
        // The 2 ms frames are older than the newest 16: the cap, 1 ms.
        let times: Vec<u64> = run(2_000, 7).chain(run(1_000, 57)).collect();
        assert_eq!(filled(&times).predict_ns(), Some(1_000 * US));
    }

    /// A GPU step up is followed once half of the newest eight hold it.
    #[test]
    fn a_step_up_is_followed_by_the_newest_eight() {
        let mut ring = filled(&[1_000 * US; GPU_TIMES]);
        for k in 1..=GPU_RISE_FRAMES {
            ring.push(1_400 * US);
            let expected = if k >= GPU_RISE_FRAMES / 2 {
                1_400 * US
            } else {
                1_000 * US
            };
            assert_eq!(ring.predict_ns(), Some(expected), "after {k}");
        }
    }

    /// A GPU event lets go once 16 normal frames after it are known, not 64.
    #[test]
    fn an_event_lets_go_after_sixteen_frames() {
        let mut ring = filled(&[1_000 * US; GPU_TIMES]);
        for _ in 0..8 {
            ring.push(9_000 * US);
        }
        assert_eq!(ring.predict_ns(), Some(9_000 * US));
        for k in 1..=GPU_CAP_FRAMES {
            ring.push(1_000 * US);
            let expected = if k < GPU_CAP_FRAMES {
                9_000 * US
            } else {
                1_000 * US
            };
            assert_eq!(ring.predict_ns(), Some(expected), "after {k}");
        }
    }

    /// The median and the count since a clear, which the one-sided plan's
    /// baseline waits for.
    /// The prediction carries the median of the newest eight beside g_hat:
    /// two slow frames among the first eight raise the 0.9 quantile, not the
    /// median.
    #[test]
    fn the_prediction_carries_the_recent_median() {
        let mut times = GpuTimes::new();
        for gpu in [4_000, 4_000, 1_400, 1_400, 1_400, 1_400, 1_400, 1_400] {
            times.push(gpu);
        }
        assert_eq!(
            times.predict(),
            Some(GpuPrediction {
                predicted_ns: 4_000,
                recent_median_ns: 1_400,
            })
        );
        assert_eq!(times.predict_ns(), Some(4_000));
    }

    #[test]
    fn the_median_and_the_count_since_a_clear() {
        let mut ring = GpuTimes::new();
        for t in 1..=7 {
            ring.push(t * US);
        }
        assert_eq!(ring.median_ns(), None);
        ring.push(8 * US);
        // Rank round(0.5 · 7) = 4 (of 0..=7): the fifth smallest.
        assert_eq!(ring.median_ns(), Some(5 * US));
        assert_eq!(ring.pushed(), 8);
        for _ in 0..GPU_TIMES {
            ring.push(2 * US);
        }
        assert_eq!(ring.median_ns(), Some(2 * US));
        assert_eq!(ring.pushed(), 72);
        ring.clear();
        assert_eq!((ring.pushed(), ring.median_ns()), (0, None));
    }

    /// The ring keeps the newest 64, oldest first: a frame 64 times old
    /// ages out of the quantile.
    #[test]
    fn the_ring_keeps_the_newest_sixty_four() {
        let mut ring = GpuTimes::new();
        for t in 1..=GPU_TIMES as u64 + 7 {
            ring.push(t * US);
        }
        assert_eq!(ring.len(), GPU_TIMES);
        let mut out = [0; GPU_TIMES];
        assert_eq!(ring.newest(3, &mut out), 3);
        assert_eq!(out[..3], [69 * US, 70 * US, 71 * US]);
        assert_eq!(ring.newest(GPU_TIMES, &mut out), GPU_TIMES);
        assert_eq!(out[0], 8 * US, "the oldest kept");
    }
}
