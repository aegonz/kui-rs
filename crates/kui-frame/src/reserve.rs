//! The learned latch reserve m (ADR-047 amendment, L5 (2026-11-19)): how
//! long before a refresh a frame must be done for the display to show it
//! on that refresh, learned per display and frame latency from where
//! frames really landed.
//!
//! A window's render thread feeds [`ReserveController::observe`] one joined
//! presented outcome per frame ([`PresentedOutcome`]): the frame's exact
//! presented time, the refresh it aimed at V(k+1), its own deadline
//! V(k+1) − m, the instant its present call returned and the display's
//! period T.
//!
//! Lateness is judged from the swap sequence, not from the link's grid
//! alone: the link's period can be some 50 ns off the display's swap
//! cadence, so presented − V(k+1) of on-time frames drifts by milliseconds
//! over minutes, and the display's own swaps wander by a few milliseconds
//! besides. Each key follows the display's on-time phase, presented −
//! V(k+1) of the frames that land within 0.15 T of it, and a frame is late
//! by the nearest whole number of refreshes once it lands at least 0.9 T
//! after that phase. A frame a refresh late whose swap wanders more than
//! 0.1 T early reads clean: the judge would rather miss a miss than count
//! wander as one. Until a frame lands on time by the grid and the window's
//! display depth d ([`crate::DisplayDepth`]), round((presented − V(k+1)) /
//! T) − d judges; that frame starts the phase. Eight clean frames in a row
//! that land together away from the phase move it to them. No frame lands
//! a refresh before its on-time one, so a frame that does shows the phase
//! was learned on late frames (d reads one too deep while most first
//! frames miss): a second within eight refreshes moves the phase to it. A
//! pause of more than half a second between frames forgets the phase.
//!
//! Until a key's phase is first learned (its first frames after
//! [`ReserveController::follow`], while d is unknown), the scheduler gets
//! the ceiling, not m ([`ReserveController::reserve_to_schedule`]), so the
//! frames the phase is learned from land if the display can take them at
//! all. Scheduled with a start value below the display's need, every frame
//! would land a refresh late, d would read one too deep, and nothing in
//! the presented times would show it.
//!
//! - Lateness 0 or less is a clean frame. After
//!   [`CLEAN_FRAMES_PER_STEP_DOWN`] of them in a row, m steps down by
//!   [`RESERVE_STEP_DOWN`]; until the key's first reserve miss, after
//!   [`FAST_CLEAN_FRAMES_PER_STEP_DOWN`] (a fast descent from the start
//!   value: about 35 s from 4 ms to the panel's 2.25 ms at 120 Hz).
//! - A late frame whose present call returned after V(k+1) − m is a cost
//!   miss: the cost estimate was short, not m.
//! - A frame two or more refreshes late is the system compositor's own
//!   buffer chain running deeper (a depth stretch).
//! - A frame one refresh late whose present call was back as early as a
//!   recent clean frame's, or the ceiling before V(k+1), is a compositor
//!   miss: the display took frames done no earlier, so more reserve would
//!   not have helped. The lead compared is V(k+1) less the present call's
//!   return, against the smallest lead of the clean frames among the key's
//!   last 480 to [`LEAD_WINDOW_FRAMES`] frames read; with none there, only
//!   the ceiling counts. Clean frames and frames one refresh late count
//!   toward that window, so a run of late frames ages a lead out and a need
//!   that rose past it is still learned; frames two or more late, which
//!   freeze the rest, do not.
//! - Any other frame one refresh late is a reserve miss: the frame was done
//!   by its deadline, later than the frames the display took, and the
//!   display did not take it. m steps up at once to max(m + 0.25 ms, 1.25 m),
//!   and the key remembers the reserve that missed: m never steps down to it
//!   again until [`MISS_MEMORY`] has passed on the presented-time clock, so
//!   m settles one step above it instead of probing below it again. A frame
//!   scheduled with a smaller m than the one now in force (it was in flight
//!   when m stepped up) is counted and moves nothing: its miss was answered
//!   already. The present call returns before the GPU is done, so a frame
//!   whose GPU work ran past its estimate after an on-time present call
//!   reads as a reserve miss too: m also covers the GPU's tail.
//!
//! Cost misses, depth stretches and compositor misses are counted and move
//! nothing: not m, not the miss memory, not the fast descent, and the clean
//! count goes on through them. A frame one refresh late, its present call
//! back by its deadline, that was scheduled with the ceiling forgets the
//! phase, so the judge learns it again: either the phase is wrong or the
//! display needs more than the ceiling.
//!
//! m stays within [floor, ceiling]. The floor is the 99th percentile of
//! frame-start lateness plus [`RESERVE_FLOOR_GUARD`] ([`reserve_floor`]),
//! and [`UNMEASURED_RESERVE_FLOOR`] until that lateness is measured. The
//! ceiling is min(3/4 T, [`RESERVE_CEILING_CAP`]), never below a measured
//! fixture: 4.55 ms at 165 Hz, 4.75 ms at 120 Hz and below. The ceiling
//! wins over a floor above it. The loop is off (it moves and counts
//! nothing) while presented times are not exact or d is unknown.
//!
//! One reserve per [`ReserveKey`] (display, frame latency), in a fixed
//! array of [`RESERVE_KEYS`]. A key a window comes back to keeps the m it
//! learned there; [`ReserveController::follow`] restarts that key's
//! learning (its clean count, its recent steps up, its phase and its
//! recent leads).
//!
//! The controller reads no clock, allocates nothing and takes no lock. An
//! outcome costs a handful of compares, two integer divisions (three for
//! a late frame), a block-minimum update and one entry write; a step costs
//! a few more.
//!
//! # The paced keys (2026-11-19)
//!
//! The owner ruled that KUI never tears: every present is vsync'd, and
//! the vsync'd pacer ([`crate::Pacer`]) makes the present call at its
//! target − m. Its keys come from [`ReserveController::follow_paced`] and
//! differ from the latch path's ([`ReserveController::follow`]) in four
//! things; everything else (the swap-sequence judge, the lead filter, the
//! miss memory, the steps) is the same:
//! - **m is signed** ([`ReserveController::reserve_ns`]; the [`Duration`]
//!   accessors read a negative m as zero), because the display's deadline
//!   can fall after the pacer's target, but it stays at or above
//!   [`PACED_RESERVE_MIN`] for now.
//! - **The start** is [`PACED_RESERVE_START`] on every display, and m is
//!   learned down from it.
//! - **The bounds** are [[`PACED_RESERVE_MIN`], 3/4 T], and the frame-start
//!   floor ([`ReserveController::set_floor`]) does not apply: the pacer
//!   holds the call to its instant, so a wake that comes late makes the
//!   call late, a cost miss, instead of eating into m. Above 3/4 T the call
//!   nears the previous refresh's latch: on the DELL session 7's leads past
//!   it (5 and 5.5 ms) repeated 116 and 199 refreshes a minute against 64 at
//!   4.5 ms, while the LG held its floor at 10 ms (its 3/4 T) and the panel
//!   at 5.5 ms.
//! - **The cost miss** is a call that returned more than
//!   [`PACED_CALL_SLACK`] after its planned instant target − m (the frame was
//!   not ready, or the wait woke late), not one after the deadline: the
//!   pacer holds every call until then, so each returns a little after it.
//!
//! The pacer judges lateness against its floor: it passes the floor as the
//! depth to [`ReserveController::observe`], and forgets the phase
//! ([`ReserveController::forget_phase`]) when the floor moves.
//!
//! The latch path's start ([`RESERVE_START`]), ceiling
//! ([`RESERVE_CEILING_CAP`]) and fixtures were learned under Immediate,
//! which the owner's decision voids. They stay only for the old core's
//! render thread (`crates/kui`), until that core is removed.

use std::time::Duration;

use crate::latch::LATCH_RESERVE;
use crate::lateness::LatenessHistogram;
use crate::presented_join::refreshes_after_target;

/// Keys one controller keeps. A new key past them replaces the oldest.
pub const RESERVE_KEYS: usize = 4;

/// The start value on a display with no fixture, capped at the ceiling.
pub const RESERVE_START: Duration = Duration::from_millis(4);

/// The smallest step up; a step up is also at least a quarter of m.
pub const RESERVE_STEP_UP: Duration = Duration::from_micros(250);

/// One step down.
pub const RESERVE_STEP_DOWN: Duration = Duration::from_micros(50);

/// Clean frames before m steps down, once the key has had a reserve miss.
pub const CLEAN_FRAMES_PER_STEP_DOWN: u32 = 1_200;

/// Clean frames before m steps down while the key has had no reserve miss
/// (the fast descent from the start value).
pub const FAST_CLEAN_FRAMES_PER_STEP_DOWN: u32 = 120;

/// How long a key remembers the reserve of its last reserve miss, on the
/// presented-time clock: m never steps down to that reserve meanwhile.
pub const MISS_MEMORY: Duration = Duration::from_mins(10);

/// What the floor adds to the frame-start lateness p99.
pub const RESERVE_FLOOR_GUARD: Duration = Duration::from_micros(250);

/// The most the ceiling is at any period.
///
/// A measured fixture above it wins. Past about 5 ms of lead the 165 Hz
/// DELL's frames miss again, and no measured display needs more than
/// 4.25 ms.
pub const RESERVE_CEILING_CAP: Duration = Duration::from_micros(4_750);

/// The lead window's length, in frames read.
///
/// Over these frames (frames two or more late aside) a key keeps the
/// smallest present-call lead of its clean frames, the compositor-miss
/// test's reference: a lead counts for the next 480 to 599 such frames.
pub const LEAD_WINDOW_FRAMES: u32 = 600;

/// The lead window as blocks of frames: the minimum covers the current
/// block and the four before it.
const LEAD_BLOCKS: usize = 5;
const LEAD_BLOCK_FRAMES: u32 = LEAD_WINDOW_FRAMES / LEAD_BLOCKS as u32;

/// A frame landing at least this share of T (in thousandths) after the
/// on-time phase is late; the display's swaps wander up to about 0.85 T.
const LATE_PERMILLE: i64 = 900;

/// Frames within this share of T (in thousandths) of the on-time phase
/// move it, by an eighth of their offset.
const PHASE_TIGHT_PERMILLE: i64 = 150;
const PHASE_FOLLOW: i64 = 8;

/// Clean frames in a row, landing within the tight share of T of each
/// other away from the on-time phase, that move the phase to them.
const PHASE_MOVE_FRAMES: u32 = 8;

/// A pause longer than this between two frames' presented times forgets
/// the phase.
const PHASE_GAP_NS: u64 = 500_000_000;

/// The floor until frame-start lateness is measured: the old fixed
/// reserve, [`LATCH_RESERVE`] (1.5 ms).
pub const UNMEASURED_RESERVE_FLOOR: Duration = LATCH_RESERVE;

/// Frame starts a summary must hold before its p99 sets the floor.
pub const MIN_FLOOR_SAMPLES: u64 = 100;

/// Steps up a minute holds before the next one counts as an oscillation
/// (the stop rule: more than 2 a minute). Counted, never enforced.
pub const OSCILLATION_STEPS_UP: usize = 2;

/// The oscillation window, on the presented-time clock.
const MINUTE_NS: u64 = 60_000_000_000;

/// A frame's m and the one in force are the same within this.
const SAME_RESERVE_NS: i64 = 1_000;

/// Where a paced key's m starts, on every display.
///
/// Session 8's lead sweep (2026-11-19, `first-light/session8/analysis/
/// runs.md`) found where each display's floor steps up a refresh as the
/// call moves later: on the 165 Hz DELL between leads 0.5 and 0 ms (an edge
/// of about 0.25 ms; 1 T at 1.5 ms with 64 repeats a minute, 2 T at 0 ms
/// with 229), on the 75 Hz LG between 0 and −1 ms (about −0.5 ms), and on
/// the 120 Hz panel between 0 and −1 ms (2 T to 3 T; lead 0 already
/// repeated 563 refreshes a minute, so about 0.5 ms). 1.5 ms sits on the
/// low floor everywhere, with margin.
pub const PACED_RESERVE_START: Duration = Duration::from_micros(1_500);

