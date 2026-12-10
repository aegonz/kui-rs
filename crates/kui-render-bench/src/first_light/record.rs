//! First light's per-frame records and the summary computed from them.
//!
//! The records use the canary's frame-file fields where they mean the
//! same (`kui-canary t3 --frames-out`), so the tools that read the
//! canary's files (`stretch.py`, `reach.py`) read these unchanged.
//!
//! Every time is nanoseconds since the process's timing epoch
//! (`kui_frame::timings::timing_epoch`), as in the canary's files: input
//! OS times are put on that clock by kui-host's event clock, presented
//! times by kui-frame's host clock.
//!
//! The rules, each with its source:
//! - **Target**: the first refresh a frame can reach from its start: the
//!   first point of the display link's grid at or after both its start and
//!   its present call plus `reach`, the compositor's reserve
//!   ([`first_reachable_refresh`]; `reach.py` applies the same rule).
//! - **Lateness**: refreshes between the target and the presented time,
//!   rounded half away from zero, as `kui_frame::refreshes_after_target`.
//! - **Missed refreshes**: the refreshes each presented frame landed after
//!   its target, summed (`reach.py`'s "missed slots re-derived").
//! - **Stretch**: a maximal run of at least [`STRETCH_MIN_FRAMES`]
//!   consecutive presented frames each two or more refreshes late
//!   (`stretch.py`); frames inside one are left out of the stretch-free
//!   figures.
//! - **Glass stretch**: the same run length, judged by call-to-glass alone:
//!   each frame at least [`GLASS_STRETCH_PERIODS`] periods above the run's
//!   normal (its 10th percentile). It needs no grid, so it holds where the
//!   panel's refreshes do not follow the display link's (the variable-rate
//!   panel presented mid-period under Immediate, which the demo no longer
//!   offers); [`presented_phase`] shows how far off the link's grid the
//!   presented times sit.
//! - **Coverage**: the first [`OPENING_FRAMES`] presented frames are the
//!   opening; a later one is in a streak when the presented frame before
//!   or after it aimed at most [`STREAK_MAX_GAP`] refreshes away, else
//!   isolated (the canary's `PresentedCoverage`).
//! - **Percentiles**: nearest rank on the raw values (`stretch.py`).

use std::collections::BTreeMap;

use serde::Serialize;

use super::glyph_read::GlyphFrame;

/// Consecutive late frames that make a stretch.
pub const STRETCH_MIN_FRAMES: usize = 100;
/// Refreshes late that a stretch frame is, at least.
pub const STRETCH_MIN_LATE: i64 = 2;
/// Presented frames at the start held to no coverage rule.
pub const OPENING_FRAMES: usize = 3;
/// Two presented frames whose targets are at most this many refreshes
/// apart are one streak.
pub const STREAK_MAX_GAP: u64 = 4;
/// Periods above normal call-to-glass that make a glass-stretch frame.
pub const GLASS_STRETCH_PERIODS: f64 = 1.5;
/// How many of the newest frames a presented reading may join.
pub const JOIN_WINDOW: usize = 64;

/// A frame's terminal outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// `Queue::present` returned.
    Presented,
    /// The acquire timed out.
    SkippedTimeout,
    /// The window was occluded.
    SkippedOccluded,
    /// The surface was outdated or lost; it was configured again.
    SkippedOutdated,
    /// The layer read display sync off after a configure: the surface
    /// refused the present (it never presents unsynced).
    SkippedNotVsynced,
}

/// Where a frame's presented time stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Glass {
    /// `presented_ns` is the drawable's own presented time.
    Exact,
    /// The drawable's handler reported no time.
    Missing,
    /// Its reading had not arrived when the run ended.
    NotArrived,
    /// The frame was never presented.
    NotPresented,
}

/// The newest pointer move a frame answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct AnsweredInput {
    /// Pointer moves folded into the frame.
    pub count: u32,
    /// The newest move's event time: its OS time, or its receipt when the
    /// host had no OS time it could trust.
    pub event_ns: u64,
    /// When the main thread received the newest move.
    pub received_ns: u64,
    /// `event_ns` precedes the receipt: the OS event time, or the previous
    /// stamp the event clock clamped it to (it never runs backwards).
    pub os_time: bool,
    /// The oldest move's event time.
    pub oldest_event_ns: u64,
}

