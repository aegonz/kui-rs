//! Stage budgets derived from the period (rule R1), the windowed p95 of
//! the serial stage cost u+r+g, and the late-latch point
//! L(k) = V(k+1) − (p95(u+r+g) + m + h + a).

use std::time::{Duration, Instant};

/// The period the reference budgets were written at (120 Hz); see [`StageBudgets::for_period`].
pub const REFERENCE_PERIOD: Duration = Duration::from_nanos(8_333_333);

/// The default WindowServer latch reserve m, 1.5 ms.
///
/// A scheduler starts with it before the window's learned reserve
/// ([`crate::ReserveController`]) moves it, per display and frame latency,
/// from where frames really landed (ADR-047 amendment, L5 (2026-11-19)).
///
/// An absolute value at every rate, so it does not scale with the period.
/// [`StageBudgets::for_period`] keeps a frame's whole serial chain inside T
/// when T ≥ m + h + a = 1.8 ms.
pub const LATCH_RESERVE: Duration = Duration::from_micros(1_500);

/// Samples kept by [`StageCostEstimator`].
pub const STAGE_COST_WINDOW: usize = 64;

/// Samples needed before the estimator trusts its p95 over the seed.
pub const MIN_STAGE_COST_SAMPLES: usize = 8;

/// The handoff and drawable-acquire budgets, h ≤ 0.1 ms and a ≤ 0.2 ms
/// (frame-budget model §2.2). They are absolute, like m.
///
/// No host reports them as separate `SchedulerEvent::StageCosts` components.
/// h is the
/// publish → render-thread wake, and a is the render thread's drawable
/// acquire. The present path takes and checks the newest publication, then
/// acquires, and r is the check's own time plus the time from the end of
/// the selection, after the acquire, to the present call's return, so r
/// holds neither; the late latch reserves h and a on their own
/// ([`latch_reserve`]).
pub const HANDOFF_AND_ACQUIRE: Duration = Duration::from_micros(300);

/// u + r + g at the reference period (ADR-047: 6.5 ms).
const SERIAL_120: Duration = Duration::from_micros(6_500);

/// The transition maxima at the reference period (ADR-047 rule R2): u, r
/// and g of a transition frame, whose critical path may take 2T − m.
const TRANSITION_UI_120: Duration = Duration::from_millis(6);
const TRANSITION_RENDER_120: Duration = Duration::from_millis(5);
const TRANSITION_GPU_120: Duration = Duration::from_millis(4);

/// The reserve L(k) keeps between the estimated u + r + g and the target
/// vsync: m + h + a (rule R1).
///
/// `m` is the WindowServer latch reserve (`SchedulerConfig::latch_reserve`,
/// learned per window: ADR-047 amendment, L5 (2026-11-19)).
///
/// So L(k) = V(k+1) − (p95(u + r + g) + m + h + a), and a frame that
/// starts at L(k) and spends its whole chain u + h + a + r + g still
/// leaves m before V(k+1).
pub const fn latch_reserve(m: Duration) -> Duration {
    m.saturating_add(HANDOFF_AND_ACQUIRE)
}