/// The least m a paced key learns down to, a hard minimum.
///
/// It is the DELL's best session-8 lead (6.5 ms call-to-glass p50, 75
/// repeats a minute). Below it the DELL's and the panel's floors step a
/// refresh up (their edges, about 0.25 and 0.5 ms; see
/// [`PACED_RESERVE_START`]), and every miss costs a whole refresh.
pub const PACED_RESERVE_MIN: Duration = Duration::from_micros(500);

/// How late a paced key's present call may return after its planned
/// instant target − m and still be m's.
///
/// It is the wait contract's longest spin ([`crate::PACE_MAX_SPIN`]).
/// Later, it is a cost miss. Session 7's calls returned at most 0.105 ms
/// late at the p99.
pub const PACED_CALL_SLACK: Duration = Duration::from_micros(250);

const fn nanos(duration: Duration) -> u64 {
    let ns = duration.as_nanos();
    if ns > u64::MAX as u128 {
        u64::MAX
    } else {
        ns as u64
    }
}

/// A duration as a signed count, saturating.
const fn signed_nanos(duration: Duration) -> i64 {
    let ns = duration.as_nanos();
    if ns > i64::MAX as u128 {
        i64::MAX
    } else {
        ns as i64
    }
}

/// A stamp or a period as a signed count, saturating.
fn signed(ns: u64) -> i64 {
    i64::try_from(ns).unwrap_or(i64::MAX)
}

/// A signed count as a duration, a negative one as zero.
const fn duration_of(ns: i64) -> Duration {
    if ns <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos(ns.unsigned_abs())
    }
}

/// What a reserve is kept for: the display a window is on and its
/// surface's frame latency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReserveKey {
    /// The display's system id (`CGDirectDisplayID`); 0 when unknown.
    pub display: u32,
    /// The surface's desired maximum frame latency; 0 when unknown.
    pub frame_latency: u32,
}

/// One frame joined with its drawable's presented reading. Stamps are
/// [`crate::timings::stamp_ns`] values; 0 is "none".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentedOutcome {
    /// When the frame reached the glass.
    pub presented_ns: u64,
    /// Whether `presented_ns` is the drawable's own presented time (the
    /// reading's `exact`). The loop is off for any other.
    pub exact: bool,
    /// The refresh the frame aimed at, V(k+1).
    pub target_ns: u64,
    /// The frame's own deadline, V(k+1) − m, with the m it was scheduled
    /// with (`FrameInfo::deadline`).
    pub deadline_ns: u64,
    /// When the frame's present call returned.
    pub present_returned_ns: u64,
    /// The display's native period T.
    pub period_ns: u64,
}

/// How [`ReserveController::observe`] read one outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    /// The loop is off for it: not exact, no display depth, no key yet, or
    /// a stamp missing.
    Off,
    /// It landed on the refresh it aimed at, or earlier.
    Clean,
    /// It missed by one refresh with its present call back by V(k+1) − m,
    /// later than every recent clean frame's and less than the ceiling
    /// before V(k+1): m steps.
    ReserveMiss,
    /// It missed with its present call back after V(k+1) − m.
    CostMiss,
    /// It missed by two or more refreshes (a depth stretch).
    Stretch,
    /// It missed by one refresh with its present call back no later than a
    /// recent clean frame's, or the ceiling before V(k+1).
    CompositorMiss,
}

/// What one key's reserve did since the controller first took the key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReserveCounts {
    /// Steps up taken.
    pub steps_up: u64,
    /// Steps down taken.
    pub steps_down: u64,
    /// Reserve misses, the ones that moved nothing included.
    pub reserve_misses: u64,
    /// Cost misses.
    pub cost_misses: u64,
    /// Frames read while m was at the ceiling.
    pub frames_at_ceiling: u64,
    /// Steps up that came within a minute of [`OSCILLATION_STEPS_UP`]
    /// earlier ones (the stop rule's count).
    pub oscillations: u64,
    /// Frames two or more refreshes late (depth stretches).
    pub stretch_frames: u64,
    /// Frames a refresh late that the display, not m, missed.
    pub compositor_misses: u64,
}

/// One key's reserve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReserveEntry {
    key: ReserveKey,
    /// A paced key's (signed m, its own bounds and cost-miss test; see
    /// the module docs), or the latch path's.
    paced: bool,
    /// A paced key's least m ([`PACED_RESERVE_MIN`]).
    min_ns: i64,
    reserve_ns: i64,
    ceiling_ns: i64,
    fixture_ns: u64,
    period_ns: u64,
    clean_run: u32,
    /// The reserve of the last reserve miss that stepped m up, and that
    /// frame's presented time; `None` for none, or once [`MISS_MEMORY`]
    /// passed.
    miss_ns: Option<i64>,
    miss_at_ns: u64,
    /// Presented times of the latest steps up, newest first; 0 for none.
    recent_steps_up: [u64; OSCILLATION_STEPS_UP],
    /// The display's on-time phase, presented − V(k+1), followed along the
    /// swap sequence; `None` until a frame lands on time by the grid.
    phase_ns: Option<i64>,
    /// Clean frames landing together away from the phase: the last one's
    /// phase, and how many in a row.
    moved_ns: i64,
    moved_run: u32,
    /// The presented time of the last frame read, and of the last one that
    /// landed a refresh or more before the phase; 0 for none.
    last_presented_ns: u64,
    early_ns: u64,
    /// Whether the phase was learned since the key was followed.
    learned: bool,
    /// The smallest present-call lead of the clean frames in each block of
    /// frames read, the current block first (`i64::MAX` for none), and the
    /// frames the current block holds.
    leads: [i64; LEAD_BLOCKS],
    lead_frames: u32,
    counts: ReserveCounts,
}

impl ReserveEntry {
    /// A new latch key's entry: m starts at the fixture, or at
    /// min([`RESERVE_START`], ceiling), within the bounds.
    fn new(key: ReserveKey, period_ns: u64, fixture_ns: u64, floor_ns: u64) -> Self {
        let mut entry = Self::blank(key, period_ns, fixture_ns, false);
        let start = if fixture_ns > 0 {
            signed(fixture_ns)
        } else {
            signed_nanos(RESERVE_START).min(entry.ceiling_ns)
        };
        entry.reserve_ns = entry.bounded(start, floor_ns);
        entry
    }

    /// A new paced key's entry: m starts at [`PACED_RESERVE_START`], within
    /// its bounds.
    fn paced(key: ReserveKey, period_ns: u64) -> Self {
        let mut entry = Self::blank(key, period_ns, 0, true);
        entry.reserve_ns = entry.bounded(signed_nanos(PACED_RESERVE_START), 0);
        entry
    }

    fn blank(key: ReserveKey, period_ns: u64, fixture_ns: u64, paced: bool) -> Self {
        Self {
            key,
            paced,
            min_ns: signed_nanos(PACED_RESERVE_MIN),
            reserve_ns: 0,
            ceiling_ns: ceiling_ns(period_ns, fixture_ns, paced),
            fixture_ns,
            period_ns,
            clean_run: 0,
            miss_ns: None,
            miss_at_ns: 0,
            recent_steps_up: [0; OSCILLATION_STEPS_UP],
            phase_ns: None,
            moved_ns: 0,
            moved_run: 0,
            last_presented_ns: 0,
            early_ns: 0,
            learned: false,
            leads: [i64::MAX; LEAD_BLOCKS],
            lead_frames: 0,
            counts: ReserveCounts::default(),
        }
    }

    /// The lowest m: the frame-start floor on the latch path, the key's
    /// minimum on a paced key (see the module docs).
    fn lower_bound(&self, floor_ns: u64) -> i64 {
        if self.paced {
            self.min_ns
        } else {
            signed(floor_ns)
        }
    }

    /// `m` within [lower bound, ceiling]; the ceiling wins over a lower
    /// bound above it.
    fn bounded(&self, m: i64, floor_ns: u64) -> i64 {
        m.max(self.lower_bound(floor_ns).min(self.ceiling_ns))
            .min(self.ceiling_ns)
    }

    /// The ceiling follows the period; m stays within the bounds. A new
    /// period is a new grid: the phase is learned again, with the ceiling
    /// scheduled meanwhile.
    fn set_period(&mut self, period_ns: u64, floor_ns: u64) {
        if period_ns != self.period_ns {
            self.period_ns = period_ns;
            self.ceiling_ns = ceiling_ns(period_ns, self.fixture_ns, self.paced);
            self.reserve_ns = self.bounded(self.reserve_ns, floor_ns);
            self.forget_phase();
            self.learned = false;
        }
    }

    /// Forget the on-time phase: the grid and d start it again.
    const fn forget_phase(&mut self) {
        self.phase_ns = None;
        self.moved_run = 0;
        self.early_ns = 0;
    }

    /// The frame's lateness in refreshes, from the swap sequence: against
    /// the display's on-time phase once it is known, else `grid` (the
    /// grid's refreshes after V(k+1) less d), whose first on-time frame
    /// starts the phase. Frames close to the phase move it (the link's
    /// period drifts against the swaps); a frame that lands up to 0.9 T
    /// after it is wander, not a miss. Two frames within eight refreshes
    /// landing a refresh or more before it move it to them, and a pause
    /// longer than [`PHASE_GAP_NS`] forgets it.
    fn lateness(&mut self, outcome: &PresentedOutcome, grid: i64) -> i64 {
        if self.last_presented_ns != 0
            && outcome.presented_ns.saturating_sub(self.last_presented_ns) > PHASE_GAP_NS
        {
            self.forget_phase();
        }
        self.last_presented_ns = outcome.presented_ns;
        let phase = signed(outcome.presented_ns).saturating_sub(signed(outcome.target_ns));
        let Some(reference) = self.phase_ns else {
            if grid == 0 {
                self.phase_ns = Some(phase);
            }
            return grid;
        };
        let period = signed(self.period_ns);
        let per_mille = period / 1_000;
        let tight = per_mille * PHASE_TIGHT_PERMILLE;
        let late = per_mille * LATE_PERMILLE;
        let offset = phase.saturating_sub(reference);
        if offset.saturating_abs() < tight {
            self.phase_ns = Some(reference + offset / PHASE_FOLLOW);
            self.moved_run = 0;
            return 0;
        }
        if offset <= -late {
            // No frame lands a refresh before its on-time one: the phase
            // was learned on late frames, whose leads were read clean.
            let window = self.period_ns.saturating_mul(u64::from(PHASE_MOVE_FRAMES));
            if self.early_ns != 0 && outcome.presented_ns.saturating_sub(self.early_ns) <= window {
                self.phase_ns = Some(phase);
                self.early_ns = 0;
                self.leads = [i64::MAX; LEAD_BLOCKS];
                self.lead_frames = 0;
            } else {
                self.early_ns = outcome.presented_ns;
            }
            self.moved_run = 0;
            return 0;
        }
        if offset < late {
            let together = phase.saturating_sub(self.moved_ns).saturating_abs() < tight;
            self.moved_run = if self.moved_run > 0 && together {
                self.moved_run + 1
            } else {
                1
            };
            self.moved_ns = phase;
            if self.moved_run >= PHASE_MOVE_FRAMES {
                self.phase_ns = Some(phase);
                self.moved_run = 0;
            }
            return 0;
        }
        self.moved_run = 0;
        (offset.saturating_add(period / 2) / period).max(1)
    }

    /// A clean frame shown at `presented_ns`: the 1,200th in a row (the
    /// 120th before the key's first reserve miss) steps m down, never below
    /// the floor, and never to a remembered miss's reserve.
    fn clean(&mut self, floor_ns: u64, presented_ns: u64) {
        if self.miss_ns.is_some()
            && presented_ns.saturating_sub(self.miss_at_ns) >= nanos(MISS_MEMORY)
        {
            self.miss_ns = None;
        }
        self.clean_run += 1;
        let run = if self.counts.reserve_misses == 0 {
            FAST_CLEAN_FRAMES_PER_STEP_DOWN
        } else {
            CLEAN_FRAMES_PER_STEP_DOWN
        };
        if self.clean_run < run {
            return;
        }
        self.clean_run = 0;
        let step = signed_nanos(RESERVE_STEP_DOWN);
        let above_miss = self
            .miss_ns
            .map_or(i64::MIN, |miss| miss.saturating_add(step));
        let lowest = self
            .lower_bound(floor_ns)
            .max(above_miss)
            .min(self.ceiling_ns);
        let down = self.reserve_ns.saturating_sub(step).max(lowest);
        if down < self.reserve_ns {
            self.reserve_ns = down;
            self.counts.steps_down += 1;
        }
    }