/// One frame of a run.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct FrameRecord {
    /// The frame's number, from 1.
    pub frame_id: u64,
    /// Its outcome.
    pub outcome: Outcome,
    /// The newest input it answers.
    pub input: Option<AnsweredInput>,
    /// The frame scheduler's step that produced the frame (the frame's
    /// `FrameInfo::now`).
    pub dequeued_ns: u64,
    /// The frame's start: its inputs are taken from here on.
    pub produce_start_ns: u64,
    /// The scene's draw was submitted (`WindowRenderer::render_full`
    /// returned).
    pub rendered_ns: Option<u64>,
    /// The drawable was acquired (`None` when no drawable was).
    pub acquired_ns: Option<u64>,
    /// The copy onto the drawable was submitted.
    pub submitted_ns: Option<u64>,
    /// `Queue::present` returned.
    pub present_called_ns: Option<u64>,
    /// The drawable's presented time, when `glass` is `exact`.
    pub presented_ns: Option<u64>,
    /// Where the presented time stands.
    pub glass: Glass,
    /// The first refresh the frame could reach ([`first_reachable_refresh`]).
    pub target_ns: Option<u64>,
    /// The display's refresh period; for a paced frame, the native period
    /// of the link's newest tick (`None` before its first).
    pub refresh_period_ns: Option<u64>,
    /// Refreshes between the target and the presented time, rounded.
    pub refreshes_after_target: Option<i64>,
    /// The refresh that starts the frame's slot, on the display link's
    /// grid (the frame's `FrameInfo::begin`); for a paced frame, the
    /// newest tick the link had delivered when the frame was built.
    pub tick_ns: Option<u64>,
    /// Allocations the frame thread made from the start to the present
    /// call (the counting allocator's per-thread count).
    pub allocs: u64,
    /// Of them, the renderer's own (its `Own` region: zero per steady
    /// frame); the rest are wgpu's, the surface's and the loop's.
    pub own_allocs: u64,
    /// The frame changed the bars.
    pub bars: bool,
    /// When the bar change it answers fell due (the scene's demand): the
    /// idle's end for a burst's first frame, the period's for a periodic
    /// change; `None` inside a burst and for a frame that changed no bars.
    pub demand_ns: Option<u64>,
    /// When the frame thread first saw that demand due: the clock sample
    /// of the window loop's first iteration at or after it (the host's
    /// wake). With `demand_ns` only.
    pub wake_ns: Option<u64>,
    /// The frame's place in its burst of bar changes (0: the frame after
    /// idle); `None` on a periodic schedule and for a frame that changed
    /// no bars.
    pub burst_frame: Option<u32>,
    /// The pacer's plan (kui-host's paced window loop): the refresh it
    /// targets, its present call and the call lead it was called with (m,
    /// or on the GPU-end plan E + g_hat). For a frame moved on its acquire,
    /// the moved plan.
    pub pace_target_ns: Option<u64>,
    /// See `pace_target_ns`.
    pub pace_call_ns: Option<u64>,
    /// See `pace_target_ns`.
    pub pace_m_ns: Option<i64>,
    /// The targets the pacer moved the frame on, its drawable having come
    /// after its planned call (pacing rule 7); `None` when it kept its plan.
    pub pace_moved_targets: Option<u64>,
    /// How the pacer read the frame: refreshes after its target, and the
    /// floor after the reading.
    pub pace_late: Option<i64>,
    /// See `pace_late`.
    pub pace_floor: Option<i64>,
    /// The pacer's skipped targets, probes and acquire moves so far, after
    /// the frame's reading: the targets it chose to step over, not exactly
    /// the repeats on the glass (kui-frame's `PaceCounts::probes`): the
    /// refreshes a frame's own target left empty count as skipped, and a
    /// skip dropped after idle can still have moved its frame.
    pub pace_skipped_targets: Option<u64>,
    /// See `pace_skipped_targets`.
    pub pace_probes: Option<u64>,
    /// See `pace_skipped_targets`.
    pub pace_acquire_moves: Option<u64>,
    /// On the GPU-end plan (ADR-050), the margin E the frame was planned
    /// with, ns, signed; `None` on the call-lead plans and before E is
    /// anchored.
    pub pace_margin_ns: Option<i64>,
    /// The GPU time the pacer predicted for the frame when it planned it
    /// (g_hat), ns; `None` while fewer than eight G-times were known.
    pub pace_gpu_predicted_ns: Option<u64>,
    /// Whether the pacer held the frame's call lead, so its landing moves
    /// nothing (kui-frame's `PaceStart::lead_held`): at a bound, planned
    /// cold (after idle, or with no prediction), on a key whose phase is
    /// not yet learned, or for a rise check or recheck. Not "the lead was
    /// not E + g_hat": a frame after idle with a prediction is led at the
    /// start or E + g_hat, whichever is longer, and held (F-508 council
    /// C-2).
    pub pace_lead_held: Option<bool>,
    /// How the reserve read the frame (`clean`, `reserve`, `compositor`,
    /// `cost`, `stretch`, `gpu`, `off`): misses by kind.
    pub pace_landing: Option<&'static str>,
    /// The frame's G-time, ns: from its submit's return to the end of the
    /// GPU sentinel committed after it (kui-host's `GpuDone`), as the pacer
    /// had it at the frame's reading; `None` when it was not known by then
    /// (the pacer reads such a late frame as the GPU's) or not measured.
    /// The frame's GPU end is `submitted_ns + gpu_cost_ns`.
    pub gpu_cost_ns: Option<u64>,
    /// With `--trailing-pass`, the GPU's start and end of the frame's last
    /// pass, after its copy onto the drawable; `None` without
    /// the arm, for a frame never encoded, or when the GPU wrote no time.
    pub trail_begin_ns: Option<u64>,
    /// See `trail_begin_ns`.
    pub trail_end_ns: Option<u64>,
    /// A glyph scene's frame: its glyph work
    /// ([`super::glyph_read::GlyphFrame`]). Absent from other scenes'
    /// files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glyph: Option<GlyphFrame>,
}