/// Steady-p99 stage budgets for one period (ADR-047 "Budgets", rule R1).
///
/// The serial budget is S(T) = min(0.78·T, T − m − h − a), split
/// u : r : g = 4 : 4 : 5, so u + h + r + a + g + m fits in T when
/// T ≥ m + h + a. With the default m ([`LATCH_RESERVE`]): at 120 Hz that
/// is u 2.0, r 2.0 and g 2.5 ms, and at 60 Hz exactly double; above about
/// 122 Hz the absolute terms govern (0.73 / 0.73 / 0.91 ms at 240 Hz),
/// and m + h + a is 1.8 ms. These budgets are designed for the
/// 60–240 Hz rates certified by ADR-046 decision 31. At the 400 Hz
/// ceiling (`vsync::MIN_PERIOD`, 2.5 ms) and m = 1.5 ms they leave 0.7 ms
/// for u + r + g, so every stage budget is positive. The input guards
/// (input→present-call p50 ≤ 2.0 and p99 ≤ 4.0 ms) do not scale and are not here.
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
    /// The budgets for refresh period `period` with WindowServer latch
    /// reserve `m` (rule R1): S(T) = min(0.78·T, T − m − h − a).
    ///
    /// The scheduler passes the m in force (`SchedulerConfig::latch_reserve`,
    /// learned per window: ADR-047 amendment, L5 (2026-11-19)); a host that
    /// only needs a stage's budget passes [`LATCH_RESERVE`]. A larger m
    /// shrinks the stages, never the reserve. The design range is
    /// 60–240 Hz; `vsync::MIN_PERIOD` keeps T above m + h + a for the
    /// default m.
    pub fn for_period(period: Duration, m: Duration) -> Self {
        let linear = scale(SERIAL_120, period);
        let feasible = period.saturating_sub(latch_reserve(m));
        let serial = linear.min(feasible);
        let ui = serial * 4 / 13;
        let render = serial * 4 / 13;
        Self {
            ui,
            render,
            gpu: serial - ui - render,
        }
    }

    /// u + r + g, S(T): 6.5 ms at 120 Hz. This seeds the latch estimate
    /// before any cost sample exists; L(k) adds [`latch_reserve`] to it.
    pub fn serial(&self) -> Duration {
        self.ui + self.render + self.gpu
    }

    /// The transition maxima for refresh period `period` with WindowServer
    /// latch reserve `m` (ADR-047 rule R2): u ≤ 6 ms, r ≤ 5 ms and g ≤ 4 ms
    /// at 120 Hz, each scaled by k_tr(T) = min(T/T₁₂₀, (2T − m)/(2T₁₂₀ − m)),
    /// so a transition frame's critical path stays within 2T − m.
    ///
    /// With the default m ([`LATCH_RESERVE`]) k_tr is 2.0 at 60 Hz, 1.0 at
    /// 120 Hz, 0.817 at 144 Hz, 0.700 at 165 Hz and 0.451 at 240 Hz, so the
    /// GPU maximum at 240 Hz is 1.80 ms. A window's `Initial` frame runs its
    /// UI step under `ui`; the glyph burst cap and the canary's transition
    /// rows read the same maxima. This is k_tr's one home.
    pub fn transition_maxima(period: Duration, m: Duration) -> Self {
        Self {
            ui: scale_transition(TRANSITION_UI_120, period, m),
            render: scale_transition(TRANSITION_RENDER_120, period, m),
            gpu: scale_transition(TRANSITION_GPU_120, period, m),
        }
    }
}

fn scale(budget: Duration, period: Duration) -> Duration {
    let scaled = budget.as_nanos() * period.as_nanos() / REFERENCE_PERIOD.as_nanos();
    Duration::from_nanos(u64::try_from(scaled).unwrap_or(u64::MAX))
}

/// `budget`·k_tr(`period`): the smaller of the linear scale T/T₁₂₀ and the
/// 2T − m bound (2T − m)/(2T₁₂₀ − m), in integer nanoseconds. Zero when m
/// leaves the reference period no 2T − m room.
fn scale_transition(budget: Duration, period: Duration, m: Duration) -> Duration {
    let linear = scale(budget, period);
    let reference = (2 * REFERENCE_PERIOD.as_nanos()).saturating_sub(m.as_nanos());
    if reference == 0 {
        return Duration::ZERO;
    }
    let room = (2 * period.as_nanos()).saturating_sub(m.as_nanos());
    let bounded = budget.as_nanos() * room / reference;
    linear.min(Duration::from_nanos(
        u64::try_from(bounded).unwrap_or(u64::MAX),
    ))
}

/// Fixed-capacity sliding window of `u64` samples that maintains sorted order
/// incrementally (O(1) when full and the incoming sample equals the evicted
/// one; O(log N + N) binary search + single shift otherwise) so order
/// statistics (`p95`, median) read in O(1) with zero heap allocation and no
/// full-window stack copy or re-sort.
#[derive(Clone, Debug)]
pub(crate) struct SortedWindow<const N: usize> {
    ring: [u64; N],
    sorted: [u64; N],
    len: usize,
    next: usize,
}