    /// A reserve miss of a frame scheduled with `frame_reserve_ns`, shown
    /// at `presented_ns`: m steps up at once, unless the frame was
    /// scheduled before the m in force (its miss was answered already) or
    /// m is at the ceiling, and the reserve that missed is remembered.
    fn reserve_miss(&mut self, frame_reserve_ns: i64, presented_ns: u64) {
        self.counts.reserve_misses += 1;
        self.clean_run = 0;
        if frame_reserve_ns.saturating_add(SAME_RESERVE_NS) < self.reserve_ns {
            return;
        }
        let m = self.reserve_ns;
        self.miss_ns = Some(frame_reserve_ns.max(m));
        self.miss_at_ns = presented_ns;
        // At least 0.25 ms, and a quarter of a positive m.
        let up = m
            .saturating_add(signed_nanos(RESERVE_STEP_UP).max(m / 4))
            .min(self.ceiling_ns);
        if up <= m {
            return;
        }
        self.reserve_ns = up;
        self.counts.steps_up += 1;
        let oldest = self.recent_steps_up[OSCILLATION_STEPS_UP - 1];
        if oldest != 0 && presented_ns.saturating_sub(oldest) < MINUTE_NS {
            self.counts.oscillations += 1;
        }
        self.recent_steps_up.rotate_right(1);
        self.recent_steps_up[0] = presented_ns;
    }

    /// One late frame read with `lateness` refreshes (1 or more).
    fn late(&mut self, outcome: &PresentedOutcome, lateness: i64, lead: i64) -> Landing {
        let slack = if self.paced {
            nanos(PACED_CALL_SLACK)
        } else {
            0
        };
        if outcome.present_returned_ns > outcome.deadline_ns.saturating_add(slack) {
            self.counts.cost_misses += 1;
            return Landing::CostMiss;
        }
        if lateness >= 2 {
            self.counts.stretch_frames += 1;
            return Landing::Stretch;
        }
        let frame_reserve_ns = signed(outcome.target_ns) - signed(outcome.deadline_ns);
        if frame_reserve_ns.saturating_add(SAME_RESERVE_NS) >= self.ceiling_ns {
            self.forget_phase();
        }
        if lead >= self.recent_clean_lead().min(self.ceiling_ns) {
            self.counts.compositor_misses += 1;
            return Landing::CompositorMiss;
        }
        self.reserve_miss(frame_reserve_ns, outcome.presented_ns);
        Landing::ReserveMiss
    }

    /// One frame read: a clean one's present-call lead joins the current
    /// block; a full block starts the next and drops the oldest.
    fn note_lead(&mut self, clean_lead: Option<i64>) {
        if let Some(lead) = clean_lead {
            self.leads[0] = self.leads[0].min(lead);
        }
        self.lead_frames += 1;
        if self.lead_frames >= LEAD_BLOCK_FRAMES {
            self.leads.rotate_right(1);
            self.leads[0] = i64::MAX;
            self.lead_frames = 0;
        }
    }

    /// The smallest present-call lead of the clean frames in the window
    /// ([`LEAD_WINDOW_FRAMES`]), `i64::MAX` for none.
    fn recent_clean_lead(&self) -> i64 {
        let mut least = i64::MAX;
        for lead in self.leads {
            least = least.min(lead);
        }
        least
    }

    /// A display or present-mode change: the clean count, the recent steps
    /// up, the phase and the recent leads start over; m and the remembered
    /// miss, which belong to the display, stay.
    const fn restart_learning(&mut self) {
        self.clean_run = 0;
        self.recent_steps_up = [0; OSCILLATION_STEPS_UP];
        self.forget_phase();
        self.learned = false;
        self.leads = [i64::MAX; LEAD_BLOCKS];
        self.lead_frames = 0;
    }

    /// The key.
    pub const fn key(&self) -> ReserveKey {
        self.key
    }

    /// m; a paced key's negative m reads as zero ([`Self::reserve_ns`]).
    pub const fn reserve(&self) -> Duration {
        duration_of(self.reserve_ns)
    }

    /// m in ns, signed.
    pub const fn reserve_ns(&self) -> i64 {
        self.reserve_ns
    }

    /// The ceiling for the latest period.
    pub const fn ceiling(&self) -> Duration {
        duration_of(self.ceiling_ns)
    }

    /// The remembered reserve miss's reserve, which m does not step down
    /// to; `None` before the first, or once [`MISS_MEMORY`] passed. A
    /// negative one reads as zero.
    pub const fn miss_level(&self) -> Option<Duration> {
        match self.miss_ns {
            Some(ns) => Some(duration_of(ns)),
            None => None,
        }
    }

    /// The counts.
    pub const fn counts(&self) -> ReserveCounts {
        self.counts
    }

    /// Whether a reader sees the same in `other`: the key, m, the ceiling,
    /// the miss level and the counts. The learning state (the clean count,
    /// the phase, the runs), which moves every frame, is left out.
    pub fn reads_the_same(&self, other: &Self) -> bool {
        self.key == other.key
            && self.reserve_ns == other.reserve_ns
            && self.ceiling_ns == other.ceiling_ns
            && self.miss_ns == other.miss_ns
            && self.counts == other.counts
    }
}

/// Every key's reserve, the current key and the floor: what a metrics
/// reader copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReserveReport {
    /// The keys' entries, in the order they were taken.
    pub entries: [Option<ReserveEntry>; RESERVE_KEYS],
    /// The key the window is on.
    pub current: Option<ReserveKey>,
    /// The floor in force.
    pub floor: Duration,
}

impl ReserveReport {
    /// A new controller's report: no key, the floor unmeasured.
    pub const EMPTY: Self = Self {
        entries: [None; RESERVE_KEYS],
        current: None,
        floor: UNMEASURED_RESERVE_FLOOR,
    };

    /// Whether a reader sees the same in `other`: the current key, the
    /// floor and each entry ([`ReserveEntry::reads_the_same`]).
    pub fn reads_the_same(&self, other: &Self) -> bool {
        self.current == other.current
            && self.floor == other.floor
            && self
                .entries
                .iter()
                .zip(&other.entries)
                .all(|pair| match pair {
                    (Some(entry), Some(theirs)) => entry.reads_the_same(theirs),
                    (None, None) => true,
                    _ => false,
                })
    }
}

/// The learned reserve of one window. See the module docs.
#[derive(Clone, Copy, Debug)]
pub struct ReserveController {
    entries: [Option<ReserveEntry>; RESERVE_KEYS],
    current: Option<usize>,
    floor_ns: u64,
    /// Where the next new key goes: the oldest entry, or an empty one.
    next: usize,
}

impl Default for ReserveController {
    fn default() -> Self {
        Self::new()
    }
}

impl ReserveController {
    /// No key yet, the floor unmeasured.
    pub const fn new() -> Self {
        Self {
            entries: [None; RESERVE_KEYS],
            current: None,
            floor_ns: nanos(UNMEASURED_RESERVE_FLOOR),
            next: 0,
        }
    }

    /// The window is on `key`, at native period `period`: take its entry,
    /// or a new one starting at `fixture` (a value measured before for
    /// that display) or else at min([`RESERVE_START`], ceiling). Restarts
    /// the key's learning. Returns its m.
    pub fn follow(
        &mut self,
        key: ReserveKey,
        period: Duration,
        fixture: Option<Duration>,
    ) -> Duration {
        let period_ns = nanos(period);
        let floor_ns = self.floor_ns;
        let new = |key| ReserveEntry::new(key, period_ns, fixture.map_or(0, nanos), floor_ns);
        self.take_key(key, false, period_ns, new).reserve()
    }

    /// The window's pacer is on `key`, at native period `period`
    /// ([`crate::Pacer`]): take its paced entry, or a new one starting at
    /// [`PACED_RESERVE_START`]. Restarts the key's learning. Returns its m.
    pub fn follow_paced(&mut self, key: ReserveKey, period: Duration) -> i64 {
        let period_ns = nanos(period);
        self.take_key(key, true, period_ns, |key| {
            ReserveEntry::paced(key, period_ns)
        })
        .reserve_ns
    }

    /// Test only: set the current paced key's least m (signed), to drive
    /// the signed path below [`PACED_RESERVE_MIN`].
    #[cfg(test)]
    pub(crate) fn set_paced_minimum(&mut self, min_ns: i64) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            entry.min_ns = min_ns;
        }
    }

    /// Make `key` current: its entry of the same kind with its learning
    /// restarted, or `new(key)` in place of another kind's entry for it, or
    /// else of the oldest.
    fn take_key(
        &mut self,
        key: ReserveKey,
        paced: bool,
        period_ns: u64,
        new: impl FnOnce(ReserveKey) -> ReserveEntry,
    ) -> ReserveEntry {
        let floor_ns = self.floor_ns;
        let found = self
            .entries
            .iter()
            .position(|slot| slot.is_some_and(|entry| entry.key == key));
        if let Some(index) = found
            && let Some(entry) = self.entries[index].as_mut()
            && entry.paced == paced
        {
            self.current = Some(index);
            entry.set_period(period_ns, floor_ns);
            entry.restart_learning();
            return *entry;
        }
        let index = found.unwrap_or_else(|| {
            let index = self.next;
            self.next = (index + 1) % RESERVE_KEYS;
            index
        });
        let entry = new(key);
        self.entries[index] = Some(entry);
        self.current = Some(index);
        entry
    }

    /// The current key's m, `None` before the first [`Self::follow`]; a
    /// negative m reads as zero ([`Self::reserve_ns`]).
    pub fn reserve(&self) -> Option<Duration> {
        self.current
            .and_then(|index| self.entries[index].map(|entry| entry.reserve()))
    }

    /// Whether the current key's phase was learned since it was followed:
    /// the scheduler then gets m, not the ceiling.
    pub fn learned(&self) -> bool {
        self.current
            .and_then(|index| self.entries[index])
            .is_some_and(|entry| entry.learned)
    }

    /// The current key's m in ns, signed.
    pub fn reserve_ns(&self) -> Option<i64> {
        self.current
            .and_then(|index| self.entries[index].map(|entry| entry.reserve_ns))
    }

    /// Forget the current key's on-time phase: the next frame learns it
    /// again from the grid and the depth it is read with. The pacer calls
    /// this when its floor moves, so lateness is judged against the new
    /// floor at once.
    pub fn forget_phase(&mut self) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            entry.forget_phase();
        }
    }

    /// The floor in force.
    pub const fn floor(&self) -> Duration {
        Duration::from_nanos(self.floor_ns)
    }

    /// Set the floor ([`reserve_floor`]); every latch key's m is raised to
    /// it. Paced keys keep their own bounds (see the module docs).
    pub fn set_floor(&mut self, floor: Duration) {
        self.floor_ns = nanos(floor);
        for entry in self.entries.iter_mut().flatten() {
            entry.reserve_ns = entry.bounded(entry.reserve_ns, self.floor_ns);
        }
    }

    /// Read one presented outcome on the current key, with the window's
    /// display depth `depth`.
    pub fn observe(&mut self, outcome: &PresentedOutcome, depth: Option<i64>) -> Landing {
        let (Some(index), Some(depth)) = (self.current, depth) else {
            return Landing::Off;
        };
        if !outcome.exact || outcome.deadline_ns == 0 || outcome.present_returned_ns == 0 {
            return Landing::Off;
        }
        let Some(refreshes) =
            refreshes_after_target(outcome.presented_ns, outcome.target_ns, outcome.period_ns)
        else {
            return Landing::Off;
        };
        let floor_ns = self.floor_ns;
        let Some(entry) = self.entries[index].as_mut() else {
            return Landing::Off;
        };
        entry.set_period(outcome.period_ns, floor_ns);
        if entry.reserve_ns >= entry.ceiling_ns {
            entry.counts.frames_at_ceiling += 1;
        }
        let lateness = entry.lateness(outcome, refreshes.saturating_sub(depth));
        entry.learned |= entry.phase_ns.is_some();
        let lead = signed(outcome.target_ns) - signed(outcome.present_returned_ns);
        if lateness <= 0 {
            entry.clean(floor_ns, outcome.presented_ns);
            entry.note_lead(Some(lead));
            return Landing::Clean;
        }
        let landing = entry.late(outcome, lateness, lead);
        if lateness < 2 {
            entry.note_lead(None);
        }
        landing
    }

    /// The m the scheduler is to use on the current key: its m once the
    /// key's phase is learned, its ceiling before (see the module docs);
    /// `None` before the first [`Self::follow`].
    pub fn reserve_to_schedule(&self) -> Option<Duration> {
        self.reserve_to_schedule_ns().map(duration_of)
    }

    /// [`Self::reserve_to_schedule`] in ns, signed.
    pub fn reserve_to_schedule_ns(&self) -> Option<i64> {
        let entry = self.entries[self.current?]?;
        Some(if entry.learned {
            entry.reserve_ns
        } else {
            entry.ceiling_ns
        })
    }

    /// Every key's entry, the current key and the floor.
    pub fn report(&self) -> ReserveReport {
        ReserveReport {
            entries: self.entries,
            current: self
                .current
                .and_then(|index| self.entries[index].map(|entry| entry.key)),
            floor: self.floor(),
        }
    }
}