impl FrameRecord {
    /// A frame that has started and nothing more.
    pub const fn started(frame_id: u64, dequeued_ns: u64, produce_start_ns: u64) -> Self {
        Self {
            frame_id,
            outcome: Outcome::Presented,
            input: None,
            dequeued_ns,
            produce_start_ns,
            rendered_ns: None,
            acquired_ns: None,
            submitted_ns: None,
            present_called_ns: None,
            presented_ns: None,
            glass: Glass::NotArrived,
            target_ns: None,
            refresh_period_ns: None,
            refreshes_after_target: None,
            tick_ns: None,
            allocs: 0,
            own_allocs: 0,
            bars: false,
            demand_ns: None,
            wake_ns: None,
            burst_frame: None,
            pace_target_ns: None,
            pace_call_ns: None,
            pace_m_ns: None,
            pace_moved_targets: None,
            pace_late: None,
            pace_floor: None,
            pace_skipped_targets: None,
            pace_probes: None,
            pace_acquire_moves: None,
            pace_margin_ns: None,
            pace_gpu_predicted_ns: None,
            pace_lead_held: None,
            pace_landing: None,
            gpu_cost_ns: None,
            trail_begin_ns: None,
            trail_end_ns: None,
            glyph: None,
        }
    }

    /// The drawable's reading arrived: its presented time, or `None` when
    /// it reported none.
    pub fn land(&mut self, presented_ns: Option<u64>) {
        self.presented_ns = presented_ns;
        self.glass = if presented_ns.is_some() {
            Glass::Exact
        } else {
            Glass::Missing
        };
        self.refreshes_after_target = match (presented_ns, self.target_ns, self.refresh_period_ns) {
            (Some(presented), Some(target), Some(period)) => {
                refreshes_after_target(presented, target, period)
            }
            _ => None,
        };
    }