impl<const N: usize> SortedWindow<N> {
    pub(crate) const fn new() -> Self {
        Self {
            ring: [0; N],
            sorted: [0; N],
            len: 0,
            next: 0,
        }
    }

    pub(crate) const fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Push `value`, evicting the oldest sample when full. Returns `true` if
    /// the sorted multiset changed, or `false` when full and `value` equaled
    /// the evicted sample.
    #[inline]
    pub(crate) fn push(&mut self, value: u64) -> bool {
        if self.len == N {
            let evicted = self.ring[self.next];
            self.ring[self.next] = value;
            self.next = (self.next + 1) % N;
            if value == evicted {
                return false;
            }
            let old_idx = self.sorted.partition_point(|&x| x < evicted);
            debug_assert!(old_idx < N && self.sorted[old_idx] == evicted);
            if value > evicted {
                let rel = self.sorted[old_idx + 1..].partition_point(|&x| x < value);
                let dst = old_idx + rel;
                if dst > old_idx {
                    self.sorted.copy_within((old_idx + 1)..=dst, old_idx);
                }
                self.sorted[dst] = value;
            } else {
                let dst = self.sorted[..old_idx].partition_point(|&x| x < value);
                if dst < old_idx {
                    self.sorted.copy_within(dst..old_idx, dst + 1);
                }
                self.sorted[dst] = value;
            }
            true
        } else {
            self.ring[self.next] = value;
            self.next = (self.next + 1) % N;
            let pos = self.sorted[..self.len].partition_point(|&x| x < value);
            if pos < self.len {
                self.sorted.copy_within(pos..self.len, pos + 1);
            }
            self.sorted[pos] = value;
            self.len += 1;
            true
        }
    }

    /// The `index`-th smallest sample (`0 <= index < self.len()`).
    #[inline]
    pub(crate) const fn nth(&self, index: usize) -> u64 {
        self.sorted[index]
    }
}

/// Windowed p95 of the serial stage cost u+r+g (h and a are reserved, not
/// sampled), seeded until [`MIN_STAGE_COST_SAMPLES`] samples exist. Allocation-free.
#[derive(Clone, Debug)]
pub struct StageCostEstimator {
    window: SortedWindow<STAGE_COST_WINDOW>,
    seed: Duration,
    p95: Duration,
}

impl StageCostEstimator {
    /// An estimator that reports `seed` until it has enough samples.
    pub const fn new(seed: Duration) -> Self {
        Self {
            window: SortedWindow::new(),
            seed,
            p95: seed,
        }
    }

    /// Drop every sample and report `seed` until [`MIN_STAGE_COST_SAMPLES`]
    /// new ones exist. The scheduler calls it when the native period
    /// changes: samples taken against another period's budgets do not
    /// predict this one's.
    pub const fn reset(&mut self, seed: Duration) {
        self.window.clear();
        self.seed = seed;
        self.p95 = seed;
    }

    /// Report `seed` until [`MIN_STAGE_COST_SAMPLES`] samples exist, and
    /// keep the samples. The scheduler calls it when m changes: the
    /// samples are measured costs, which m does not change.
    pub const fn reseed(&mut self, seed: Duration) {
        self.seed = seed;
        if self.window.len() < MIN_STAGE_COST_SAMPLES {
            self.p95 = seed;
        }
    }

    /// Record one frame's serial cost.
    pub fn record(&mut self, serial: Duration) {
        let sample_ns = u64::try_from(serial.as_nanos()).unwrap_or(u64::MAX);
        if !self.window.push(sample_ns) {
            return;
        }
        let len = self.window.len();
        if len < MIN_STAGE_COST_SAMPLES {
            self.p95 = self.seed;
            return;
        }
        // Nearest rank: the ceil(0.95·n)-th smallest sample.
        let rank = (95 * len).div_ceil(100);
        self.p95 = Duration::from_nanos(self.window.nth(rank - 1));
    }

    /// Samples currently in the window.
    pub const fn sample_count(&self) -> usize {
        self.window.len()
    }

    /// The p95 of the window, or the seed while it holds fewer than
    /// [`MIN_STAGE_COST_SAMPLES`] samples.
    pub const fn p95(&self) -> Duration {
        self.p95
    }
}