/// The floor from a window's frame-start summaries.
///
/// The p99 of latch-started frames plus [`RESERVE_FLOOR_GUARD`]. When the frame's chain overflows its slot
/// (L(k) clamped to V(k), so frames start at the tick), the larger of that
/// and the tick-started p99. A summary with fewer than
/// [`MIN_FLOOR_SAMPLES`] samples is unmeasured; with none measured the
/// floor is [`UNMEASURED_RESERVE_FLOOR`].
pub fn reserve_floor(
    latch: &LatenessHistogram,
    tick: &LatenessHistogram,
    chain_overflows: bool,
) -> Duration {
    let p99 = |summary: &LatenessHistogram| {
        if summary.samples() >= MIN_FLOOR_SAMPLES {
            summary.percentile(990)
        } else {
            None
        }
    };
    let late = if chain_overflows {
        p99(latch).max(p99(tick))
    } else {
        p99(latch)
    };
    late.map_or(UNMEASURED_RESERVE_FLOOR, |late| late + RESERVE_FLOOR_GUARD)
}

/// The ceiling: on the latch path min(3/4 T, [`RESERVE_CEILING_CAP`]),
/// never below a measured fixture; on a paced key 3/4 T (see the module
/// docs).
fn ceiling_ns(period_ns: u64, fixture_ns: u64, paced: bool) -> i64 {
    let three_quarters = signed(period_ns.saturating_mul(3) / 4);
    if paced {
        return three_quarters;
    }
    three_quarters
        .min(signed_nanos(RESERVE_CEILING_CAP))
        .max(signed(fixture_ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presented_join::DisplayDepth;

    const US: u64 = 1_000;
    const MS: u64 = 1_000_000;
    /// 120 Hz, 165 Hz and 75 Hz: the panel, the DELL and the LG.
    const T120: u64 = 8_333_333;
    const T165: u64 = 6_060_606;
    const T75: u64 = 13_333_333;
    /// The first refresh the tests aim at.
    const BASE: u64 = 1_000 * MS;
    const FAST: u64 = FAST_CLEAN_FRAMES_PER_STEP_DOWN as u64;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    const PANEL: ReserveKey = ReserveKey {
        display: 1,
        frame_latency: 1,
    };

    /// Frame `k` on a display of period `period` scheduled with reserve
    /// `m`, its present call back `lead` before V(k+1), shown `refreshes`
    /// refreshes after it.
    fn frame(period: u64, k: u64, m: u64, lead: u64, refreshes: u64) -> PresentedOutcome {
        let target = BASE + k * period;
        PresentedOutcome {
            presented_ns: target + refreshes * period + 20 * US,
            exact: true,
            target_ns: target,
            deadline_ns: target - m,
            present_returned_ns: target - lead,
            period_ns: period,
        }
    }

    /// A controller on the panel's key at 120 Hz, at depth 0.
    fn panel() -> ReserveController {
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(T120), None);
        controller
    }

    /// The same, starting at a fixture of `m`, where steps stay under the
    /// ceiling.
    fn panel_from(m: u64) -> ReserveController {
        let mut controller = ReserveController::new();
        controller.follow(
            PANEL,
            Duration::from_nanos(T120),
            Some(Duration::from_nanos(m)),
        );
        controller
    }

    fn m_ns(controller: &ReserveController) -> u64 {
        nanos(controller.reserve().expect("a key"))
    }

    fn counts(controller: &ReserveController) -> ReserveCounts {
        let report = controller.report();
        let key = report.current.expect("a key");
        report
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.key() == key)
            .expect("the current key's entry")
            .counts()
    }

    /// `n` clean frames from frame `k`, each back 1 ms before m: returns
    /// the next frame index.
    fn clean_frames(controller: &mut ReserveController, k: u64, n: u64) -> u64 {
        for i in 0..n {
            let m = m_ns(controller);
            let landing = controller.observe(&frame(T120, k + i, m, m + MS, 0), Some(0));
            assert_eq!(landing, Landing::Clean);
        }
        k + n
    }

    /// A paced frame `k` at 75 Hz scheduled with the signed `m`, its call
    /// back `after` past its instant target − m, shown `refreshes` after
    /// its target.
    fn paced_frame(k: u64, m: i64, after: i64, refreshes: u64) -> PresentedOutcome {
        let target = BASE + k * T75;
        let deadline = target.saturating_add_signed(-m);
        PresentedOutcome {
            presented_ns: target + refreshes * T75 + 20 * US,
            exact: true,
            target_ns: target,
            deadline_ns: deadline,
            present_returned_ns: deadline.saturating_add_signed(after),
            period_ns: T75,
        }
    }

    /// A paced key (the pacer's): m starts at 1.5 ms on every display; the
    /// ceiling is 3/4 T, past the latch path's cap, and scheduled until the
    /// phase is learned; the frame-start floor does not bind it; m learns
    /// down to its 0.5 ms minimum and stops there. A call back up to 0.25 ms
    /// past its instant is m's (a reserve miss steps m up), later a cost
    /// miss. m is signed: below a minimum moved under zero it reads as
    /// zero through the `Duration` accessors. The latch path is untouched.
    #[test]
    fn a_paced_key_starts_at_1_5_ms_and_stops_at_its_minimum() {
        const DELL: ReserveKey = ReserveKey {
            display: 2,
            frame_latency: 2,
        };
        const LG: ReserveKey = ReserveKey {
            display: 3,
            frame_latency: 1,
        };
        let start = signed_nanos(PACED_RESERVE_START);
        let min = signed_nanos(PACED_RESERVE_MIN);
        let mut controller = ReserveController::new();
        controller.set_floor(ms(2));
        let dell = controller.follow_paced(DELL, Duration::from_nanos(T165));
        let lg = controller.follow_paced(LG, Duration::from_nanos(T75));
        assert_eq!((dell, lg), (start, start));
        let ceiling = signed(T75 * 3 / 4);
        let entry = controller.report().entries[1].expect("the LG's entry");
        assert_eq!(signed(nanos(entry.ceiling())), ceiling);
        assert!(entry.ceiling() > RESERVE_CEILING_CAP);
        assert_eq!(controller.reserve_to_schedule_ns(), Some(ceiling));

        let mut k = 0;
        while k < 30 * FAST {
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
            k += 1;
        }
        assert_eq!(controller.reserve_ns(), Some(min));
        assert_eq!(controller.reserve_to_schedule_ns(), Some(min));
        assert_eq!(counts(&controller).steps_down, 20, "1.5 to 0.5 ms");

        let late_by = |after_us: i64| paced_frame(k, min, after_us * 1_000, 1);
        assert_eq!(
            controller.observe(&late_by(260), Some(0)),
            Landing::CostMiss
        );
        assert_eq!(controller.reserve_ns(), Some(min));
        assert_eq!(
            controller.observe(&late_by(240), Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(controller.reserve_ns(), Some(min + signed(250 * US)));

        // The signed path, with the minimum moved below zero.
        controller.set_paced_minimum(-2 * signed(MS));
        let mut k = 100_000;
        while controller.reserve_ns() > Some(-signed(MS)) {
            let m = controller.reserve_ns().expect("a key");
            controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
            k += 1;
            assert!(k < 200_000, "m descends through zero");
        }
        assert_eq!(controller.reserve(), Some(Duration::ZERO));
        assert_eq!(controller.reserve_to_schedule(), Some(Duration::ZERO));

        // A latch key on the same display replaces the paced entry, at the
        // latch path's start, floor and cap.
        assert_eq!(
            controller.follow(DELL, Duration::from_nanos(T165), None),
            ms(4)
        );
        controller.set_floor(us(4_400));
        assert_eq!(controller.reserve(), Some(us(4_400)));
        assert_eq!(
            controller.follow_paced(DELL, Duration::from_nanos(T165)),
            start
        );
    }

    /// A miss with the present call back 0.1 ms before V(k+1) − m: the
    /// display's reserve signal. m steps up at once, by a quarter of itself
    /// above 1 ms and by 0.25 ms below, never past the ceiling.
    #[test]
    fn a_reserve_miss_raises_the_reserve_at_once() {
        let mut controller = panel_from(2 * MS);
        let landing = controller.observe(&frame(T120, 0, 2 * MS, 2 * MS + 100 * US, 1), Some(0));
        assert_eq!(landing, Landing::ReserveMiss);
        assert_eq!(controller.reserve(), Some(us(2_500)), "1.25 m");
        let after = counts(&controller);
        assert_eq!((after.steps_up, after.reserve_misses), (1, 1));

        // From the start value, 4 ms: 1.25 m is 5 ms, past the 4.75 ms cap.
        let mut start = panel();
        assert_eq!(start.reserve(), Some(ms(4)), "the start value");
        start.observe(&frame(T120, 0, 4 * MS, 4 * MS + 100 * US, 1), Some(0));
        assert_eq!(start.reserve(), Some(RESERVE_CEILING_CAP));

        // Below 1 ms the 0.25 ms step is the larger.
        let mut small = ReserveController::new();
        small.set_floor(us(300));
        small.follow(PANEL, Duration::from_nanos(T120), Some(us(600)));
        assert_eq!(small.reserve(), Some(us(600)));
        small.observe(&frame(T120, 0, 600 * US, 700 * US, 1), Some(0));
        assert_eq!(small.reserve(), Some(us(850)), "m + 0.25 ms");

        // The depth counts: at depth 2 a frame two refreshes after its
        // target is on time, and three is a miss.
        let mut deep = panel_from(2 * MS);
        assert_eq!(
            deep.observe(&frame(T120, 0, 2 * MS, 3 * MS, 2), Some(2)),
            Landing::Clean
        );
        assert_eq!(
            deep.observe(&frame(T120, 1, 2 * MS, 2_100 * US, 3), Some(2)),
            Landing::ReserveMiss
        );
        assert_eq!(deep.reserve(), Some(us(2_500)));
    }

    /// A frame that was in flight when m stepped up was scheduled with the
    /// old m: its miss is counted, and m does not step again for it, nor
    /// for the second frame in flight. A frame scheduled with the new m
    /// that misses steps again.
    #[test]
    fn a_miss_scheduled_before_a_step_up_does_not_step_again() {
        let mut controller = panel_from(2 * MS);
        let miss = |k, m: u64| frame(T120, k, m, m + 100 * US, 1);
        controller.observe(&miss(0, 2 * MS), Some(0));
        assert_eq!(controller.reserve(), Some(us(2_500)));
        // Frames 1 and 2 were produced with m = 2 ms and miss too.
        assert_eq!(
            controller.observe(&miss(1, 2 * MS), Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(
            controller.observe(&miss(2, 2 * MS), Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(controller.reserve(), Some(us(2_500)), "answered already");
        let after = counts(&controller);
        assert_eq!((after.reserve_misses, after.steps_up), (3, 1));
        // Frame 3, with the new m, lands; frame 4, with it too, misses and
        // steps again.
        let landed = frame(T120, 3, 2_500 * US, 3 * MS, 0);
        assert_eq!(controller.observe(&landed, Some(0)), Landing::Clean);
        assert_eq!(
            controller.observe(&miss(4, 2_500 * US), Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(controller.reserve(), Some(us(3_125)));
    }

    /// A miss whose present call came back after V(k+1) − m is the cost
    /// estimate's: m does not move, the clean count goes on through it, and
    /// the fast descent goes on too.
    #[test]
    fn a_late_present_call_does_not_move_the_reserve() {
        let mut controller = panel();
        let k = clean_frames(&mut controller, 0, FAST - 1);
        // Back 1 ms before V(k+1), 3 ms after V(k+1) − m: a cost miss.
        let landing = controller.observe(&frame(T120, k, 4 * MS, MS, 1), Some(0));
        assert_eq!(landing, Landing::CostMiss);
        assert_eq!(controller.reserve(), Some(ms(4)));
        let after = counts(&controller);
        assert_eq!(
            (after.cost_misses, after.reserve_misses, after.steps_up),
            (1, 0, 0)
        );
        // The 120th clean frame still steps down: the cost miss did not
        // restart the count, nor end the fast descent.
        clean_frames(&mut controller, k + 1, 1);
        assert_eq!(controller.reserve(), Some(us(3_950)));
    }

    /// After the key's first reserve miss, 1,199 clean frames move
    /// nothing; the 1,200th steps m down 0.05 ms. A reserve miss restarts
    /// the count.
    #[test]
    fn the_reserve_steps_down_only_after_1200_clean_frames() {
        let mut controller = panel_from(2 * MS);
        controller.observe(&frame(T120, 0, 2 * MS, 3 * MS, 1), Some(0));
        assert_eq!(controller.reserve(), Some(us(2_500)));
        let n = u64::from(CLEAN_FRAMES_PER_STEP_DOWN);
        let k = clean_frames(&mut controller, 1, n - 1);
        assert_eq!(controller.reserve(), Some(us(2_500)));
        let k = clean_frames(&mut controller, k, 1);
        assert_eq!(controller.reserve(), Some(us(2_450)));
        assert_eq!(counts(&controller).steps_down, 1);
        // 1,199 more, then a reserve miss: the count starts over.
        let k = clean_frames(&mut controller, k, n - 1);
        controller.observe(&frame(T120, k, 2_450 * US, 3 * MS, 1), Some(0));
        let up = m_ns(&controller);
        assert_eq!(up, 2_450 * US + 2_450 * US / 4);
        let k = clean_frames(&mut controller, k + 1, n - 1);
        assert_eq!(m_ns(&controller), up, "the miss restarted the count");
        clean_frames(&mut controller, k, 1);
        assert_eq!(m_ns(&controller), up - 50 * US);
        assert_eq!(counts(&controller).steps_down, 2);
    }

    /// Until the key's first reserve miss m steps down every 120 clean
    /// frames; the first reserve miss ends that, and the 1,200-frame rule
    /// applies from then on.
    #[test]
    fn the_first_reserve_miss_ends_the_fast_descent() {
        let mut controller = panel();
        let k = clean_frames(&mut controller, 0, FAST - 1);
        assert_eq!(controller.reserve(), Some(ms(4)));
        let k = clean_frames(&mut controller, k, FAST + 1);
        assert_eq!(controller.reserve(), Some(us(3_900)), "two fast steps");
        controller.observe(&frame(T120, k, 3_900 * US, 4 * MS, 1), Some(0));
        let up = nanos(RESERVE_CEILING_CAP);
        assert_eq!(m_ns(&controller), up, "1.25 m, at the cap");
        let k = clean_frames(&mut controller, k + 1, FAST);
        assert_eq!(m_ns(&controller), up, "no fast step after the miss");
        let slow = u64::from(CLEAN_FRAMES_PER_STEP_DOWN);
        clean_frames(&mut controller, k, slow - FAST);
        assert_eq!(m_ns(&controller), up - 50 * US);
    }

    /// A reserve miss leaves its reserve in the key's memory: m steps back
    /// down to one step above it and stays there, with no second miss.
    /// [`MISS_MEMORY`] later on the presented-time clock the memory is
    /// gone and m steps down past it again.
    #[test]
    fn m_never_steps_down_to_a_remembered_miss() {
        let mut controller = panel_from(2 * MS);
        controller.observe(&frame(T120, 0, 2 * MS, 3 * MS, 1), Some(0));
        assert_eq!(controller.reserve(), Some(us(2_500)));
        let entry = |c: &ReserveController| c.report().entries[0].expect("the panel's entry");
        assert_eq!(entry(&controller).miss_level(), Some(ms(2)));
        // Five minutes of clean frames: 10 steps would reach 2 ms.
        let slow = u64::from(CLEAN_FRAMES_PER_STEP_DOWN);
        let k = clean_frames(&mut controller, 1, 30 * slow);
        assert_eq!(
            controller.reserve(),
            Some(us(2_050)),
            "one step above the miss"
        );
        assert_eq!(counts(&controller).steps_down, 9);
        // 625 s after the miss, the memory is gone.
        assert!(k < 75_000);
        clean_frames(&mut controller, 75_000, slow);
        assert_eq!(entry(&controller).miss_level(), None);
        assert_eq!(controller.reserve(), Some(ms(2)));
    }

    /// Readings that are not exact, or that come before the display depth
    /// is known, move and count nothing; the same readings once exact with
    /// a depth do.
    #[test]
    fn the_loop_is_off_until_presented_times_are_exact() {
        let mut controller = panel();
        let miss = frame(T120, 0, 4 * MS, 4 * MS + 100 * US, 1);
        let inexact = PresentedOutcome {
            exact: false,
            ..miss
        };
        let n = u64::from(CLEAN_FRAMES_PER_STEP_DOWN);
        for k in 0..2 * n {
            let clean = PresentedOutcome {
                exact: false,
                ..frame(T120, k, 4 * MS, 5 * MS, 0)
            };
            assert_eq!(controller.observe(&clean, Some(0)), Landing::Off);
        }
        assert_eq!(controller.observe(&inexact, Some(0)), Landing::Off);
        assert_eq!(controller.observe(&miss, None), Landing::Off, "no depth");
        let no_return = PresentedOutcome {
            present_returned_ns: 0,
            ..miss
        };
        assert_eq!(controller.observe(&no_return, Some(0)), Landing::Off);
        assert_eq!(controller.reserve(), Some(ms(4)));
        assert_eq!(counts(&controller), ReserveCounts::default());
        // No key yet: off too.
        let mut keyless = ReserveController::new();
        assert_eq!(keyless.observe(&miss, Some(0)), Landing::Off);
        assert_eq!(keyless.reserve(), None);
        // Positive control: exact, with a depth.
        assert_eq!(controller.observe(&miss, Some(0)), Landing::ReserveMiss);
        assert_eq!(controller.reserve(), Some(RESERVE_CEILING_CAP));
    }

    /// Misses with a landed frame between them, from `controller`'s m, on
    /// a display of period `period`: m after each.
    fn misses_apart(controller: &mut ReserveController, period: u64, n: u64) -> Vec<u64> {
        (0..n)
            .map(|i| {
                let m = m_ns(controller);
                controller.observe(&frame(period, 2 * i, m, m + MS, 0), Some(0));
                controller.observe(&frame(period, 2 * i + 1, m, m + 100 * US, 1), Some(0));
                m_ns(controller)
            })
            .collect()
    }

    /// m stops at the ceiling, min(3/4 T, 4.75 ms), and at the floor, and
    /// the frames at the ceiling are counted. On the DELL's 6.058 ms
    /// period the ceiling is 3/4 T, 4.54 ms: m never passes 4.75 ms there.
    /// A floor above m raises it; a floor above the ceiling yields to it.
    /// Positive control: a fixture above the ceiling lifts it to the
    /// fixture.
    #[test]
    fn the_reserve_never_leaves_its_floor_and_ceiling() {
        let mut controller = panel();
        let cap = nanos(RESERVE_CEILING_CAP);
        assert_eq!(
            misses_apart(&mut controller, T120, 3),
            [cap; 3],
            "4 ms → the cap"
        );
        let at_ceiling = counts(&controller);
        assert_eq!(at_ceiling.steps_up, 1, "no step past the ceiling");
        // At the ceiling a miss back by its deadline is back the ceiling
        // before V(k+1): the compositor's.
        assert_eq!(
            (at_ceiling.reserve_misses, at_ceiling.compositor_misses),
            (1, 2)
        );
        assert_eq!(
            at_ceiling.frames_at_ceiling, 4,
            "every frame after the step"
        );
        let report = controller.report().entries[0].expect("the panel's entry");
        assert_eq!(report.ceiling(), RESERVE_CEILING_CAP, "at 120 Hz");

        // The DELL at 165 Hz: 4 ms → 3/4 T, 4.54 ms, and no further.
        let dell = 6_058_000;
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(dell), None);
        let reserves = misses_apart(&mut controller, dell, 4);
        assert_eq!(reserves, [dell * 3 / 4; 4]);
        assert!(reserves.iter().all(|&m| m <= cap));
        // The LG at 75 Hz: the cap, not 3/4 T (10 ms).
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(T75), None);
        assert_eq!(misses_apart(&mut controller, T75, 2), [cap; 2]);

        // The floor: 3.9 ms stops two steps down from 4 ms.
        let mut floored = panel();
        floored.set_floor(us(3_900));
        let n = u64::from(CLEAN_FRAMES_PER_STEP_DOWN);
        clean_frames(&mut floored, 0, 4 * n);
        assert_eq!(floored.reserve(), Some(us(3_900)));
        assert_eq!(counts(&floored).steps_down, 2);
        floored.set_floor(us(4_500));
        assert_eq!(floored.reserve(), Some(us(4_500)), "a floor raises m");
        floored.set_floor(ms(7));
        assert_eq!(
            floored.reserve(),
            Some(RESERVE_CEILING_CAP),
            "the ceiling wins"
        );
        assert_eq!(floored.floor(), ms(7));

        // Positive control: a fixture of 7 ms at 120 Hz.
        let mut fixture = ReserveController::new();
        assert_eq!(
            fixture.follow(PANEL, Duration::from_nanos(T120), Some(ms(7))),
            ms(7),
            "the start value"
        );
        assert_eq!(
            misses_apart(&mut fixture, T120, 2),
            [7 * MS; 2],
            "the fixture's ceiling"
        );
        assert_eq!(counts(&fixture).frames_at_ceiling, 4);
        // Without the fixture, the start value is capped at 3/4 T.
        let mut fast = ReserveController::new();
        let t240 = Duration::from_nanos(4_166_666);
        assert_eq!(
            fast.follow(PANEL, t240, None),
            Duration::from_nanos(3_124_999)
        );
    }

    /// Each (display, frame latency) keeps its own m; a key the window
    /// comes back to resumes the m it learned there, with its learning
    /// restarted. A fifth key replaces the oldest.
    #[test]
    fn each_display_and_latency_keeps_its_own_reserve() {
        let t = Duration::from_nanos(T120);
        let latency_2 = ReserveKey {
            display: 1,
            frame_latency: 2,
        };
        let other_display = ReserveKey {
            display: 2,
            frame_latency: 1,
        };
        let mut controller = panel();
        clean_frames(&mut controller, 0, FAST);
        assert_eq!(controller.reserve(), Some(us(3_950)));
        assert_eq!(controller.follow(latency_2, t, None), ms(4));
        assert_eq!(controller.follow(other_display, t, None), ms(4));
        controller.observe(&frame(T120, 0, 4 * MS, 4_100 * US, 1), Some(0));
        let stepped = RESERVE_CEILING_CAP;
        assert_eq!(controller.reserve(), Some(stepped));
        assert_eq!(controller.follow(PANEL, t, None), us(3_950), "kept");
        assert_eq!(controller.follow(other_display, t, None), stepped, "kept");
        assert_eq!(controller.follow(latency_2, t, None), ms(4));
        let report = controller.report();
        assert_eq!(report.current, Some(latency_2));
        assert_eq!(report.entries.iter().flatten().count(), 3);

        // A fifth key replaces the oldest, the panel's.
        controller.follow(
            ReserveKey {
                display: 3,
                frame_latency: 1,
            },
            t,
            None,
        );
        controller.follow(
            ReserveKey {
                display: 4,
                frame_latency: 1,
            },
            t,
            None,
        );
        assert_eq!(controller.follow(PANEL, t, None), ms(4), "a new entry");
        assert_eq!(
            controller.follow(other_display, t, None),
            stepped,
            "still kept"
        );
    }

    /// A display change (or a present-mode change, which follows the same
    /// key again) restarts that key's learning: clean frames from before
    /// it do not count toward the next step down.
    #[test]
    fn a_display_change_restarts_the_learning() {
        let t = Duration::from_nanos(T120);
        let other = ReserveKey {
            display: 2,
            frame_latency: 1,
        };
        let mut controller = panel();
        let k = clean_frames(&mut controller, 0, FAST - 20);
        controller.follow(other, t, None);
        controller.follow(PANEL, t, None);
        let k = clean_frames(&mut controller, k, FAST - 1);
        assert_eq!(controller.reserve(), Some(ms(4)), "restarted");
        let k = clean_frames(&mut controller, k, 1);
        assert_eq!(controller.reserve(), Some(us(3_950)));
        // The same key followed again (a present-mode change) restarts it.
        let k = clean_frames(&mut controller, k, FAST - 1);
        controller.follow(PANEL, t, None);
        clean_frames(&mut controller, k, FAST - 1);
        assert_eq!(controller.reserve(), Some(us(3_950)));
    }

    /// The stop rule's counter: a third step up within a minute (on the
    /// presented-time clock) is an oscillation. The controller still steps.
    #[test]
    fn three_steps_up_within_a_minute_count_as_an_oscillation() {
        /// A landed frame, back 3 ms before V(k+1), then a miss, about
        /// `seconds` in.
        fn miss_at(controller: &mut ReserveController, seconds: u64) {
            let m = m_ns(controller);
            let k = seconds * 120;
            controller.observe(&frame(T120, k, m, 3 * MS, 0), Some(0));
            let landing = controller.observe(&frame(T120, k + 1, m, m + 100 * US, 1), Some(0));
            assert_eq!(landing, Landing::ReserveMiss);
        }
        // From 0.5 ms, so five steps stay under the ceiling.
        let mut controller = ReserveController::new();
        controller.set_floor(us(300));
        controller.follow(PANEL, Duration::from_nanos(T120), Some(us(500)));
        miss_at(&mut controller, 0);
        miss_at(&mut controller, 20);
        assert_eq!(counts(&controller).oscillations, 0, "two in a minute");
        miss_at(&mut controller, 40);
        let three = counts(&controller);
        assert_eq!((three.steps_up, three.oscillations), (3, 1));
        // A fourth, 70 s after the second: two in its minute (40 and 90).
        miss_at(&mut controller, 90);
        assert_eq!(counts(&controller).oscillations, 1);
        // A fifth 5 s later: the third within a minute (40, 90, 95).
        miss_at(&mut controller, 95);
        assert_eq!(counts(&controller).oscillations, 2);
        assert_eq!(counts(&controller).steps_up, 5, "never enforced");
    }

    /// A display that shows a frame on its target only when the frame is
    /// done at least `need` before it, at depth `depth`.
    #[derive(Clone, Copy)]
    struct Compositor {
        period: u64,
        need: u64,
        depth: i64,
    }

    /// What a converging run did from its first step up (its first probe
    /// below the need) on.
    #[derive(Debug)]
    struct Settled {
        /// The frame of the first step up.
        first_step_up: u64,
        lowest: u64,
        highest: u64,
        mean: u64,
        steps_up_per_minute: f64,
        /// Reserve misses of frames scheduled with the start value, on a
        /// display that needs more than it.
        start_misses: u64,
        counts: ReserveCounts,
    }

    /// Run `frames` frames on `display`. Each frame is scheduled with the m
    /// the controller gave two frames earlier (two frames in flight), and
    /// its present call comes back a slack before its deadline V(k+1) − m,
    /// the slacks taken in turn from `slacks_us`. The depth is read as the
    /// render thread reads it: the most common lateness of the frames
    /// before, none until 30 of them.
    fn converge(display: Compositor, frames: u64, slacks_us: &[u64]) -> Settled {
        let mut controller = ReserveController::new();
        controller.set_floor(us(400));
        controller.follow(PANEL, Duration::from_nanos(display.period), None);
        let start = m_ns(&controller);
        let scheduled = |c: &ReserveController| nanos(c.reserve_to_schedule().expect("a key"));
        let mut in_flight = [scheduled(&controller); 2];
        let mut depth = DisplayDepth::new();
        let mut first_step_up = None;
        let mut start_misses = 0;
        let (mut lowest, mut highest, mut sum, mut settled_frames) = (u64::MAX, 0, 0_u128, 0);
        for k in 0..frames {
            let before = m_ns(&controller);
            let m = in_flight[k as usize % 2];
            let target = BASE + k * display.period;
            let lead = m + slacks_us[k as usize % slacks_us.len()] * US;
            let late = i64::from(lead < display.need);
            let refreshes = (display.depth + late) as u64;
            let outcome = PresentedOutcome {
                presented_ns: target + refreshes * display.period + 20 * US,
                exact: true,
                target_ns: target,
                deadline_ns: target - m,
                present_returned_ns: target - lead,
                period_ns: display.period,
            };
            let estimate = depth.estimate();
            depth.sample(refreshes as i64);
            let landing = controller.observe(&outcome, estimate);
            assert!(
                matches!(
                    landing,
                    Landing::Off | Landing::Clean | Landing::ReserveMiss
                ),
                "no present call is late, no frame is two late, every miss is m's: {landing:?}"
            );
            if landing == Landing::ReserveMiss && m == start && counts(&controller).steps_down == 0
            {
                start_misses += 1;
            }
            let now = m_ns(&controller);
            if now > before && first_step_up.is_none() {
                first_step_up = Some(k);
            }
            in_flight[k as usize % 2] = scheduled(&controller);
            if first_step_up.is_some() {
                lowest = lowest.min(now);
                highest = highest.max(now);
                sum += u128::from(now);
                settled_frames += 1;
            }
        }
        let counts = counts(&controller);
        let minutes = (frames * display.period) as f64 / MINUTE_NS as f64;
        Settled {
            first_step_up: first_step_up.expect("m reached the need"),
            lowest,
            highest,
            mean: (sum / settled_frames.max(1)) as u64,
            steps_up_per_minute: counts.steps_up as f64 / minutes,
            start_misses,
            counts,
        }
    }

    /// Twenty minutes of frames at both ends of the three measured
    /// displays' needs (the panel 2.0 to 2.25 ms at 120 Hz, the DELL 3.25
    /// to 4.25 ms at 165 Hz, the LG 2.25 to 2.5 ms at 75 Hz), from the
    /// start value 4 ms, with present calls back `slacks_us` before their
    /// deadlines in turn. Below the start value the fast descent reaches
    /// the need within 120 frames a step. Above it (the DELL's 4.25 ms) the
    /// first frames, scheduled with the ceiling, land and teach the phase;
    /// the first ones with the start value miss and m steps up. The miss
    /// memory then holds m one step above the miss. From the first step up
    /// on, m never goes more than one step below the need nor above the
    /// first step's peak, and its mean is within 0.10 ms above the need; at
    /// most two probes below the need in the run (the memory expires once)
    /// besides the start value's own, each missing with its own frame and
    /// at most the one in flight with the same m; no oscillation, no cost,
    /// stretch or compositor miss. Printed with `--nocapture`.
    fn check_convergence(slacks_us: &[u64]) {
        let fixtures = [
            ("panel low", T120, 2 * MS),
            ("panel high", T120, 2_250 * US),
            ("DELL low", T165, 3_250 * US),
            ("DELL high", T165, 4_250 * US),
            ("LG low", T75, 2_250 * US),
            ("LG high", T75, 2_500 * US),
        ];
        let step = 50 * US;
        let start = nanos(RESERVE_START);
        for (name, period, need) in fixtures {
            let display = Compositor {
                period,
                need,
                depth: 1,
            };
            let frames = 20 * MINUTE_NS / period;
            let settled = converge(display, frames, slacks_us);
            println!("{name}: {settled:?}");
            if need > start {
                assert!(settled.first_step_up < FAST, "{name}: at once: {settled:?}");
                assert!((1..=2).contains(&settled.start_misses), "{name}");
            } else {
                let descent = (start - need) / step + 2;
                assert!(
                    (FAST..=descent * FAST).contains(&settled.first_step_up),
                    "{name}: the fast descent: {settled:?}"
                );
                assert_eq!(settled.start_misses, 0, "{name}");
            }
            assert!(settled.lowest + step >= need, "{name}: {settled:?}");
            let from = need.max(start);
            let peak = (from + 250 * US)
                .max(from * 5 / 4)
                .min(ceiling_ns(period, 0, false) as u64);
            assert!(settled.highest <= peak, "{name}: {settled:?}");
            assert!(settled.mean + step >= need, "{name}: {settled:?}");
            assert!(settled.mean <= need + 100 * US, "{name}: {settled:?}");
            let probes = settled.counts.steps_up - u64::from(need > start);
            let misses = settled.counts.reserve_misses - settled.start_misses;
            assert!(probes <= 2, "{name}: {settled:?}");
            assert!(misses <= 2 * probes, "{name}: {settled:?}");
            assert!(settled.steps_up_per_minute <= 2.0, "{name}: {settled:?}");
            let counts = settled.counts;
            assert_eq!(counts.oscillations, 0, "{name}");
            assert_eq!(counts.cost_misses, 0, "{name}");
            assert_eq!(counts.stretch_frames, 0, "{name}");
            assert_eq!(counts.compositor_misses, 0, "{name}");
        }
    }

    /// Most frames finish early, some right at the cost estimate (a p95).
    #[test]
    fn the_reserve_converges_on_each_displays_fixture() {
        check_convergence(&[0, 40, 120, 300, 0, 700, 60, 1_500]);
    }

    /// Every frame finishes equally early, right at its deadline: once m
    /// is below the need every frame misses, so the controller must step
    /// again with each frame scheduled with the m in force.
    #[test]
    fn the_reserve_converges_with_no_slack() {
        check_convergence(&[0]);
    }

    /// The exact frames of two saved canary runs on the panel (period
    /// 8,333,291 ns, m 1.5 ms when recorded), the two whose frames stepped
    /// m most often before the lead filter. Per frame: the targets since
    /// the one before (u8), then presented − V(k+1) and the present call's
    /// lead in µs (i16 LE each).
    const SAVED_PANEL_RUNS: [&[u8]; 2] = [
        include_bytes!("../tests/fixtures/reserve-panel-crosshair_120-r3.bin"),
        include_bytes!("../tests/fixtures/reserve-panel-replay_1x-r3.bin"),
    ];

    /// The saved runs fed as the render thread feeds them, open loop: each
    /// frame lands as recorded, its present call back the recorded lead
    /// plus the m it was scheduled with less 1.5 ms, two frames in flight,
    /// the depth read one frame late. Each run ends at most one step up
    /// above the panel's measured need (2.0 to 2.25 ms), and the two end at
    /// 2.5 ms or below on average. The second ends at 2.56 ms: 4.8 s before
    /// its end a frame recorded 1.83 ms before its refresh, under the
    /// panel's need, missed; replayed at m = 2.05 ms it is back 2.38 ms
    /// before, later than the clean frames, and m steps to 1.25 × 2.05 ms.
    /// An open-loop replay cannot land it at the larger m.
    #[test]
    fn saved_panel_runs_end_near_the_panels_need() {
        let period = 8_333_291;
        let recorded = nanos(LATCH_RESERVE);
        let mut sum = 0;
        for (run, frames) in SAVED_PANEL_RUNS.iter().enumerate() {
            let mut controller = ReserveController::new();
            controller.follow(PANEL, Duration::from_nanos(period), None);
            let mut depth = DisplayDepth::new();
            let mut in_flight = [recorded; 2];
            let mut target = BASE;
            for (k, frame) in frames.chunks_exact(5).enumerate() {
                let us_at =
                    |i: usize| i64::from(i16::from_le_bytes([frame[i], frame[i + 1]])) * 1_000;
                target += u64::from(frame[0]) * period;
                let m = in_flight[k % 2];
                let lead = us_at(3) + signed(m) - signed(recorded);
                let presented_ns = target.saturating_add_signed(us_at(1));
                let estimate = depth.estimate();
                if let Some(refreshes) = refreshes_after_target(presented_ns, target, period) {
                    depth.sample(refreshes);
                }
                let outcome = PresentedOutcome {
                    presented_ns,
                    exact: true,
                    target_ns: target,
                    deadline_ns: target - m,
                    present_returned_ns: target.saturating_add_signed(-lead),
                    period_ns: period,
                };
                controller.observe(&outcome, estimate);
                in_flight[k % 2] = nanos(controller.reserve_to_schedule().expect("a key"));
            }
            let (m, counts) = (m_ns(&controller), counts(&controller));
            println!("saved run {run}: m {} µs, {counts:?}", m / US);
            assert!(m <= 2_250 * US * 5 / 4, "run {run}: {counts:?}");
            sum += m;
        }
        assert!(sum / 2 <= 2_500 * US, "the mean: {} µs", sum / 2 / US);
    }

    /// presented − V(k+1) in µs and the present call's lead in µs of
    /// frames 1570-1581 of a saved canary run, `crosshair_1000` (the
    /// panel, 120 Hz, m 1.5 ms): on time, then the swaps wander as the
    /// system compositor's chain goes one deeper.
    const STRETCH_ENTRY: [(i64, u64); 12] = [
        (-136, 3_669),
        (-136, 3_628),
        (-136, 3_608),
        (-136, 3_746),
        (6_520, 3_668),
        (4_185, 3_798),
        (2_580, 3_659),
        (-136, 3_760),
        (4_309, 3_750),
        (1_963, 3_647),
        (-136, 3_759),
        (3_938, 3_681),
    ];

    /// Frames 1582-4676 of that run: 3,095 frames two refreshes late with
    /// the present call some 3.6 ms early; then 4677-4685, the way out
    /// (4677, two late, and 4678, one late, with their present calls late).
    const STRETCH_BODY: (i64, u64, u64) = (14_836, 3_700, 3_095);
    const STRETCH_EXIT: [(i64, u64); 9] = [
        (15_008, 0),
        (8_352, 702),
        (1_624, 3_768),
        (19, 3_712),
        (-1_659, 3_837),
        (19, 3_623),
        (19, 3_668),
        (-1_659, 3_805),
        (19, 3_744),
    ];

    /// A frame of the canary's run: link period 8.333291 ms, frame `k`,
    /// scheduled with `m`, landing `offset_us` after V(k+1), its present
    /// call back `lead_us` before it.
    fn canary_frame(k: u64, m: u64, offset_us: i64, lead_us: u64) -> PresentedOutcome {
        const LINK: u64 = 8_333_291;
        let target = BASE + k * LINK;
        PresentedOutcome {
            presented_ns: target.saturating_add_signed(offset_us * 1_000),
            exact: true,
            target_ns: target,
            deadline_ns: target - m,
            present_returned_ns: target.saturating_sub(lead_us * US),
            period_ns: LINK,
        }
    }

    /// The system compositor's buffer chain going one deeper (from saved
    /// frames): the wander on the way in is no miss, the 3,096
    /// frames two refreshes late with their present calls early are a
    /// depth stretch, and m, its miss memory and its steps stay as they
    /// were. Each of those frames would have been a reserve miss under the
    /// grid alone. A frame a refresh late after them, back as early as the
    /// clean frames before them, is the compositor's: the stretch did not
    /// age their leads out. Positive control: one frame a refresh late,
    /// alone, its present call later than any recent clean frame's, is a
    /// reserve miss and steps m up.
    #[test]
    fn a_depth_stretch_does_not_move_the_reserve() {
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(8_333_291), Some(us(2_300)));
        let mut k = 0;
        // Each frame is scheduled with the m in force: none is in flight.
        let mut feed = |controller: &mut ReserveController, offset_us, lead_us| {
            let m = m_ns(controller);
            let landing = controller.observe(&canary_frame(k, m, offset_us, lead_us), Some(0));
            k += 1;
            landing
        };
        // A reserve miss first, so the key has a miss memory to keep.
        feed(&mut controller, -136, 3_700);
        assert_eq!(feed(&mut controller, 8_197, 2_400), Landing::ReserveMiss);
        let entry = |c: &ReserveController| c.report().entries[0].expect("the panel's entry");
        let before = entry(&controller);
        assert_eq!(before.miss_level(), Some(us(2_300)));
        for _ in 0..200 {
            assert_eq!(feed(&mut controller, -136, 3_700), Landing::Clean);
        }
        for (offset, lead) in STRETCH_ENTRY {
            assert_eq!(
                feed(&mut controller, offset, lead),
                Landing::Clean,
                "wander"
            );
        }
        let (offset, lead, frames) = STRETCH_BODY;
        for _ in 0..frames {
            assert_eq!(feed(&mut controller, offset, lead), Landing::Stretch);
        }
        let way_out = feed(&mut controller, 8_197, 3_700);
        assert_eq!(way_out, Landing::CompositorMiss, "the clean leads count");
        let exit: Vec<_> = STRETCH_EXIT
            .iter()
            .map(|&(offset, lead)| feed(&mut controller, offset, lead))
            .collect();
        assert_eq!(
            &exit[..3],
            [Landing::CostMiss, Landing::CostMiss, Landing::Clean]
        );
        assert!(exit[3..].iter().all(|&landing| landing == Landing::Clean));
        let after = entry(&controller);
        assert_eq!(after.reserve(), before.reserve(), "m stayed");
        assert_eq!(after.miss_level(), before.miss_level(), "so did the memory");
        let counts = after.counts();
        assert_eq!(
            (
                counts.steps_up,
                counts.reserve_misses,
                counts.stretch_frames
            ),
            (1, 1, frames),
            "{counts:?}"
        );
        // The grid alone calls every stretch frame late.
        let body = canary_frame(0, 2_300 * US, offset, lead);
        assert_eq!(
            refreshes_after_target(body.presented_ns, body.target_ns, body.period_ns),
            Some(2)
        );

        // Positive control: one frame a refresh late, alone, its present
        // call later than any recent clean frame's.
        let m = m_ns(&controller);
        assert_eq!(
            controller.observe(&canary_frame(k, m, 8_197, m / US + 100), Some(0)),
            Landing::ReserveMiss
        );
        assert!(m_ns(&controller) > m);
    }

    /// The link's period is about 50 ns short of the display's swap cadence
    /// (in the saved run the swaps of on-time frames drift 46 ns a frame
    /// against V(k+1)), and the swaps wander by up to 0.8 T besides (the run's own
    /// offsets). Over twenty minutes the drift carries on-time frames past
    /// half a period, where the grid alone counts them a refresh late; the
    /// swap sequence counts no miss, and m descends to the floor. Positive
    /// control: a frame a refresh late in the twentieth minute, when the
    /// grid has the phase wrong, its present call later than the clean
    /// frames', is still one reserve miss.
    #[test]
    fn phase_wander_is_not_a_miss() {
        const DRIFT_NS: i64 = 46;
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(8_333_291), None);
        let frames: u64 = 20 * 60 * 120;
        let wander = [6_520, 4_185, 2_580, 0, 4_309, 1_963, 0, 3_938];
        let mut grid_late = 0;
        for k in 0..frames {
            let m = m_ns(&controller);
            let drift_us = (-136_000 + k as i64 * DRIFT_NS) / 1_000;
            let extra = match k % 1_000 {
                at @ 500..508 => wander[at as usize - 500],
                _ => 0,
            };
            let miss = k == frames - 600;
            let offset = drift_us + extra + if miss { 8_333 } else { 0 };
            let lead_us = m / US + if miss { 100 } else { 1_500 };
            let outcome = canary_frame(k, m, offset, lead_us);
            if refreshes_after_target(outcome.presented_ns, outcome.target_ns, outcome.period_ns)
                > Some(0)
            {
                grid_late += 1;
            }
            let landing = controller.observe(&outcome, Some(0));
            let expected = if miss {
                Landing::ReserveMiss
            } else {
                Landing::Clean
            };
            assert_eq!(landing, expected, "frame {k}, {offset} µs");
        }
        assert!(grid_late > frames / 5, "the grid alone: {grid_late} late");
        let counts = counts(&controller);
        assert_eq!(
            (
                counts.reserve_misses,
                counts.stretch_frames,
                counts.cost_misses
            ),
            (1, 0, 0)
        );
        assert!(
            m_ns(&controller) > nanos(UNMEASURED_RESERVE_FLOOR),
            "the miss stepped m"
        );
        assert_eq!(counts.steps_up, 1);
    }

    /// Frame `k` of a run whose targets start at `base`, landing `after`
    /// (ns, signed) after V(k+1), its present call back `lead` before it.
    fn landing(base: u64, period: u64, k: u64, m: u64, after: i64, lead: u64) -> PresentedOutcome {
        let target = base + k * period;
        PresentedOutcome {
            presented_ns: target.saturating_add_signed(after),
            exact: true,
            target_ns: target,
            deadline_ns: target - m,
            present_returned_ns: target - lead,
            period_ns: period,
        }
    }

    /// The window's depth read one too deep (its first frames missed), so
    /// the late frames start the phase. No frame lands a refresh before its
    /// on-time one, so a frame that does is on time: a second within eight
    /// refreshes moves the phase to it, and the late frames read late
    /// again. One alone moves nothing.
    #[test]
    fn frames_a_refresh_before_the_phase_move_it_there() {
        let mut controller = panel_from(2 * MS);
        let m = 2 * MS;
        let mut feed =
            |k, refreshes, lead| controller.observe(&frame(T120, k, m, lead, refreshes), Some(1));
        assert_eq!(
            feed(0, 1, m + MS),
            Landing::Clean,
            "the phase, a refresh late"
        );
        assert_eq!(feed(1, 0, m + MS), Landing::Clean, "on time, alone");
        for k in 2..12 {
            assert_eq!(
                feed(k, 1, m + 100 * US),
                Landing::Clean,
                "frame {k}: the phase stayed"
            );
        }
        assert_eq!(feed(12, 0, m + MS), Landing::Clean);
        assert_eq!(feed(13, 1, m + 100 * US), Landing::Clean);
        assert_eq!(
            feed(14, 0, m + MS),
            Landing::Clean,
            "the second within eight"
        );
        assert_eq!(feed(15, 1, m + 100 * US), Landing::ReserveMiss);
        assert_eq!(controller.reserve(), Some(us(2_500)));
    }

    /// A pause of more than half a second between frames forgets the
    /// phase: the grid and d learn it again. Here the window's depth reads
    /// one deeper after the pause; with the phase kept, the first frame
    /// would read a refresh late.
    #[test]
    fn a_pause_forgets_the_phase() {
        let run = |pause: u64| {
            let mut controller = panel_from(2 * MS);
            let m = 2 * MS;
            for k in 0..4 {
                controller.observe(&landing(BASE, T120, k, m, 20_000, m + MS), Some(0));
            }
            let after = BASE + 4 * T120 + pause;
            let landed = controller.observe(
                &landing(after, T120, 0, m, (T120 + 20 * US) as i64, m + 100 * US),
                Some(1),
            );
            (landed, controller.reserve())
        };
        assert_eq!(run(600 * MS), (Landing::Clean, Some(ms(2))));
        assert_eq!(
            run(400 * MS),
            (Landing::ReserveMiss, Some(us(2_500))),
            "the phase kept"
        );
    }

    /// A new period on a live key is a new grid and a new ceiling: m at
    /// the 120 Hz cap falls to 3/4 T at 165 Hz, and the phase is learned
    /// again, so a frame 5.6 ms after the new phase is late (at the
    /// ceiling, the compositor's), though it is close to the old one.
    #[test]
    fn a_period_change_moves_a_live_keys_ceiling_and_phase() {
        let mut controller = panel();
        let lead = |m: u64| m + MS;
        controller.observe(
            &landing(BASE, T120, 0, 4 * MS, 4_000_000, lead(4 * MS)),
            Some(0),
        );
        controller.observe(
            &landing(
                BASE,
                T120,
                1,
                4 * MS,
                (4 * MS + T120) as i64,
                4 * MS + 100 * US,
            ),
            Some(0),
        );
        assert_eq!(controller.reserve(), Some(RESERVE_CEILING_CAP));
        controller.observe(
            &landing(BASE, T120, 2, 4 * MS, 4_000_000, lead(4 * MS)),
            Some(0),
        );
        let base = BASE + 2 * T120 + T165;
        let m = m_ns(&controller);
        assert_eq!(
            controller.observe(&landing(base, T165, 0, m, -1_000_000, lead(m)), Some(0)),
            Landing::Clean
        );
        let ceiling = Duration::from_nanos(T165 * 3 / 4);
        assert_eq!(controller.reserve(), Some(ceiling));
        assert_eq!(
            controller.report().entries[0].map(|entry| entry.ceiling()),
            Some(ceiling)
        );
        let m = m_ns(&controller);
        assert_eq!(
            controller.observe(&landing(base, T165, 1, m, 4_600_000, m + 100 * US), Some(0)),
            Landing::CompositorMiss
        );
    }

    /// Eight clean frames in a row that land together away from the phase
    /// move it to them; seven do not. The probe lands a refresh after the
    /// old phase and 5.3 ms after the new one.
    #[test]
    fn eight_clean_frames_together_move_the_phase() {
        let run = |together: u64| {
            let mut controller = panel_from(2 * MS);
            let m = 2 * MS;
            controller.observe(&landing(BASE, T120, 0, m, 20_000, m + MS), Some(0));
            for k in 1..=together {
                let landed =
                    controller.observe(&landing(BASE, T120, k, m, 3_020_000, m + MS), Some(0));
                assert_eq!(landed, Landing::Clean);
            }
            let probe = landing(
                BASE,
                T120,
                together + 1,
                m,
                (T120 + 20 * US) as i64,
                m + 100 * US,
            );
            controller.observe(&probe, Some(0))
        };
        assert_eq!(run(7), Landing::ReserveMiss);
        assert_eq!(run(8), Landing::Clean);
    }

    /// The hub copies a report only when a reader would see a change: a
    /// clean frame moves the learning state and reads the same; a step
    /// does not.
    #[test]
    fn a_report_reads_the_same_until_a_reader_would_see_a_change() {
        let mut controller = panel_from(2 * MS);
        let before = controller.report();
        controller.observe(&frame(T120, 0, 2 * MS, 3 * MS, 0), Some(0));
        let clean = controller.report();
        assert_ne!(clean, before, "the clean count moved");
        assert!(clean.reads_the_same(&before));
        controller.observe(&frame(T120, 1, 2 * MS, 2 * MS + 100 * US, 1), Some(0));
        assert!(!controller.report().reads_the_same(&clean), "a step up");
        assert!(!ReserveReport::EMPTY.reads_the_same(&clean), "a new key");
    }

    /// A frame a refresh late whose present call was back as early as a
    /// recent clean frame's is the compositor's miss: it moves nothing, not
    /// m, not the miss memory, not the fast descent, and the clean count
    /// goes on through it. Later than every recent clean frame's, it is a
    /// reserve miss. With no clean frame to compare, only a lead of the
    /// ceiling or more is the compositor's.
    #[test]
    fn a_late_frame_back_as_early_as_a_clean_one_is_the_compositors() {
        let mut controller = panel_from(2 * MS);
        let m = 2 * MS;
        for k in 0..FAST - 1 {
            controller.observe(&frame(T120, k, m, 3 * MS, 0), Some(0));
        }
        let late = frame(T120, FAST - 1, m, 3 * MS, 1);
        assert_eq!(controller.observe(&late, Some(0)), Landing::CompositorMiss);
        let after = counts(&controller);
        assert_eq!(
            (
                after.compositor_misses,
                after.reserve_misses,
                after.steps_up
            ),
            (1, 0, 0)
        );
        let entry = controller.report().entries[0].expect("the panel's entry");
        assert_eq!(entry.miss_level(), None);
        clean_frames_from(&mut controller, FAST, 3 * MS);
        assert_eq!(controller.reserve(), Some(us(1_950)), "a fast step");
        let m = m_ns(&controller);
        let later = frame(T120, FAST + 1, m, 2_900 * US, 1);
        assert_eq!(controller.observe(&later, Some(0)), Landing::ReserveMiss);

        let mut fresh = panel_from(2 * MS);
        let cap = nanos(RESERVE_CEILING_CAP);
        let at_cap = frame(T120, 0, 2 * MS, cap, 1);
        assert_eq!(fresh.observe(&at_cap, Some(0)), Landing::CompositorMiss);
        let below = frame(T120, 1, 2 * MS, cap - US, 1);
        assert_eq!(fresh.observe(&below, Some(0)), Landing::ReserveMiss);
    }

    /// One clean frame `k` with m in force, back `lead` before V(k+1).
    fn clean_frames_from(controller: &mut ReserveController, k: u64, lead: u64) {
        let m = m_ns(controller);
        let landed = controller.observe(&frame(T120, k, m, lead, 0), Some(0));
        assert_eq!(landed, Landing::Clean);
    }

    /// The compositor test compares with the clean frames among the key's
    /// last 600 frames: an early clean frame stops counting once 600 more
    /// have been read.
    #[test]
    fn a_clean_frames_lead_counts_for_600_frames() {
        let run = |after: u64| {
            let mut controller = panel_from(2 * MS);
            let m = 2 * MS;
            controller.observe(&frame(T120, 0, m, 2_200 * US, 0), Some(0));
            for k in 1..=after {
                controller.observe(&frame(T120, k, m, 3 * MS, 0), Some(0));
            }
            controller.observe(&frame(T120, after + 1, m, 2_500 * US, 1), Some(0))
        };
        assert_eq!(run(400), Landing::CompositorMiss, "2.2 ms still counts");
        assert_eq!(run(600), Landing::ReserveMiss, "only 3 ms counts");
    }

    /// A display that needs 4.25 ms on a key whose m is 3.3 ms, every
    /// frame done right at its deadline, two in flight: each frame
    /// scheduled with the m in force misses and steps m again, up to the
    /// ceiling, where frames land.
    #[test]
    fn a_shortfall_bigger_than_a_step_climbs_at_once() {
        let mut controller = ReserveController::new();
        controller.follow(PANEL, Duration::from_nanos(T165), Some(us(3_300)));
        let need = 4_250 * US;
        let mut in_flight = [3_300 * US; 2];
        let landings: Vec<_> = (0..12)
            .map(|k| {
                let m = in_flight[k as usize % 2];
                let refreshes = 1 + u64::from(m < need);
                let landed = controller.observe(&frame(T165, k, m, m, refreshes), Some(1));
                in_flight[k as usize % 2] = m_ns(&controller);
                landed
            })
            .collect();
        assert_eq!(landings[..4], [Landing::ReserveMiss; 4]);
        assert_eq!(landings[4..], [Landing::Clean; 8]);
        assert_eq!(
            controller.reserve(),
            Some(Duration::from_nanos(T165 * 3 / 4))
        );
        assert_eq!(counts(&controller).steps_up, 2);
    }

    /// A frame a refresh late that was scheduled with the ceiling forgets
    /// the phase, and the next frame learns it again from the grid and d:
    /// here the window's frames land a refresh later than the phase from
    /// then on, and d reads it. One step below the ceiling, the phase stays
    /// and the frames keep missing.
    #[test]
    fn a_late_frame_scheduled_with_the_ceiling_forgets_the_phase() {
        let run = |m: u64| {
            let mut controller = panel_from(m);
            for k in 0..4 {
                controller.observe(&frame(T120, k, m, m + 100 * US, 0), Some(0));
            }
            let mut late = |k| controller.observe(&frame(T120, k, m, m + 50 * US, 1), Some(1));
            (late(4), late(5))
        };
        let cap = nanos(RESERVE_CEILING_CAP);
        assert_eq!(run(cap), (Landing::CompositorMiss, Landing::Clean));
        assert_eq!(run(4 * MS), (Landing::ReserveMiss, Landing::ReserveMiss));
    }

    /// Until a key's phase is learned the scheduler gets the ceiling, and
    /// the key's m once it is. A pause, which forgets the phase, does not
    /// bring the ceiling back; a new period and a follow, which restart the
    /// learning, do.
    #[test]
    fn the_scheduler_gets_the_ceiling_until_the_phase_is_learned() {
        let mut controller = ReserveController::new();
        assert_eq!(controller.reserve_to_schedule(), None);
        controller.follow(PANEL, Duration::from_nanos(T120), None);
        let cap = Some(RESERVE_CEILING_CAP);
        assert_eq!(controller.reserve_to_schedule(), cap);
        let landed = frame(T120, 0, 4 * MS, 5 * MS, 0);
        assert_eq!(controller.observe(&landed, None), Landing::Off);
        assert_eq!(controller.reserve_to_schedule(), cap, "no depth yet");
        controller.observe(&frame(T120, 1, 4 * MS, 5 * MS, 0), Some(0));
        assert_eq!(controller.reserve_to_schedule(), Some(ms(4)));
        controller.observe(&frame(T120, 200, 4 * MS, 5 * MS, 1), Some(0));
        assert_eq!(controller.reserve_to_schedule(), controller.reserve());
        controller.observe(&frame(T165, 400, 4 * MS, 5 * MS, 1), Some(0));
        let ceiling_165 = Some(Duration::from_nanos(T165 * 3 / 4));
        assert_eq!(controller.reserve_to_schedule(), ceiling_165, "new T");
        controller.follow(PANEL, Duration::from_nanos(T120), None);
        assert_eq!(controller.reserve_to_schedule(), cap, "learning restarted");
    }

    /// The floor reads the latch-started p99 plus 0.25 ms once 100 frame
    /// starts are in; the tick-started figure counts only for a chain that
    /// overflows its slot, and then the larger one wins.
    #[test]
    fn the_floor_is_the_frame_start_p99_plus_a_guard() {
        let mut latch = LatenessHistogram::EMPTY;
        let mut tick = LatenessHistogram::EMPTY;
        assert_eq!(
            reserve_floor(&latch, &tick, false),
            UNMEASURED_RESERVE_FLOOR
        );
        for _ in 0..MIN_FLOOR_SAMPLES - 1 {
            latch.record(us(80));
            tick.record(us(600));
        }
        assert_eq!(
            reserve_floor(&latch, &tick, true),
            UNMEASURED_RESERVE_FLOOR,
            "99 samples are not a measurement"
        );
        latch.record(us(80));
        tick.record(us(600));
        // The p99 is its bucket's edge, capped by the largest sample.
        assert_eq!(reserve_floor(&latch, &tick, false), us(80 + 250));
        assert_eq!(reserve_floor(&latch, &tick, true), us(600 + 250));
        // A measured latch figure with an unmeasured tick one.
        assert_eq!(
            reserve_floor(&latch, &LatenessHistogram::EMPTY, true),
            us(80 + 250)
        );
    }
}