    /// Whether it was presented.
    pub fn presented(&self) -> bool {
        self.outcome == Outcome::Presented
    }
}

/// The first refresh a frame can reach, on the grid through `anchor` with
/// period `period`.
///
/// All times are ns. The target is the first refresh at or after both
/// `start` and `present_called + reach` (a frame reaches a refresh when its
/// present call is at least `reach` before it), or at or after `start`
/// alone for a frame with no present call. `None` for a zero period.
pub fn first_reachable_refresh(
    start: u64,
    present_called: Option<u64>,
    reach: u64,
    anchor: u64,
    period: u64,
) -> Option<u64> {
    if period == 0 {
        return None;
    }
    let ready = present_called.map_or(0, |called| i128::from(called) + i128::from(reach));
    let need = i128::from(start).max(ready);
    let ahead = need - i128::from(anchor);
    let periods = ahead.div_euclid(i128::from(period))
        + i128::from(ahead.rem_euclid(i128::from(period)) != 0);
    u64::try_from(i128::from(anchor) + periods * i128::from(period)).ok()
}

/// Refreshes between `target` and `presented`, rounded half away from
/// zero; `None` when any input is 0. The rounding of
/// `kui_frame::refreshes_after_target`, which a test compares against.
pub fn refreshes_after_target(presented: u64, target: u64, period: u64) -> Option<i64> {
    if presented == 0 || target == 0 || period == 0 {
        return None;
    }
    let after = i128::from(presented) - i128::from(target);
    let period = i128::from(period);
    i64::try_from((2 * after + after.signum() * period) / (2 * period)).ok()
}

/// The nearest-rank `p` percentile of `values` (sorted here).
pub fn percentile(values: &mut [f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let rank = (p * (values.len() - 1) as f64 + 0.5).floor() as usize;
    Some(values[rank.min(values.len() - 1)])
}

/// For each presented frame (in order), whether it sits inside a stretch;
/// and how many stretches there are.
pub fn stretch_mask(presented: &[&FrameRecord]) -> (Vec<bool>, u64) {
    run_mask(presented, |frame| {
        frame
            .refreshes_after_target
            .is_some_and(|late| late >= STRETCH_MIN_LATE)
    })
}

/// As [`stretch_mask`], judged by call-to-glass.
///
/// A frame is slow when its call-to-glass is at least
/// [`GLASS_STRETCH_PERIODS`] of its refresh periods above the run's normal
/// ([`glass_normal_ns`]). The normal is the run's own, so a run slow from
/// start to end has no glass stretch: compare runs by their normal first.
pub fn glass_stretch_mask(presented: &[&FrameRecord]) -> (Vec<bool>, u64) {
    let Some(normal) = glass_normal_ns(presented) else {
        return (vec![false; presented.len()], 0);
    };
    run_mask(presented, |frame| {
        match (call_to_glass_ns(frame), frame.refresh_period_ns) {
            (Some(span), Some(period)) => {
                span as f64 >= normal + GLASS_STRETCH_PERIODS * period as f64
            }
            _ => false,
        }
    })
}

/// The median phase of the presented times on the display link's grid.
///
/// In ms: `(presented - tick) mod period` over the frames with an exact
/// time and a tick. Near 0 (or near a period) the panel refreshes on the
/// link's grid; elsewhere lateness against that grid is not a count of
/// refreshes.
pub fn presented_phase(presented: &[&FrameRecord]) -> Option<f64> {
    let mut phases: Vec<f64> = presented
        .iter()
        .filter_map(|f| {
            let (at, tick, period) = (f.presented_ns?, f.tick_ns?, f.refresh_period_ns?);
            let offset = (i128::from(at) - i128::from(tick)).checked_rem_euclid(i128::from(period));
            offset.map(|ns| ns as f64 / 1e6)
        })
        .collect();
    percentile(&mut phases, 0.5)
}

/// Land a presented reading on frame `frame_id`. Whether it took it.
///
/// The frame must be among the last [`JOIN_WINDOW`] frames, presented, and
/// still waiting for a reading. kui-host's window loop joins each reading
/// to its frame by drawable; the demo receives the frame's id.
pub fn join_presented(
    frames: &mut [FrameRecord],
    frame_id: u64,
    presented_ns: Option<u64>,
) -> bool {
    let window = frames.len().saturating_sub(JOIN_WINDOW);
    let waiting = frames[window..]
        .iter_mut()
        .rev()
        .find(|f| f.frame_id == frame_id && f.presented() && f.glass == Glass::NotArrived);
    waiting.map(|frame| frame.land(presented_ns)).is_some()
}

/// A run's normal call-to-glass, ns: the 10th percentile over its
/// presented frames.
pub fn glass_normal_ns(presented: &[&FrameRecord]) -> Option<f64> {
    let mut spans: Vec<f64> = presented
        .iter()
        .filter_map(|f| call_to_glass_ns(f))
        .map(|ns| ns as f64)
        .collect();
    percentile(&mut spans, 0.10)
}

fn call_to_glass_ns(frame: &FrameRecord) -> Option<i128> {
    Some(i128::from(frame.presented_ns?) - i128::from(frame.present_called_ns?))
}

/// For each presented frame, whether it sits inside a maximal run of at
/// least [`STRETCH_MIN_FRAMES`] consecutive frames that are `slow`; and
/// how many such runs there are.
fn run_mask(presented: &[&FrameRecord], slow: impl Fn(&FrameRecord) -> bool) -> (Vec<bool>, u64) {
    let mut mask = vec![false; presented.len()];
    let (mut runs, mut start) = (0, 0);
    while start < presented.len() {
        if !slow(presented[start]) {
            start += 1;
            continue;
        }
        let end = start + presented[start..].iter().take_while(|f| slow(f)).count();
        if end - start >= STRETCH_MIN_FRAMES {
            runs += 1;
            mask[start..end].fill(true);
        }
        start = end;
    }
    (mask, runs)
}

/// p50, p95 and p99 of a set of spans, in ms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Dist {
    pub n: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
}