/// L(k) = `target` − (`serial_estimate` + `reserve`), never before
/// `begin`. The scheduler passes the result of [`latch_reserve`] as `reserve`.
pub fn latch_point(
    begin: Instant,
    target: Instant,
    serial_estimate: Duration,
    reserve: Duration,
) -> Instant {
    target
        .checked_sub(serial_estimate + reserve)
        .map_or(begin, |latch| latch.max(begin))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        HANDOFF_AND_ACQUIRE, LATCH_RESERVE, MIN_STAGE_COST_SAMPLES, REFERENCE_PERIOD,
        STAGE_COST_WINDOW, StageBudgets, StageCostEstimator, latch_point, latch_reserve,
    };

    const SIXTY: Duration = Duration::from_nanos(16_666_666);

    #[test]
    fn budgets_at_120_hz_match_adr_047() {
        let budgets = StageBudgets::for_period(REFERENCE_PERIOD, LATCH_RESERVE);
        assert_eq!(budgets.ui, Duration::from_millis(2));
        assert_eq!(budgets.render, Duration::from_millis(2));
        assert_eq!(budgets.gpu, Duration::from_micros(2_500));
        assert_eq!(budgets.serial(), Duration::from_micros(6_500));
    }

    #[test]
    fn budgets_double_at_60_hz() {
        // SIXTY is exactly 2 × REFERENCE_PERIOD, so the scaling is exact.
        let budgets = StageBudgets::for_period(SIXTY, LATCH_RESERVE);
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
    fn a_reset_drops_the_window_and_reports_the_new_seed() {
        let mut estimator = StageCostEstimator::new(Duration::from_millis(6));
        for _ in 0..MIN_STAGE_COST_SAMPLES {
            estimator.record(Duration::from_millis(1));
        }
        assert_eq!(estimator.p95(), Duration::from_millis(1));
        estimator.reset(Duration::from_millis(13));
        assert_eq!(estimator.sample_count(), 0);
        assert_eq!(estimator.p95(), Duration::from_millis(13));
        for _ in 0..MIN_STAGE_COST_SAMPLES - 1 {
            estimator.record(Duration::from_millis(2));
        }
        assert_eq!(
            estimator.p95(),
            Duration::from_millis(13),
            "seeded until eight new samples exist"
        );
        estimator.record(Duration::from_millis(2));
        assert_eq!(estimator.p95(), Duration::from_millis(2));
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

    #[test]
    fn the_serial_chain_fits_every_native_period() {
        // Rule R1: the whole serial chain, including the absolute reserves,
        // fits even at fractional native rates. Fractional modes use the
        // nominal integer-Hz period × 1001/1000, rounded down only at the end.
        let periods = [
            ("60", 16_666_666),
            ("120", 8_333_333),
            ("144", 6_944_444),
            ("165", 6_060_606),
            ("240", 4_166_666),
            ("360", 2_777_777),
            ("59.94", 16_683_333),
            ("119.88", 8_341_666),
            ("143.86", 6_951_388),
            ("164.84", 6_066_666),
        ];
        for (hz, nanos) in periods {
            let period = Duration::from_nanos(nanos);
            let budgets = StageBudgets::for_period(period, LATCH_RESERVE);
            assert!(
                budgets.serial() + latch_reserve(LATCH_RESERVE) <= period,
                "{hz} Hz: {budgets:?}"
            );
        }
    }

    #[test]
    fn the_serial_budget_is_exact_across_the_feasible_period_range() {
        let fractional_modes = [16_683_333, 8_341_666, 6_951_388, 6_066_666];
        for nanos in (1_800_000..=100_000_000_u64)
            .step_by(997)
            .chain([100_000_000])
            .chain(fractional_modes)
        {
            let period = Duration::from_nanos(nanos);
            let budgets = StageBudgets::for_period(period, LATCH_RESERVE);
            let linear = Duration::from_nanos(nanos * 6_500_000 / 8_333_333);
            let feasible = period - latch_reserve(LATCH_RESERVE);
            assert!(
                budgets.serial() + latch_reserve(LATCH_RESERVE) <= period,
                "{period:?}: {budgets:?}"
            );
            assert_eq!(budgets.ui, budgets.render, "{period:?}");
            assert_eq!(
                budgets.ui + budgets.render + budgets.gpu,
                budgets.serial(),
                "{period:?}"
            );
            assert_eq!(budgets.serial(), linear.min(feasible), "{period:?}");
        }
    }

    #[test]
    fn above_120_hz_the_absolute_reserves_govern() {
        let budgets = StageBudgets::for_period(Duration::from_nanos(4_166_666), LATCH_RESERVE);
        assert_eq!(budgets.ui, Duration::from_nanos(728_204));
        assert_eq!(budgets.render, Duration::from_nanos(728_204));
        assert_eq!(budgets.gpu, Duration::from_nanos(910_258));
    }

    /// m = 2 ms (a K-latch run-B reading would set it): the stages shrink,
    /// the reserve does not. Computed: 120 Hz S = 8,333,333 − 2,300,000;
    /// 240 Hz S = 4,166,666 − 2,300,000; u = r = S·4/13 rounded down.
    #[test]
    fn a_larger_latch_reserve_shrinks_the_stages() {
        let m = Duration::from_millis(2);
        let at_120 = StageBudgets::for_period(REFERENCE_PERIOD, m);
        assert_eq!(at_120.serial(), Duration::from_nanos(6_033_333));
        assert_eq!(
            (at_120.ui, at_120.render, at_120.gpu),
            (
                Duration::from_nanos(1_856_410),
                Duration::from_nanos(1_856_410),
                Duration::from_nanos(2_320_513)
            )
        );
        let t240 = Duration::from_nanos(4_166_666);
        let at_240 = StageBudgets::for_period(t240, m);
        assert_eq!(at_240.serial(), Duration::from_nanos(1_866_666));
        assert_eq!(
            (at_240.ui, at_240.render, at_240.gpu),
            (
                Duration::from_nanos(574_358),
                Duration::from_nanos(574_358),
                Duration::from_nanos(717_950)
            )
        );
        assert!(at_240.serial() + latch_reserve(m) <= t240);
    }

    /// The 400 Hz ceiling with the default m: 2.5 − 1.8 = 0.7 ms of stages.
    #[test]
    fn the_400_hz_ceiling_keeps_every_stage_budget_positive() {
        let budgets = StageBudgets::for_period(crate::vsync::MIN_PERIOD, LATCH_RESERVE);
        assert_eq!(budgets.serial(), Duration::from_micros(700));
        assert_eq!(budgets.ui, Duration::from_nanos(215_384));
        assert_eq!(budgets.gpu, Duration::from_nanos(269_232));
    }

    #[test]
    fn the_latch_reserve_is_m_plus_handoff_and_acquire() {
        assert_eq!(HANDOFF_AND_ACQUIRE, Duration::from_micros(300));
        assert_eq!(latch_reserve(LATCH_RESERVE), Duration::from_micros(1_800));
        assert_eq!(
            latch_reserve(Duration::from_millis(2)),
            Duration::from_micros(2_300)
        );
        let begin = Instant::now();
        let seeded = latch_point(
            begin,
            begin + REFERENCE_PERIOD,
            Duration::from_micros(6_500),
            latch_reserve(LATCH_RESERVE),
        );
        assert_eq!(seeded - begin, Duration::from_nanos(33_333));
    }

    /// ADR-047 rule R2: u ≤ 6, r ≤ 5, g ≤ 4 ms at 120 Hz, scaled by
    /// k_tr(T) = min(T/T₁₂₀, (2T − m)/(2T₁₂₀ − m)). Expected values are
    /// computed in integer nanoseconds, as `transition_maxima` computes.
    #[test]
    fn transition_maxima_match_adr_047_rule_r2() {
        let cases = [
            (SIXTY, [12_000_000, 10_000_000, 8_000_000]),
            (REFERENCE_PERIOD, [6_000_000, 5_000_000, 4_000_000]),
            (
                Duration::from_nanos(6_944_444),
                [4_901_098, 4_084_248, 3_267_399],
            ),
            (
                Duration::from_nanos(6_060_606),
                [4_201_798, 3_501_498, 2_801_198],
            ),
            (
                Duration::from_nanos(4_166_666),
                [2_703_296, 2_252_746, 1_802_197],
            ),
        ];
        for (period, [ui, render, gpu]) in cases {
            let maxima = StageBudgets::transition_maxima(period, LATCH_RESERVE);
            assert_eq!(
                (maxima.ui, maxima.render, maxima.gpu),
                (
                    Duration::from_nanos(ui),
                    Duration::from_nanos(render),
                    Duration::from_nanos(gpu)
                ),
                "{period:?}"
            );
        }
    }

    /// The k_tr column of ADR-047 rule R2, to its three printed decimals.
    #[test]
    fn transition_maxima_scale_by_k_tr() {
        for (period, k_tr) in [
            (SIXTY, 2.0),
            (REFERENCE_PERIOD, 1.0),
            (Duration::from_nanos(6_944_444), 0.817),
            (Duration::from_nanos(6_060_606), 0.700),
            (Duration::from_nanos(4_166_666), 0.451),
        ] {
            let ui = StageBudgets::transition_maxima(period, LATCH_RESERVE).ui;
            let measured = ui.as_secs_f64() / 0.006;
            assert!(
                (measured - k_tr).abs() < 0.0006,
                "{period:?}: k_tr {measured} against {k_tr}"
            );
        }
    }

    /// Above about 122 Hz the 2T − m bound governs, as R1's absolute
    /// terms do: the GPU maximum at 240 Hz is 1.80 ms, not 2.0 ms.
    #[test]
    fn the_2t_minus_m_bound_governs_at_high_rates() {
        let t240 = Duration::from_nanos(4_166_666);
        let maxima = StageBudgets::transition_maxima(t240, LATCH_RESERVE);
        assert!(maxima.gpu < Duration::from_millis(2));
        assert_eq!(maxima.gpu, Duration::from_nanos(1_802_197));
    }

    /// A reserve of 2·T₁₂₀ leaves no transition budget at any rate, and
    /// the scale never divides by zero.
    #[test]
    fn a_reserve_of_two_reference_periods_leaves_no_transition_budget() {
        let maxima = StageBudgets::transition_maxima(REFERENCE_PERIOD, 2 * REFERENCE_PERIOD);
        assert_eq!(maxima.serial(), Duration::ZERO);
    }

    #[test]
    fn sorted_window_p95_matches_full_sort_on_unsorted_duplicate_and_reset_windows() {
        let seed = Duration::from_millis(6);
        let mut estimator = StageCostEstimator::new(seed);
        let mut ring = Vec::new();
        // Deterministic pseudo-random stream with duplicates, equal-eviction
        // steady runs, reversals, extremes, and > 64 wrap-around.
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for phase in 0..2_usize {
            if phase == 1 {
                estimator.reset(seed);
                ring.clear();
            }
            for step in 0..256_usize {
                x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let sample_ns = if (128..192).contains(&step) && ring.len() == STAGE_COST_WINDOW {
                    // Repeat exact evicted values to exercise the O(1) unchanged path.
                    ring[step % STAGE_COST_WINDOW]
                } else {
                    match step % 9 {
                        0 => 1_500_000,                    // heavy duplicate
                        1 => 4_200_000,                    // duplicate near top
                        2 => (256 - step) as u64 * 50_000, // descending trend
                        3 => 0,                            // lower extreme
                        4 => u64::MAX / 2,                 // upper extreme
                        _ => 500_000 + (x >> 40) % 5_000_000,
                    }
                };
                estimator.record(Duration::from_nanos(sample_ns));
                if ring.len() < STAGE_COST_WINDOW {
                    ring.push(sample_ns);
                } else {
                    ring[step % STAGE_COST_WINDOW] = sample_ns;
                }
                let expected = if ring.len() < MIN_STAGE_COST_SAMPLES {
                    seed
                } else {
                    let mut sorted = ring.clone();
                    sorted.sort_unstable();
                    let rank = (95 * sorted.len()).div_ceil(100);
                    Duration::from_nanos(sorted[rank - 1])
                };
                assert_eq!(
                    estimator.p95(),
                    expected,
                    "phase {phase} step {step} (len {})",
                    ring.len()
                );
            }
        }
    }
}
