//! Stage budgets derived from the period, the windowed p95 of the serial
//! stage cost u+h+r+g, and the late-latch point
//! L(k) = V(k+1) − (p95(u+h+r+g) + m).

use std::time::{Duration, Instant};

/// The period the ADR-047 budgets are written for (120 Hz).
pub const REFERENCE_PERIOD: Duration = Duration::from_nanos(8_333_333);

/// The WindowServer latch reserve m (ADR-047: ≥ 1.5 ms, an estimate). It is
/// a compositor property, so it does not scale with the period.
pub const LATCH_RESERVE: Duration = Duration::from_micros(1_500);

/// Samples kept by [`StageCostEstimator`].
pub const STAGE_COST_WINDOW: usize = 64;

/// Samples needed before the estimator trusts its p95 over the seed.
pub const MIN_STAGE_COST_SAMPLES: usize = 8;

const UI_BUDGET_120: Duration = Duration::from_millis(2);
const RENDER_BUDGET_120: Duration = Duration::from_millis(2);
const GPU_BUDGET_120: Duration = Duration::from_micros(2_500);

/// Steady-p99 stage budgets for one period (ADR-047 "Budgets").
///
/// At 120 Hz they are u 2.0, r 2.0 and g 2.5 ms. Every budget scales with
/// T/8.333 ms, so they double at 60 Hz. The input guards (input→present-call
/// p50 ≤ 2.0 and p99 ≤ 4.0 ms) and the latch reserve do not scale and are
/// not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageBudgets {
    /// UI produce (u).
    pub ui: Duration,
    /// Render-thread CPU (r).
    pub render: Duration,
    /// GPU execution (g).
    pub gpu: Duration,
}

impl StageBudgets {
    /// The budgets for refresh period `period`.
    pub fn for_period(period: Duration) -> Self {
        Self {
            ui: scale(UI_BUDGET_120, period),
            render: scale(RENDER_BUDGET_120, period),
            gpu: scale(GPU_BUDGET_120, period),
        }
    }

    /// u + r + g: 6.5 ms at 120 Hz. This seeds the latch estimate before
    /// any cost sample exists.
    pub fn serial(&self) -> Duration {
        self.ui + self.render + self.gpu
    }
}

fn scale(budget: Duration, period: Duration) -> Duration {
    let scaled = budget.as_nanos() * period.as_nanos() / REFERENCE_PERIOD.as_nanos();
    Duration::from_nanos(u64::try_from(scaled).unwrap_or(u64::MAX))
}

/// Windowed p95 of the serial stage cost u+h+r+g, seeded until
/// [`MIN_STAGE_COST_SAMPLES`] samples exist. Allocation-free.
#[derive(Clone, Debug)]
pub struct StageCostEstimator {
    samples_ns: [u64; STAGE_COST_WINDOW],
    len: usize,
    next: usize,
    seed: Duration,
    p95: Duration,
}

impl StageCostEstimator {
    /// An estimator that reports `seed` until it has enough samples.
    pub const fn new(seed: Duration) -> Self {
        Self {
            samples_ns: [0; STAGE_COST_WINDOW],
            len: 0,
            next: 0,
            seed,
            p95: seed,
        }
    }

    /// Replace the seed (the period changed).
    pub fn set_seed(&mut self, seed: Duration) {
        self.seed = seed;
        self.recompute();
    }

    /// Record one frame's serial cost.
    pub fn record(&mut self, serial: Duration) {
        self.samples_ns[self.next] = u64::try_from(serial.as_nanos()).unwrap_or(u64::MAX);
        self.next = (self.next + 1) % STAGE_COST_WINDOW;
        self.len = (self.len + 1).min(STAGE_COST_WINDOW);
        self.recompute();
    }

    /// Samples currently in the window.
    pub const fn sample_count(&self) -> usize {
        self.len
    }

    /// The p95 of the window, or the seed while it holds fewer than
    /// [`MIN_STAGE_COST_SAMPLES`] samples.
    pub const fn p95(&self) -> Duration {
        self.p95
    }