impl Dist {
    /// The distribution of `spans_ns`.
    pub fn of(spans_ns: impl IntoIterator<Item = i128>) -> Self {
        let mut ms: Vec<f64> = spans_ns.into_iter().map(|ns| ns as f64 / 1e6).collect();
        Self {
            n: ms.len(),
            p50: percentile(&mut ms, 0.50),
            p95: percentile(&mut ms, 0.95),
            p99: percentile(&mut ms, 0.99),
        }
    }
}

/// Presented frames by streak, as the canary counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Coverage {
    pub opening: u64,
    pub opening_exact: u64,
    pub streak: u64,
    pub streak_exact: u64,
    /// Frames presented alone: after idle.
    pub isolated: u64,
    pub isolated_exact: u64,
}

impl Coverage {
    /// Classify `presented` (in frame order).
    pub fn of(presented: &[&FrameRecord]) -> Self {
        let mut coverage = Self::default();
        let near = |a: &FrameRecord, b: &FrameRecord| match (a.target_ns, b.target_ns) {
            (Some(a_at), Some(b_at)) => {
                let period = a.refresh_period_ns.unwrap_or(1).max(1);
                b_at.saturating_sub(a_at) <= STREAK_MAX_GAP * period + period / 2
            }
            _ => false,
        };
        for (index, frame) in presented.iter().enumerate() {
            let exact = u64::from(frame.glass == Glass::Exact);
            let (count, exact_count) = if index < OPENING_FRAMES {
                (&mut coverage.opening, &mut coverage.opening_exact)
            } else if index
                .checked_sub(1)
                .is_some_and(|previous| near(presented[previous], frame))
                || presented
                    .get(index + 1)
                    .is_some_and(|next| near(frame, next))
            {
                (&mut coverage.streak, &mut coverage.streak_exact)
            } else {
                (&mut coverage.isolated, &mut coverage.isolated_exact)
            };
            *count += 1;
            *exact_count += exact;
        }
        coverage
    }
}

/// A run's summary: the figures compared between runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub frames: u64,
    pub presented: u64,
    pub not_presented: u64,
    pub exact: u64,
    pub missing: u64,
    pub not_arrived: u64,
    /// Exact presented times over presented frames, in percent.
    pub exact_pct: Option<f64>,
    pub interval_s: f64,
    pub presented_per_s: f64,
    /// Presented frames that answer a pointer move, and of those the ones
    /// whose event time is the OS time.
    pub input_frames: u64,
    pub input_os_time_frames: u64,
    pub input_to_present_call_ms: Dist,
    /// Exact presented times only.
    pub input_to_glass_ms: Dist,
    /// As `input_to_glass_ms`, frames inside stretches left out.
    pub input_to_glass_stretch_free_ms: Dist,
    pub present_call_to_glass_ms: Dist,
    pub start_to_present_call_ms: Dist,
    /// The scene drawn to the drawable acquired: the wait for a free
    /// drawable, which the target (taken from the present call) forgives.
    pub render_to_acquired_ms: Dist,
    /// [`presented_phase`].
    pub presented_phase_ms: Option<f64>,
    /// Presented frames by refreshes after target.
    pub landing: BTreeMap<i64, u64>,
    /// Refreshes the presented frames landed after their targets, summed;
    /// for a paced run (`missed_beyond_floor`), after the pacer's target
    /// and its floor (the depth it plans for), from its own readings.
    pub missed_refreshes: u64,
    pub missed_refreshes_per_min: f64,
    pub missed_beyond_floor: bool,
    pub stretches: u64,
    pub stretch_frames: u64,
    pub stretch_pct: Option<f64>,
    /// The normal call-to-glass the glass stretches are judged from
    /// ([`glass_normal_ns`]), in ms; compare it between runs first.
    pub glass_normal_ms: Option<f64>,
    /// [`glass_stretch_mask`]'s runs, frames and share.
    pub glass_stretches: u64,
    pub glass_stretch_frames: u64,
    pub glass_stretch_pct: Option<f64>,
    pub coverage: Coverage,
    /// Render-thread allocations per presented frame after the opening,
    /// and the renderer's own among them.
    pub steady_allocs_total: u64,
    pub steady_allocs_max: u64,
    pub steady_own_allocs_total: u64,
}