    fn recompute(&mut self) {
        if self.len < MIN_STAGE_COST_SAMPLES {
            self.p95 = self.seed;
            return;
        }
        let mut sorted = self.samples_ns;
        let window = &mut sorted[..self.len];
        window.sort_unstable();
        // Nearest rank: the ceil(0.95·n)-th smallest sample.
        let rank = (95 * self.len).div_ceil(100);
        self.p95 = Duration::from_nanos(window[rank - 1]);
    }
}

/// L(k) = `target` − (`serial_estimate` + `latch_reserve`), never before
/// `begin`.
pub fn latch_point(
    begin: Instant,
    target: Instant,
    serial_estimate: Duration,
    latch_reserve: Duration,
) -> Instant {
    target
        .checked_sub(serial_estimate + latch_reserve)
        .map_or(begin, |latch| latch.max(begin))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        LATCH_RESERVE, MIN_STAGE_COST_SAMPLES, REFERENCE_PERIOD, STAGE_COST_WINDOW, StageBudgets,
        StageCostEstimator, latch_point,
    };

    const SIXTY: Duration = Duration::from_nanos(16_666_666);

    #[test]
    fn budgets_at_120_hz_match_adr_047() {
        let budgets = StageBudgets::for_period(REFERENCE_PERIOD);
        assert_eq!(budgets.ui, Duration::from_millis(2));
        assert_eq!(budgets.render, Duration::from_millis(2));
        assert_eq!(budgets.gpu, Duration::from_micros(2_500));
        assert_eq!(budgets.serial(), Duration::from_micros(6_500));
    }

    #[test]
    fn budgets_double_at_60_hz() {
        // SIXTY is exactly 2 × REFERENCE_PERIOD, so the scaling is exact.
        let budgets = StageBudgets::for_period(SIXTY);
        assert_eq!(budgets.ui, Duration::from_millis(4));
        assert_eq!(budgets.render, Duration::from_millis(4));
        assert_eq!(budgets.gpu, Duration::from_millis(5));
        assert_eq!(budgets.serial(), Duration::from_millis(13));
    }

    #[test]
    fn the_estimator_reports_the_seed_until_it_has_enough_samples() {
        let seed = Duration::from_micros(6_500);
        let mut estimator = StageCostEstimator::new(seed);
        for _ in 0..MIN_STAGE_COST_SAMPLES - 1 {
            estimator.record(Duration::from_micros(900));
            assert_eq!(estimator.p95(), seed);
        }
        estimator.record(Duration::from_micros(900));
        assert_eq!(estimator.p95(), Duration::from_micros(900));
    }

    #[test]
    fn the_estimator_takes_the_nearest_rank_p95_of_its_window() {
        let mut estimator = StageCostEstimator::new(Duration::from_millis(6));
        for micros in 1..=100_u64 {
            estimator.record(Duration::from_micros(micros));
        }
        assert_eq!(estimator.sample_count(), STAGE_COST_WINDOW);
        // The window holds 37..=100 µs; rank ceil(0.95 * 64) = 61 → 97 µs.
        assert_eq!(estimator.p95(), Duration::from_micros(97));
    }

    #[test]
    fn a_new_seed_applies_only_while_samples_are_short() {
        let mut estimator = StageCostEstimator::new(Duration::from_millis(6));
        estimator.set_seed(Duration::from_millis(13));
        assert_eq!(estimator.p95(), Duration::from_millis(13));
        for _ in 0..MIN_STAGE_COST_SAMPLES {
            estimator.record(Duration::from_millis(1));
        }
        estimator.set_seed(Duration::from_millis(6));
        assert_eq!(estimator.p95(), Duration::from_millis(1));
    }

    #[test]
    fn the_latch_point_leaves_the_estimate_and_the_reserve_before_the_target() {
        let begin = Instant::now();
        let target = begin + REFERENCE_PERIOD;
        let latch = latch_point(begin, target, Duration::from_millis(2), LATCH_RESERVE);
        assert_eq!(target - latch, Duration::from_micros(3_500));
        // The seed (6.5 ms) plus m (1.5 ms) leaves 0.333 ms after V(k).
        let seeded = latch_point(begin, target, Duration::from_micros(6_500), LATCH_RESERVE);
        assert_eq!(seeded - begin, Duration::from_nanos(333_333));
        // An estimate longer than the slot clamps to V(k).
        assert_eq!(
            latch_point(begin, target, Duration::from_millis(9), LATCH_RESERVE),
            begin
        );
    }
}