impl Summary {
    /// The summary of `frames` (in frame order) over an interval of
    /// `interval_ns` nanoseconds.
    pub fn of(frames: &[FrameRecord], interval_ns: u64) -> Self {
        let presented: Vec<&FrameRecord> = frames.iter().filter(|f| f.presented()).collect();
        let (mask, stretches) = stretch_mask(&presented);
        let (glass_mask, glass_stretches) = glass_stretch_mask(&presented);
        let glass_stretch_frames = glass_mask.iter().filter(|inside| **inside).count() as u64;
        let count = |glass| presented.iter().filter(|f| f.glass == glass).count() as u64;
        let inputs = || {
            presented
                .iter()
                .filter_map(|f| f.input.map(|input| (f, input)))
        };
        let glass =
            |frames: &mut dyn Iterator<Item = &&FrameRecord>| {
                Dist::of(frames.filter_map(|f| {
                    Some(i128::from(f.presented_ns?) - i128::from(f.input?.event_ns))
                }))
            };
        let seconds = interval_ns as f64 / 1e9;
        let mut landing = BTreeMap::new();
        for late in presented.iter().filter_map(|f| f.refreshes_after_target) {
            *landing.entry(late).or_insert(0) += 1;
        }
        let paced: Vec<(i64, i64)> = presented
            .iter()
            .filter_map(|f| f.pace_late.zip(f.pace_floor))
            .collect();
        let missed_beyond_floor = !paced.is_empty();
        let missed: u64 = if missed_beyond_floor {
            paced
                .iter()
                .map(|(late, floor)| u64::try_from(late - floor).unwrap_or(0))
                .sum()
        } else {
            landing
                .iter()
                .map(|(late, n)| u64::try_from(*late).unwrap_or(0) * n)
                .sum()
        };
        let stretch_frames = mask.iter().filter(|inside| **inside).count() as u64;
        let share = |part: u64| {
            (!presented.is_empty()).then(|| 100.0 * part as f64 / presented.len() as f64)
        };
        let steady = presented.iter().skip(OPENING_FRAMES).map(|f| f.allocs);
        let exact = count(Glass::Exact);
        Self {
            frames: frames.len() as u64,
            presented: presented.len() as u64,
            not_presented: (frames.len() - presented.len()) as u64,
            exact,
            missing: count(Glass::Missing),
            not_arrived: count(Glass::NotArrived),
            exact_pct: share(exact),
            interval_s: seconds,
            presented_per_s: if seconds > 0.0 {
                presented.len() as f64 / seconds
            } else {
                0.0
            },
            input_frames: inputs().count() as u64,
            input_os_time_frames: inputs().filter(|(_, input)| input.os_time).count() as u64,
            input_to_present_call_ms: Dist::of(inputs().filter_map(|(f, input)| {
                Some(i128::from(f.present_called_ns?) - i128::from(input.event_ns))
            })),
            input_to_glass_ms: glass(&mut presented.iter()),
            input_to_glass_stretch_free_ms: glass(
                &mut presented
                    .iter()
                    .zip(&mask)
                    .filter(|(_, inside)| !**inside)
                    .map(|(f, _)| f),
            ),
            present_call_to_glass_ms: Dist::of(presented.iter().filter_map(|f| {
                Some(i128::from(f.presented_ns?) - i128::from(f.present_called_ns?))
            })),
            start_to_present_call_ms: Dist::of(presented.iter().filter_map(|f| {
                Some(i128::from(f.present_called_ns?) - i128::from(f.produce_start_ns))
            })),
            // After the opening: the first frame's wait includes the wait
            // for a visible window.
            render_to_acquired_ms: Dist::of(
                presented
                    .iter()
                    .skip(OPENING_FRAMES)
                    .filter_map(|f| Some(i128::from(f.acquired_ns?) - i128::from(f.rendered_ns?))),
            ),
            presented_phase_ms: presented_phase(&presented),
            landing,
            missed_refreshes: missed,
            missed_refreshes_per_min: if seconds > 0.0 {
                missed as f64 * 60.0 / seconds
            } else {
                0.0
            },
            missed_beyond_floor,
            stretches,
            stretch_frames,
            stretch_pct: share(stretch_frames),
            glass_normal_ms: glass_normal_ns(&presented).map(|ns| ns / 1e6),
            glass_stretches,
            glass_stretch_frames,
            glass_stretch_pct: share(glass_stretch_frames),
            coverage: Coverage::of(&presented),
            steady_allocs_total: steady.clone().sum(),
            steady_allocs_max: steady.max().unwrap_or(0),
            steady_own_allocs_total: presented
                .iter()
                .skip(OPENING_FRAMES)
                .map(|f| f.own_allocs)
                .sum(),
        }
    }

    /// One line for the terminal.
    pub fn line(&self) -> String {
        let ms = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v:.2}"));
        let d = |d: &Dist| format!("{}/{}/{}", ms(d.p50), ms(d.p95), ms(d.p99));
        format!(
            "presented {} ({:.1}/s), exact {} %, call p50/p95/p99 {}, glass {}, glass stretch-free {}, \
             missed{} {} ({:.1}/min), stretches {} ({} % of frames), glass normal {} ms, \
             glass stretches {} ({} %), phase {} ms, isolated {} (exact {}), \
             steady own allocs {}",
            self.presented,
            self.presented_per_s,
            ms(self.exact_pct),
            d(&self.input_to_present_call_ms),
            d(&self.input_to_glass_ms),
            d(&self.input_to_glass_stretch_free_ms),
            if self.missed_beyond_floor {
                " beyond the pacer's floor"
            } else {
                ""
            },
            self.missed_refreshes,
            self.missed_refreshes_per_min,
            self.stretches,
            ms(self.stretch_pct),
            ms(self.glass_normal_ms),
            self.glass_stretches,
            ms(self.glass_stretch_pct),
            ms(self.presented_phase_ms),
            self.coverage.isolated,
            self.coverage.isolated_exact,
            self.steady_own_allocs_total,
        )
    }
}

/// The first frame's stamps, ns on the run's clock; 0 = not reached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Startup {
    /// `main` began.
    pub process_start_ns: u64,
    /// The device and the pipelines are ready.
    pub device_ready_ns: u64,
    /// winit returned the window.
    pub window_created_ns: u64,
    /// The surface is on the window's layer and configured.
    pub surface_ready_ns: u64,
    /// `set_visible(true)` returned.
    pub shown_ns: u64,
    /// The first not-occluded report.
    pub visible_ns: u64,
    /// The first frame's build and draw into the retained target began and
    /// ended.
    pub first_draw_start_ns: u64,
    pub first_drawn_ns: u64,
    /// The first frame's start; the first presented frame's acquire,
    /// present call and presented time (the same frame unless its acquire
    /// failed).
    pub first_start_ns: u64,
    pub first_acquired_ns: u64,
    pub first_present_called_ns: u64,
    pub first_presented_ns: u64,
    pub first_glass: Option<Glass>,
    /// Frames built before the first presented one whose drawable acquire
    /// failed, which the window loop retries each period. wgpu-hal 30
    /// acquired nothing before the window server called the window visible;
    /// wgpu-hal 31 refuses a drawable only once the window has been visible
    /// and is occluded (gfx-rs/wgpu#10302).
    pub first_skipped: u32,
}

/// [`Startup`]'s spans in ms, each `None` when a stamp is missing.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StartupSpans {
    pub process_to_window_created: Option<f64>,
    pub created_to_shown: Option<f64>,
    /// The surface on the layer and configured.
    pub created_to_surface_ready: Option<f64>,
    /// The renderer, the target and the link made, the frame thread
    /// started, the window shown.
    pub surface_ready_to_shown: Option<f64>,
    pub shown_to_visible: Option<f64>,
    pub shown_to_first_start: Option<f64>,
    pub visible_to_first_start: Option<f64>,
    pub first_draw: Option<f64>,
    /// Includes the wait for a visible window, when there is one.
    pub first_start_to_acquired: Option<f64>,
    pub first_start_to_present_call: Option<f64>,
    pub first_present_call_to_presented: Option<f64>,
    /// Creation to first present: the span the first-frame target bounds
    /// (50 ms at the median).
    pub created_to_first_present_call: Option<f64>,
    pub created_to_first_presented: Option<f64>,
}

impl Startup {
    /// The spans between the stamps.
    pub fn spans(&self) -> StartupSpans {
        let span = |from: u64, to: u64| {
            (from != 0 && to != 0).then(|| (i128::from(to) - i128::from(from)) as f64 / 1e6)
        };
        StartupSpans {
            process_to_window_created: span(self.process_start_ns, self.window_created_ns),
            created_to_shown: span(self.window_created_ns, self.shown_ns),
            created_to_surface_ready: span(self.window_created_ns, self.surface_ready_ns),
            surface_ready_to_shown: span(self.surface_ready_ns, self.shown_ns),
            shown_to_visible: span(self.shown_ns, self.visible_ns),
            shown_to_first_start: span(self.shown_ns, self.first_start_ns),
            visible_to_first_start: span(self.visible_ns, self.first_start_ns),
            first_draw: span(self.first_draw_start_ns, self.first_drawn_ns),
            first_start_to_acquired: span(self.first_start_ns, self.first_acquired_ns),
            first_start_to_present_call: span(self.first_start_ns, self.first_present_called_ns),
            first_present_call_to_presented: span(
                self.first_present_called_ns,
                self.first_presented_ns,
            ),
            created_to_first_present_call: span(
                self.window_created_ns,
                self.first_present_called_ns,
            ),
            created_to_first_presented: span(self.window_created_ns, self.first_presented_ns),
        }
    }
}
