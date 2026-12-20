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
//! - **A young lead window** (F-244): on a paced key, a reserve miss read
//!   before the lead window has held [`LEAD_WINDOW_FRAMES`] frames (since
//!   the key started, or since its window last started over) steps m up as
//!   any reserve miss does, but is not remembered and does not end the
//!   fast descent. Its judge had too few clean leads to tell it from a
//!   compositor miss: in the F-165 window, 9 misses in the first 0.2 to
//!   3.4 s of four launches each floored E for ten minutes, 0.5 to 1.1 ms
//!   above where the key converged. A miss that recurs after the window
//!   fills is remembered then.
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
//! One reserve per [`ReserveKey`] (display, frame latency, and on the
//! end-lead keys the presentation path), in a fixed array of
//! [`RESERVE_KEYS`]. A key a window comes back to keeps the m it
//! learned there; [`ReserveController::follow`] restarts that key's
//! learning (its clean count, its recent steps up, its phase and its
//! recent leads).
//!
//! The controller reads no clock, allocates nothing and takes no lock. An
//! outcome costs a handful of compares, two integer divisions (three for
//! a late frame), one entry write and, on a clean frame, a compare with
//! its lead block's largest kept lead (when lower, a sorted insert into at
//! most [`JUDGE_RANK_MAX`] slots); a late frame one refresh late also
//! gathers the window's kept leads (at most 40) and selects the judge
//! rank's; a step costs a few more.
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
//! depth to [`ReserveController::observe`]. When the floor moves
//! ([`ReserveController::floor_moved`]) the key forgets its phase, and the
//! leads of its lead window go, since they were read at the old depth
//! (F-303); the window keeps its age. Until [`THIN_LEADS_PER_RANK`] times
//! the judge rank clean leads have joined it again, a reserve miss steps
//! m up but, as in a young window, is not remembered and does not end the
//! fast descent: against so few leads a compositor miss reads as m's too
//! often (with none, every late frame with its call in time does). When
//! the floor goes below the lowest the pacer's path had read
//! ([`ReserveController::floor_lowered`], F-805), the judge's reference
//! before the move caps the window's own until the window is no longer
//! thin, a proven miss or another floor move: a lowering the path did not
//! make (the DELL's shallow landing) leaves its frames landing a refresh
//! late with the leads that were clean before it, and against an empty
//! window each read as m's, stepped m up, and joined no floor-rise run.
//! Three more things come from the pacer's floor (F-303):
//! - **A proven miss** ([`ReserveController::proven_miss`]). Three frames a
//!   refresh late in a row, each read as the compositor's, would raise the
//!   pacer's floor; when they were called below the ceiling, the pacer
//!   first calls one frame at the ceiling, which this controller does not
//!   read. Landing at the floor, and a judged frame after it landing late
//!   again, it proves the lead too low: m (or E) steps up as for a reserve
//!   miss, remembered and ending the fast descent however young or thin the
//!   lead window, and the window's leads go. On the DELL the clean frames
//!   at the same m came back as early as those misses, so the judge never
//!   read one as m's.
//! - **A held descent** ([`ReserveController::hold_descent`]): while the
//!   pacer's floor stands above the lowest it has read and no probe has
//!   run there, clean frames move nothing and count nothing.
//! - **A late call's lead.** A clean frame on a call-lead key whose call
//!   came back more than [`PACED_CALL_SLACK`] after its instant landed by
//!   luck: its lead joins no window, or a miss with an on-time call could
//!   never read as m's while it stayed there.
//!
//! # The end-lead keys (ADR-050, 2026-11-21)
//!
//! The present call returns before the GPU is done, so a call lead m that
//! is fixed serves one GPU cost (F-165). The pacer's default plan
//! ([`crate::PacePlan::GpuEnd`]) takes the lead of each frame's call from
//! the GPU time it predicts for it ([`crate::GpuTimes`]): m' = E + g_hat,
//! held within the paced bounds above, so the frame's predicted GPU end
//! lands E before its target. Its keys ([`ReserveController::follow_end_lead`])
//! learn E, the margin past the predicted GPU time, and differ from the
//! call-lead paced keys in these things; the rest (the phase, the lead
//! window, the miss memory, the step down and its cadences, the cost miss
//! and the stretch) is the same, in E:
//! - **The key** also names the presentation path ([`PacePath`]): full
//!   screen and windowed are other surfaces, and the offline proof found a
//!   work path whose submits sit about 100 us later against the call needs
//!   another E.
//! - **The start.** E is anchored when the first frame is planned with a
//!   prediction: E = [`PACED_RESERVE_START`] less the median of the newest
//!   eight G-times ([`crate::GpuPrediction::recent_median_ns`]), so that
//!   frame's lead is the call-lead keys' start or more (g_hat is at least
//!   that median), and two slow frames among the first G-times do not set E
//!   deep. A frame planned with no prediction (fewer than
//!   [`crate::GPU_KNOWN_MIN`] G-times known), after idle, or before the
//!   phase is learned (at the ceiling) is cold: it is planned at that start
//!   (at the ceiling) and moves nothing. A frame after idle whose G-time is
//!   predicted is planned no shorter than its warm lead E + g_hat: after a
//!   rest the GPU takes longer, not shorter (F-508). E is kept per key, as
//!   m is.
//! - **The bounds** are on the call: m' within [[`PACED_RESERVE_MIN`],
//!   3/4 T]. A frame whose m' was held at a bound is not E's to judge when
//!   on time: no clean count. Late, a frame held at the ceiling (called
//!   later than E asked) moves nothing either: no step up, no miss
//!   remembered, and its miss does not end the fast descent. A frame held
//!   at the minimum was called earlier than E asked, so its reserve miss is
//!   E's, as an unheld frame's is: E steps up and the miss is remembered.
//!   That is known from the plan ([`Scheduled::held_at_minimum`]), not the
//!   call lead: a frame planned on another key and read on this one (in
//!   flight across a path or plan change) is held and moves nothing,
//!   whatever its lead.
//!   A frame whose G-time was not known at its reading moves nothing: on
//!   time it is held, late it is the GPU's (below), so E never steps down
//!   on frames whose GPU end it cannot see. Skipping held frames alone does
//!   not stop E winding below the call minimum: the frames whose g_hat is
//!   high enough still count, so E kept stepping down while more and more
//!   frames were held (the F-165 window's LG run reached −373 µs with 47 %
//!   of frames held at the minimum). So E never steps down below
//!   [`PACED_RESERVE_MIN`] less the median of the newest eight G-times at
//!   the latest plan ([`crate::GpuPrediction::recent_median_ns`]): a step
//!   down never plans the median frame under the minimum. That floor is
//!   read when a step is due, and steps fall in G-time bursts (the frames
//!   that count are the ones with a high g_hat), so E can still sit below
//!   the minimum once the G-time falls back, and a step never raises it. A
//!   reserve miss of a frame then held at the minimum steps E up, but such
//!   a frame's GPU end lead is no lower than E would have given it, so the
//!   judge reads most of those misses as the compositor's and E can stay
//!   there. E itself stays within [−T, 3/4 T].
//! - **The step up** is [`PACED_MARGIN_STEP_UP`], added: 1.25 m has no
//!   meaning for a negative E (the panel's was about −0.7 ms in the proof).
//! - **The judge** compares GPU end leads, target − (submit + G-time): a
//!   frame a refresh late whose GPU ended as early as a recent clean frame's
//!   is the compositor's. A call that moves per frame makes the present-call
//!   lead the wrong test: it would read a GPU-tail miss as the compositor's
//!   and a frame planned later as E's. The recent clean frame compared with
//!   is the window's least by default, or its k-th least at judge rank k
//!   ([`ReserveController::set_judge_rank`], F-281): on a display whose
//!   misses rise slowly with the lead, the least is one of a few deep
//!   clean frames, and the misses beside it read as the compositor's while
//!   E winds down to them. The pacer sets k from the display's kind and
//!   rate ([`crate::PaceDisplay::judge_rank`]): 1 up to 120 Hz adaptive or
//!   75 Hz fixed, 6 above.
//! - **The GPU miss** ([`Landing::GpuMiss`]): a frame a refresh late whose
//!   G-time ran more than [`GPU_MISS_EXCESS`] past its prediction, or whose
//!   G-time was not known when it was read (the GPU was then still on it a
//!   present after its own), is a GPU event, which the prediction follows:
//!   it is counted and moves nothing, as a cost miss is (nor does it forget
//!   the phase when the frame was called at the ceiling).
//!
//! The call-lead keys stay for the other plans: [`crate::PacePlan::Call`]
//! (today's form, and the measurement arms' fixed m) and
//! [`crate::PacePlan::OneSided`] (the fallback, m' = m + max(0, g_hat − g_ref)).
//!
//! The latch path's start ([`RESERVE_START`]), ceiling
//! ([`RESERVE_CEILING_CAP`]) and fixtures were learned under Immediate,
//! which the owner's decision voids. They stay only for the old core's
//! render thread (`crates/kui`), until that core is removed.

use std::time::Duration;

use crate::gpu_time::GpuPrediction;
use crate::latch::LATCH_RESERVE;
use crate::lateness::LatenessHistogram;
use crate::presented_join::refreshes_after_target;

/// Keys one controller keeps. A new key past them replaces the oldest.
///
/// Eight: three displays, each windowed and in full screen, with room to
/// spare (ADR-050 puts the presentation path in the key).
pub const RESERVE_KEYS: usize = 8;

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
/// smallest leads of its clean frames (the present-call lead, or on an
/// end-lead key the GPU end lead); the compositor-miss test's reference is
/// the least of them, or on an end-lead key the judge rank's
/// ([`ReserveController::set_judge_rank`]). A lead counts for the next 480
/// to 599 such frames.
pub const LEAD_WINDOW_FRAMES: u32 = 600;

/// Clean leads per judge rank a lead window needs after a clear to judge
/// a miss it remembers.
///
/// After its leads are cleared (a floor move or a proven miss, F-303), a
/// window is thin until this many have joined it again: a reserve miss read
/// while it is thin is not remembered (see the module docs). With fewer,
/// the judge's reference is the least of a handful of leads, and a
/// compositor miss whose lead is drawn like the clean ones reads as m's or
/// E's about rank/(n + 1) of the time.
pub const THIN_LEADS_PER_RANK: u32 = 5;

/// The lead window as blocks of frames: the reference covers the current
/// block and the four before it.
const LEAD_BLOCKS: usize = 5;
const LEAD_BLOCK_FRAMES: u32 = LEAD_WINDOW_FRAMES / LEAD_BLOCKS as u32;

/// The largest judge rank ([`ReserveController::set_judge_rank`]): each
/// lead block keeps this many of its least clean leads at most.
pub const JUDGE_RANK_MAX: u8 = 8;
const RANK_SLOTS: usize = JUDGE_RANK_MAX as usize;
/// A lead window with no clean lead.
const NO_LEADS: [[i64; RANK_SLOTS]; LEAD_BLOCKS] = [[i64::MAX; RANK_SLOTS]; LEAD_BLOCKS];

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

/// An end-lead key's step up of E, added.
///
/// About the width of the edge the offline proof found between landing and
/// missing (one 100 us bin of the GPU end lead on the panel and the DELL;
/// f165-proof.md section 1), and under the prediction's p99 error (94 to
/// 172 us). Today's call-lead step, max(m + 0.25 ms, 1.25 m), is 275 us at
/// the DELL's m and has no meaning for a negative E.
pub const PACED_MARGIN_STEP_UP: Duration = Duration::from_micros(100);

/// How far past its prediction a frame's G-time may run and its miss still
/// be E's. Later, the miss is the GPU's ([`Landing::GpuMiss`]).
///
/// About twice the prediction's p99.9 error on the frames of PACE-4's
/// `runs-arms` window runs on every display (248, 141 and 188 us on the
/// panel, the DELL and the LG; section 2 of the F-165 proof), and under
/// the 9 ms frames of the GPU event in its `runs-plan3` full-screen run on
/// the panel.
pub const GPU_MISS_EXCESS: Duration = Duration::from_micros(500);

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

/// What a reserve is kept for: the display a window is on, its surface's
/// frame latency and the path its frames take there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ReserveKey {
    /// The display's system id (`CGDirectDisplayID`); 0 when unknown.
    pub display: u32,
    /// The surface's desired maximum frame latency; 0 when unknown.
    pub frame_latency: u32,
    /// The presentation and work path (the latch path's keys: the
    /// default).
    pub path: PacePath,
}

/// The path a window's frames take to the glass, past the display: an
/// end-lead key's E is kept per path (ADR-050).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PacePath {
    /// The window is in full screen (its own space), not on the desktop.
    pub full_screen: bool,
    /// The host's work path: 0 for the frame thread at user-interactive
    /// QoS, the only one today; another path (a work interval, F-95) takes
    /// another id.
    pub work: u8,
}

impl PacePath {
    /// A window on the desktop, on the frame thread's own work path: the
    /// latch path's and the call-lead keys' path.
    pub const WINDOWED: Self = Self {
        full_screen: false,
        work: 0,
    };
}

/// A frame as the pacer planned it and measured its GPU end, for an
/// end-lead key's judge (ADR-050). A call-lead key ignores it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuEndOutcome {
    /// The margin E it was planned with (0 when it was planned with none).
    pub margin_ns: i64,
    /// Its call lead was held at a bound, or it was planned cold or with no
    /// E, or on another key: it moves nothing, unless `held_at_minimum` and
    /// it is a reserve miss (see the module docs).
    pub held: bool,
    /// Its lead, E + g_hat on this key, was raised to the call minimum
    /// ([`Scheduled::held_at_minimum`]); `held` is then `true`. A frame
    /// planned on another key never is, whatever its call lead.
    pub held_at_minimum: bool,
    /// The G-time it was planned with, ns (0 for none).
    pub predicted_ns: u64,
    /// Its measured GPU end (its submit's return plus its G-time, on the
    /// stamp clock) and G-time, ns; `None` when they were not known at its
    /// reading.
    pub measured: Option<(u64, u64)>,
}

/// A frame's plan from [`ReserveController::schedule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scheduled {
    /// The call lead m': the present call goes at target − m'.
    pub lead_ns: i64,
    /// The margin E an end-lead key planned the lead with; `None` on a
    /// call-lead key, and on an end-lead key before E is anchored.
    pub margin_ns: Option<i64>,
    /// An end-lead key's lead was held at a bound, or the frame was planned
    /// cold: it moves nothing, unless it was held at the call minimum and
    /// misses (see the module docs). Always `false` on a call-lead key.
    pub held: bool,
    /// An end-lead key's E + g_hat fell under the call minimum and was
    /// raised to it (`held` is then `true`): a reserve miss of the frame is
    /// E's. Always `false` on a cold plan and on a call-lead key.
    pub held_at_minimum: bool,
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
    /// An end-lead key's frame: its plan and its GPU end; `None` on the
    /// other keys.
    pub gpu_end: Option<GpuEndOutcome>,
}

/// How [`ReserveController::observe`] read one outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Landing {
    /// The loop is off for it: not exact, no display depth, no key yet, or
    /// a stamp missing.
    #[default]
    Off,
    /// It landed on the refresh it aimed at, or earlier.
    Clean,
    /// It missed by one refresh with its present call back by V(k+1) − m,
    /// later than every recent clean frame's (on an end-lead key: its GPU
    /// end lead below the recent clean frames' k-th least, k the judge
    /// rank) and less than the ceiling before V(k+1): m steps.
    ReserveMiss,
    /// It missed with its present call back after V(k+1) − m.
    CostMiss,
    /// It missed by two or more refreshes (a depth stretch).
    Stretch,
    /// It missed by one refresh with its present call back no later than a
    /// recent clean frame's, or the ceiling before V(k+1) (on an end-lead
    /// key: its GPU end lead at or above the recent clean frames' k-th
    /// least, k the judge rank, [`ReserveController::set_judge_rank`]).
    CompositorMiss,
    /// On an end-lead key, it missed by one refresh with its G-time more
    /// than [`GPU_MISS_EXCESS`] past its prediction, or not known at its
    /// reading.
    GpuMiss,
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
    /// Paced keys: reserve misses read while the lead window was young and
    /// not answered already by an earlier step up; each stepped up (unless
    /// at the ceiling) but was not remembered (see the module docs).
    pub young_misses: u64,
    /// Cost misses.
    pub cost_misses: u64,
    /// Frames read while m was at the ceiling. Counted only in this crate's
    /// tests: nothing else reads it, so the frame path does not pay for it.
    #[cfg(test)]
    pub frames_at_ceiling: u64,
    /// Steps up that came within a minute of [`OSCILLATION_STEPS_UP`]
    /// earlier ones (the stop rule's count).
    pub oscillations: u64,
    /// Frames two or more refreshes late (depth stretches).
    pub stretch_frames: u64,
    /// Frames a refresh late that the display, not m, missed.
    pub compositor_misses: u64,
    /// End-lead keys: frames a refresh late that the GPU, not E, missed.
    pub gpu_misses: u64,
    /// End-lead keys: frames read whose call lead was held at a bound or the
    /// ceiling, planned cold or on another key, or whose G-time was not
    /// known at the reading. None moves E but a reserve miss held at the
    /// call minimum. Counted only in this crate's tests, as
    /// `frames_at_ceiling` is.
    #[cfg(test)]
    pub frames_held: u64,
    /// Paced keys: reserve misses the pacer proved with a frame called at
    /// the ceiling ([`ReserveController::proven_miss`], F-303), each also
    /// counted in `reserve_misses`.
    pub proven_misses: u64,
    /// Paced keys: reserve misses read on a mature window with fewer than
    /// [`THIN_LEADS_PER_RANK`] times the judge rank clean leads since its
    /// leads were cleared, and not answered already; each stepped up but
    /// was not remembered (F-303).
    pub thin_misses: u64,
}

/// One key's reserve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReserveEntry {
    key: ReserveKey,
    /// A paced key's (signed m, its own bounds and cost-miss test; see
    /// the module docs), or the latch path's.
    paced: bool,
    /// An end-lead key's (a paced key whose `reserve_ns` is E; see the
    /// module docs).
    end_lead: bool,
    /// An end-lead key's E was set from a first prediction.
    anchored: bool,
    /// A paced key's least m ([`PACED_RESERVE_MIN`]).
    min_ns: i64,
    /// m, or an end-lead key's E.
    reserve_ns: i64,
    ceiling_ns: i64,
    fixture_ns: u64,
    period_ns: u64,
    clean_run: u32,
    /// Whether the key has had a reserve miss of its own (one that is m's
    /// or E's to answer, not a young window's, nor one answered already,
    /// nor a frame's held at the ceiling, planned cold or planned on
    /// another key): its fast descent is over.
    missed: bool,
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
    /// The `judge_rank` smallest leads (present-call, or on an end-lead key
    /// GPU end) of the clean frames in each block of frames read, least
    /// first (`i64::MAX` for none), the current block first; and the frames
    /// the current block holds.
    leads: [[i64; RANK_SLOTS]; LEAD_BLOCKS],
    lead_frames: u32,
    /// Which least clean lead of the window the judge compares a late
    /// frame with ([`ReserveController::set_judge_rank`]): 1, the least, on
    /// every key but an end-lead key the controller set otherwise.
    judge_rank: u8,
    /// Frames the lead window has read since it last started, up to
    /// [`LEAD_WINDOW_FRAMES`]: fewer, and it is young (see the module docs).
    window_frames: u32,
    /// Clean leads the window took since its leads were last cleared or it
    /// last started: fewer than [`THIN_LEADS_PER_RANK`] times the judge
    /// rank, and it is thin (see the module docs).
    clean_leads: u32,
    /// An end-lead key's median of the newest eight G-times at its latest
    /// warm plan: E does not step down below the call minimum less this
    /// (see the module docs). `None` before one.
    recent_gpu_ns: Option<i64>,
    /// The judge's reference when the pacer lowered its floor below its
    /// path's lowest ([`ReserveController::floor_lowered`], F-805): while
    /// the window is thin it caps the reference its own leads give. `None`
    /// once its leads are cleared again or it starts over.
    lowered_lead: Option<i64>,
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

    /// A new end-lead key's entry: E is anchored by the first frame planned
    /// with a prediction ([`ReserveController::schedule`]).
    fn end_lead(key: ReserveKey, period_ns: u64) -> Self {
        let mut entry = Self::paced(key, period_ns);
        entry.end_lead = true;
        entry
    }

    fn blank(key: ReserveKey, period_ns: u64, fixture_ns: u64, paced: bool) -> Self {
        Self {
            key,
            paced,
            end_lead: false,
            anchored: false,
            min_ns: signed_nanos(PACED_RESERVE_MIN),
            reserve_ns: 0,
            ceiling_ns: ceiling_ns(period_ns, fixture_ns, paced),
            fixture_ns,
            period_ns,
            clean_run: 0,
            missed: false,
            miss_ns: None,
            miss_at_ns: 0,
            recent_steps_up: [0; OSCILLATION_STEPS_UP],
            phase_ns: None,
            moved_ns: 0,
            moved_run: 0,
            last_presented_ns: 0,
            early_ns: 0,
            learned: false,
            leads: NO_LEADS,
            lead_frames: 0,
            judge_rank: 1,
            window_frames: 0,
            clean_leads: 0,
            recent_gpu_ns: None,
            lowered_lead: None,
            counts: ReserveCounts::default(),
        }
    }

    /// The lowest m: the frame-start floor on the latch path, the key's
    /// minimum on a paced key (see the module docs); an end-lead key's
    /// lowest E, −T.
    fn lower_bound(&self, floor_ns: u64) -> i64 {
        if self.end_lead {
            -signed(self.period_ns)
        } else if self.paced {
            self.min_ns
        } else {
            signed(floor_ns)
        }
    }

    /// A call lead within the paced bounds [min, ceiling] (the ceiling wins
    /// over a minimum above it), and whether a bound held it.
    fn within_call_bounds(&self, want: i64) -> (i64, bool) {
        let lead = want
            .max(self.min_ns.min(self.ceiling_ns))
            .min(self.ceiling_ns);
        (lead, lead != want)
    }

    /// This entry's plan for a frame ([`ReserveController::schedule`]),
    /// with no write, and the recent median a warm end-lead plan keeps
    /// (and anchors E from, when E is not anchored yet); `None` for any
    /// other plan.
    #[inline]
    fn scheduled(
        &self,
        gpu: Option<GpuPrediction>,
        cold: bool,
        fixed: Option<i64>,
    ) -> (Scheduled, Option<u64>) {
        if !self.end_lead {
            let lead_ns = match fixed {
                Some(m) => m,
                None if self.learned => self.reserve_ns,
                None => self.ceiling_ns,
            };
            let scheduled = Scheduled {
                lead_ns,
                margin_ns: None,
                held: false,
                held_at_minimum: false,
            };
            return (scheduled, None);
        }
        let predicted = gpu.filter(|_| self.learned);
        let Some(warm) = predicted.filter(|_| !cold) else {
            let start = if self.learned {
                self.within_call_bounds(signed_nanos(PACED_RESERVE_START)).0
            } else {
                self.ceiling_ns
            };
            // A frame after idle takes more GPU than a warm one, not less
            // (rule 5's reason for the cold start): with its G-time
            // predicted, it is led no shorter than a warm frame would be
            // (F-508 council C-2). Still held: it moves nothing.
            let lead_ns = match predicted {
                Some(prediction) => start.max(self.warm_scheduled(prediction, fixed).lead_ns),
                None => start,
            };
            let scheduled = Scheduled {
                lead_ns,
                margin_ns: fixed.or(self.anchored.then_some(self.reserve_ns)),
                held: true,
                held_at_minimum: false,
            };
            return (scheduled, None);
        };
        (
            self.warm_scheduled(warm, fixed),
            Some(warm.recent_median_ns),
        )
    }

    /// The warm end-lead plan for a frame whose G-time is predicted as
    /// `prediction`: E + g_hat within the call bounds, E being `fixed` or
    /// the key's own (anchored from the prediction's recent median when
    /// it is not yet).
    #[inline]
    fn warm_scheduled(&self, prediction: GpuPrediction, fixed: Option<i64>) -> Scheduled {
        let GpuPrediction {
            predicted_ns: g,
            recent_median_ns,
        } = prediction;
        let reserve_ns = if self.anchored {
            self.reserve_ns
        } else {
            self.anchor_of(recent_median_ns)
        };
        let margin = fixed.unwrap_or(reserve_ns);
        let want = margin.saturating_add(signed(g));
        let (lead_ns, held) = self.within_call_bounds(want);
        Scheduled {
            lead_ns,
            margin_ns: Some(margin),
            held,
            held_at_minimum: lead_ns > want,
        }
    }

    /// The E a key's first warm plan anchors: [`PACED_RESERVE_START`] less
    /// the prediction's recent median, within the bounds.
    fn anchor_of(&self, recent_median_ns: u64) -> i64 {
        self.bounded(
            signed_nanos(PACED_RESERVE_START).saturating_sub(signed(recent_median_ns)),
            0,
        )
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
            if grid == 0 && (!self.paced || phase_on_grid(phase, signed(self.period_ns))) {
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
                self.forget_leads();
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
    /// the floor, never to a remembered miss's reserve, and on an end-lead
    /// key never below the call minimum less the recent G-time median.
    /// While the descent is `held` it moves nothing and does not count.
    fn clean(&mut self, floor_ns: u64, presented_ns: u64, held: bool) {
        self.expire_miss(presented_ns);
        if held {
            return;
        }
        self.clean_run += 1;
        let run = if self.missed {
            CLEAN_FRAMES_PER_STEP_DOWN
        } else {
            FAST_CLEAN_FRAMES_PER_STEP_DOWN
        };
        if self.clean_run < run {
            return;
        }
        self.clean_run = 0;
        let step = signed_nanos(RESERVE_STEP_DOWN);
        let above_miss = self
            .miss_ns
            .map_or(i64::MIN, |miss| miss.saturating_add(step));
        let unwound = match self.recent_gpu_ns {
            Some(gpu) if self.end_lead => self.min_ns.saturating_sub(gpu),
            _ => i64::MIN,
        };
        let lowest = self
            .lower_bound(floor_ns)
            .max(above_miss)
            .max(unwound)
            .min(self.ceiling_ns);
        let down = self.reserve_ns.saturating_sub(step).max(lowest);
        if down < self.reserve_ns {
            self.reserve_ns = down;
            self.counts.steps_down += 1;
        }
    }

    /// Forget the remembered miss once [`MISS_MEMORY`] has passed by
    /// `presented_ns`.
    const fn expire_miss(&mut self, presented_ns: u64) {
        if self.miss_ns.is_some()
            && presented_ns.saturating_sub(self.miss_at_ns) >= nanos(MISS_MEMORY)
        {
            self.miss_ns = None;
        }
    }

    /// A reserve miss of a frame scheduled with `frame_reserve_ns`, shown
    /// at `presented_ns`: m steps up at once, unless the frame was
    /// scheduled before the m in force (its miss was answered already) or
    /// m is at the ceiling, and the reserve that missed is remembered. On a
    /// paced key whose lead window is young, nothing is remembered and the
    /// fast descent goes on (see the module docs), unless the miss is
    /// `proven` ([`ReserveController::proven_miss`]).
    fn reserve_miss(&mut self, frame_reserve_ns: i64, presented_ns: u64, proven: bool) {
        self.counts.reserve_misses += 1;
        self.clean_run = 0;
        // Planned before an earlier miss stepped up: answered already. It
        // neither counts as young nor ends the fast descent, even when it
        // is read after the lead window's 600th frame.
        if frame_reserve_ns.saturating_add(SAME_RESERVE_NS) < self.reserve_ns {
            return;
        }
        let young_window = self.window_frames < LEAD_WINDOW_FRAMES;
        let thin = self.clean_leads < THIN_LEADS_PER_RANK * u32::from(self.judge_rank);
        let young = !proven && self.paced && (young_window || thin);
        if young && young_window {
            self.counts.young_misses += 1;
        } else if young {
            self.counts.thin_misses += 1;
        } else {
            self.missed = true;
        }
        let m = self.reserve_ns;
        if !young {
            self.miss_ns = Some(frame_reserve_ns.max(m));
            self.miss_at_ns = presented_ns;
        }
        // An end-lead key's E steps by a fixed amount; m by at least
        // 0.25 ms, and a quarter of a positive m.
        let step = if self.end_lead {
            signed_nanos(PACED_MARGIN_STEP_UP)
        } else {
            signed_nanos(RESERVE_STEP_UP).max(m / 4)
        };
        let up = m.saturating_add(step).min(self.ceiling_ns);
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

    /// One late frame read with `lateness` refreshes (1 or more); `lead`
    /// is its present-call lead, or on an end-lead key its GPU end lead
    /// (`None` when its GPU end is not known).
    fn late(&mut self, outcome: &PresentedOutcome, lateness: i64, lead: Option<i64>) -> Landing {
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
        let at_ceiling = frame_reserve_ns.saturating_add(SAME_RESERVE_NS) >= self.ceiling_ns;
        if self.end_lead {
            // A GPU event holds frames at the ceiling: their misses say
            // nothing of the phase.
            let landing = self.late_end_lead(outcome, lead);
            if at_ceiling && landing != Landing::GpuMiss {
                self.forget_phase();
            }
            return landing;
        }
        if at_ceiling {
            self.forget_phase();
        }
        if lead.is_none_or(|lead| lead >= self.recent_clean_lead().min(self.ceiling_ns)) {
            self.counts.compositor_misses += 1;
            return Landing::CompositorMiss;
        }
        self.reserve_miss(frame_reserve_ns, outcome.presented_ns, false);
        Landing::ReserveMiss
    }

    /// An end-lead key's frame one refresh late, its call in time: the
    /// GPU's, the compositor's, or E's (see the module docs). `lead` is its
    /// GPU end lead, `None` when its G-time was not known at its reading.
    fn late_end_lead(&mut self, outcome: &PresentedOutcome, lead: Option<i64>) -> Landing {
        let gpu = outcome.gpu_end.unwrap_or_default();
        let overran = gpu
            .measured
            .is_none_or(|(_, g)| g > gpu.predicted_ns.saturating_add(nanos(GPU_MISS_EXCESS)));
        let Some(lead) = lead.filter(|_| !overran) else {
            self.counts.gpu_misses += 1;
            return Landing::GpuMiss;
        };
        if lead >= self.recent_clean_lead().min(self.ceiling_ns) {
            self.counts.compositor_misses += 1;
            return Landing::CompositorMiss;
        }
        // Held at the minimum, the frame was called earlier than E asked
        // and still missed: E's miss, and E is too low. Held at the ceiling,
        // planned cold or planned on another key, its lead was not E's:
        // counted, E stays.
        if gpu.held && !gpu.held_at_minimum {
            self.counts.reserve_misses += 1;
            self.clean_run = 0;
            return Landing::ReserveMiss;
        }
        self.reserve_miss(gpu.margin_ns, outcome.presented_ns, false);
        Landing::ReserveMiss
    }

    /// One frame read: a clean one's lead (its present-call lead, or on an
    /// end-lead key its GPU end lead) joins the current block if it is
    /// among the block's `judge_rank` least; a full block starts the next
    /// and drops the oldest.
    fn note_lead(&mut self, clean_lead: Option<i64>) {
        if let Some(lead) = clean_lead {
            self.clean_leads = self.clean_leads.saturating_add(1);
            let least = &mut self.leads[0][..usize::from(self.judge_rank)];
            let worst = least.len() - 1;
            if lead < least[worst] {
                let at = least.partition_point(|&kept| kept <= lead);
                least.copy_within(at..worst, at + 1);
                least[at] = lead;
            }
        }
        self.window_frames = (self.window_frames + 1).min(LEAD_WINDOW_FRAMES);
        self.lead_frames += 1;
        if self.lead_frames >= LEAD_BLOCK_FRAMES {
            self.leads.rotate_right(1);
            self.leads[0] = NO_LEADS[0];
            self.lead_frames = 0;
        }
    }

    /// The judge's reference: the `judge_rank`-th smallest lead
    /// ([`Self::note_lead`]) of the clean frames in the window
    /// ([`LEAD_WINDOW_FRAMES`]); with fewer clean frames there than the
    /// rank, the smallest; `i64::MAX` for none. Each block keeps its
    /// `judge_rank` least, so the window's are among them. While the window
    /// is thin after a lowered floor, the reference before the lowering
    /// caps it (F-805). Read on late frames only.
    fn recent_clean_lead(&self) -> i64 {
        let rank = usize::from(self.judge_rank);
        let mut kept = [i64::MAX; LEAD_BLOCKS * RANK_SLOTS];
        let mut n = 0;
        for block in &self.leads {
            for &lead in block[..rank].iter().take_while(|&&lead| lead != i64::MAX) {
                kept[n] = lead;
                n += 1;
            }
        }
        let own = if n < rank {
            kept[..n].iter().copied().min().unwrap_or(i64::MAX)
        } else {
            *kept[..n].select_nth_unstable(rank - 1).1
        };
        match self.lowered_lead {
            Some(lowered)
                if self.clean_leads < THIN_LEADS_PER_RANK * u32::from(self.judge_rank) =>
            {
                own.min(lowered)
            }
            _ => own,
        }
    }

    /// A display or present-mode change: the clean count, the recent steps
    /// up, the phase, the recent leads and the stored G-time median start
    /// over; m and the remembered miss, which belong to the display, stay.
    const fn restart_learning(&mut self) {
        self.clean_run = 0;
        self.recent_steps_up = [0; OSCILLATION_STEPS_UP];
        self.forget_phase();
        self.learned = false;
        self.forget_leads();
        self.recent_gpu_ns = None;
    }

    /// The lead window's leads go and its age stays: a miss read next is
    /// not young for it, but thin until [`THIN_LEADS_PER_RANK`] times the
    /// judge rank clean leads join again, which the reserve treats alike
    /// (F-303).
    const fn clear_leads(&mut self) {
        self.leads = NO_LEADS;
        self.lead_frames = 0;
        self.clean_leads = 0;
        self.lowered_lead = None;
    }

    /// The lead window starts over, young (see the module docs).
    const fn forget_leads(&mut self) {
        self.leads = NO_LEADS;
        self.lead_frames = 0;
        self.window_frames = 0;
        self.clean_leads = 0;
        self.lowered_lead = None;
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
    /// The end-lead keys' judge rank ([`Self::set_judge_rank`]).
    judge_rank: u8,
    /// Every step down held ([`Self::hold_descent`]).
    descent_held: bool,
    /// The glass depth last learned on each key ([`Self::learn_depth`]);
    /// apart from the entries: a key's depth outlives its entry's kind.
    depths: [Option<LearnedDepth>; RESERVE_KEYS],
    /// Learns so far: the newest depth's stamp.
    depths_learned: u32,
}

impl Default for ReserveController {
    fn default() -> Self {
        Self::new()
    }
}

/// A glass depth learned on a key ([`ReserveController::learn_depth`]).
#[derive(Clone, Copy, Debug)]
struct LearnedDepth {
    key: ReserveKey,
    /// The display's refresh period it was read at: a depth in refreshes
    /// holds at that rate only.
    period_ns: u64,
    /// The depth, in whole refreshes.
    refreshes: u8,
    /// When, as a count of learns: the least recently learned is replaced
    /// first.
    stamp: u32,
}

impl ReserveController {
    /// No key yet, the floor unmeasured.
    pub const fn new() -> Self {
        Self {
            entries: [None; RESERVE_KEYS],
            current: None,
            floor_ns: nanos(UNMEASURED_RESERVE_FLOOR),
            next: 0,
            judge_rank: 1,
            descent_held: false,
            depths: [None; RESERVE_KEYS],
            depths_learned: 0,
        }
    }

    /// The window leaves `key`, at a refresh period of `period_ns`, with its
    /// glass `refreshes` deep, as the pacer last read it (F-667): kept for
    /// when it comes back, in place of the depth it had (at any period), or
    /// else of an empty slot's, or else of the key learned least recently.
    pub(crate) fn learn_depth(&mut self, key: ReserveKey, period_ns: u64, refreshes: u8) {
        self.depths_learned = self.depths_learned.wrapping_add(1);
        let stamp = self.depths_learned;
        let found = self
            .depths
            .iter()
            .position(|slot| slot.is_some_and(|learned| learned.key == key));
        let index = found
            .or_else(|| self.depths.iter().position(Option::is_none))
            .unwrap_or_else(|| {
                // The least recently learned: the oldest stamp, counted
                // back from the newest (a wrap keeps the order).
                let age = |slot: &Option<LearnedDepth>| {
                    slot.map_or(0, |learned| stamp.wrapping_sub(learned.stamp))
                };
                (0..RESERVE_KEYS)
                    .max_by_key(|&index| age(&self.depths[index]))
                    .unwrap_or_default()
            });
        self.depths[index] = Some(LearnedDepth {
            key,
            period_ns,
            refreshes,
            stamp,
        });
    }

    /// The glass depth last learned on `key` ([`Self::learn_depth`]) at a
    /// refresh period of `period_ns`; `None` on a key never learned, since
    /// replaced, or learned at another period. Periods within 1/1024 of the
    /// learned one are the same rate, as the host's own hold counts them
    /// (the link's interval against the screen's nominal one).
    pub(crate) fn depth(&self, key: ReserveKey, period_ns: u64) -> Option<u8> {
        self.depths.iter().flatten().find_map(|learned| {
            let same_rate = learned.period_ns.abs_diff(period_ns) <= learned.period_ns / 1024;
            (learned.key == key && same_rate).then_some(learned.refreshes)
        })
    }

    /// Which least clean GPU end lead of the lead window an end-lead key's
    /// judge compares a late frame with (F-281): 1, the least (the
    /// default), up to [`JUDGE_RANK_MAX`]; clamped to that range. A late
    /// frame whose GPU end leads by that much or more is the compositor's.
    /// Above 1, the few deepest clean leads of a display whose misses rise
    /// slowly with the lead no longer read the misses beside them as the
    /// compositor's, so E stops winding down to them. While the window
    /// holds fewer clean frames than the rank, the least is the reference.
    /// Call-lead keys keep the least. A change starts each end-lead key's
    /// lead window over (it is then young).
    pub fn set_judge_rank(&mut self, rank: u8) {
        let rank = rank.clamp(1, JUDGE_RANK_MAX);
        self.judge_rank = rank;
        for entry in self.entries.iter_mut().flatten() {
            if entry.end_lead && entry.judge_rank != rank {
                entry.judge_rank = rank;
                entry.forget_leads();
            }
        }
    }

    /// The end-lead keys' judge rank ([`Self::set_judge_rank`]).
    pub const fn judge_rank(&self) -> u8 {
        self.judge_rank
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
        self.take_key(key, (false, false), period_ns, new).reserve()
    }

    /// The window's pacer is on `key`, at native period `period`
    /// ([`crate::Pacer`]): take its paced entry, or a new one starting at
    /// [`PACED_RESERVE_START`]. Restarts the key's learning. Returns its m.
    pub fn follow_paced(&mut self, key: ReserveKey, period: Duration) -> i64 {
        let period_ns = nanos(period);
        self.take_key(key, (true, false), period_ns, |key| {
            ReserveEntry::paced(key, period_ns)
        })
        .reserve_ns
    }

    /// The window's pacer plans from the GPU's end on `key`, at native
    /// period `period` ([`crate::PacePlan::GpuEnd`]): take its end-lead
    /// entry, or a new one whose E the first frame planned with a
    /// prediction anchors. Restarts the key's learning; E stays. Returns
    /// whether E is anchored.
    pub fn follow_end_lead(&mut self, key: ReserveKey, period: Duration) -> bool {
        let period_ns = nanos(period);
        let rank = self.judge_rank;
        self.take_key(key, (true, true), period_ns, |key| {
            let mut entry = ReserveEntry::end_lead(key, period_ns);
            entry.judge_rank = rank;
            entry
        })
        .anchored
    }

    /// The current key's plan for a frame whose GPU time is predicted as
    /// `gpu` (`None`: no prediction), `cold` when it is planned after idle.
    /// `None` before the first follow.
    /// - A call-lead key's lead is `fixed` (a measurement arm's m) or else
    ///   its m once its phase is learned and its ceiling before; it holds
    ///   nothing, and ignores `gpu` and `cold`.
    /// - An end-lead key's ([`Self::follow_end_lead`]) is its ceiling before
    ///   the phase is learned; [`PACED_RESERVE_START`] within the bounds
    ///   with no prediction; `cold`, that start or the warm lead below,
    ///   whichever is longer, held; else E + g_hat within the bounds,
    ///   E being `fixed` (a measurement arm's) or the key's own, which its
    ///   first such frame anchors at [`PACED_RESERVE_START`] less the
    ///   prediction's recent median. The ceiling and the start are held
    ///   (they move nothing), as is a lead a bound held, except that a
    ///   reserve miss of a lead raised to the call minimum is E's
    ///   ([`Scheduled::held_at_minimum`]).
    pub fn schedule(
        &mut self,
        gpu: Option<GpuPrediction>,
        cold: bool,
        fixed: Option<i64>,
    ) -> Option<Scheduled> {
        let entry = self.entries[self.current?].as_mut()?;
        let (scheduled, warm) = entry.scheduled(gpu, cold, fixed);
        if let Some(recent_median_ns) = warm {
            if !entry.anchored {
                entry.anchored = true;
                entry.reserve_ns = entry.anchor_of(recent_median_ns);
            }
            entry.recent_gpu_ns = Some(signed(recent_median_ns));
        }
        Some(scheduled)
    }

    /// What [`Self::schedule`] returns now, with no write: E is not
    /// anchored by it, nor the recent median kept. A pacer solving a
    /// frame it has not started yet reads this (F-446).
    pub fn scheduled(
        &self,
        gpu: Option<GpuPrediction>,
        cold: bool,
        fixed: Option<i64>,
    ) -> Option<Scheduled> {
        let entry = self.entries[self.current?].as_ref()?;
        Some(entry.scheduled(gpu, cold, fixed).0)
    }

    /// The current key's ceiling (3/4 T on a paced key), signed; `None`
    /// before the first follow.
    pub fn ceiling_ns(&self) -> Option<i64> {
        self.entries[self.current?]
            .as_ref()
            .map(|entry| entry.ceiling_ns)
    }

    /// Test only: set the current paced key's least m (signed), to drive
    /// the signed path below [`PACED_RESERVE_MIN`].
    #[cfg(test)]
    pub(crate) fn set_paced_minimum(&mut self, min_ns: i64) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            entry.min_ns = min_ns;
        }
    }

    /// Make `key` current: its entry of the same kind (`(paced, end_lead)`)
    /// with its learning restarted, or `new(key)` in place of another kind's
    /// entry for it, or else of the oldest.
    fn take_key(
        &mut self,
        key: ReserveKey,
        (paced, end_lead): (bool, bool),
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
            && entry.end_lead == end_lead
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
            .and_then(|index| self.entries[index].as_ref())
            .map(ReserveEntry::reserve)
    }

    /// Whether the current key's phase was learned since it was followed:
    /// the scheduler then gets m, not the ceiling.
    pub fn learned(&self) -> bool {
        self.current
            .and_then(|index| self.entries[index].as_ref())
            .is_some_and(|entry| entry.learned)
    }

    /// The current key's m in ns, signed; on an end-lead key its E, which
    /// may be negative (ADR-050).
    pub fn reserve_ns(&self) -> Option<i64> {
        self.current
            .and_then(|index| self.entries[index].as_ref())
            .map(|entry| entry.reserve_ns)
    }

    /// The pacer's floor moved: the current key forgets its on-time phase,
    /// which the next frame learns again from the grid and the new floor,
    /// so lateness is judged against that floor at once; and its lead
    /// window's leads, read at the old depth, go, while the window keeps
    /// its age (F-303). The window is thin until [`THIN_LEADS_PER_RANK`]
    /// times the judge rank clean leads have joined it again.
    pub fn floor_moved(&mut self) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            entry.forget_phase();
            entry.clear_leads();
        }
    }

    /// The pacer's floor went below the lowest its path had read (F-805):
    /// as [`Self::floor_moved`], but the judge's reference before it caps the
    /// reference until the window is no longer thin
    /// ([`THIN_LEADS_PER_RANK`] times the judge rank clean leads), a proven
    /// miss or another floor move. A lowering the path did not make (the
    /// DELL's shallow landing) leaves the path's frames landing late with
    /// the leads that were clean before it: against an empty window every
    /// one read as the reserve's own and joined no floor-rise run, and the
    /// reserve stepped up on each; against that reference they are the
    /// display's, and the floor rises.
    pub fn floor_lowered(&mut self) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            let reference = entry.recent_clean_lead();
            entry.forget_phase();
            entry.clear_leads();
            entry.lowered_lead = (reference != i64::MAX).then_some(reference);
        }
    }

    /// The pacer proved a lead too low (F-303, its rule 4): the frames
    /// called with `frame_reserve_ns` (m, or on an end-lead key E; `None`
    /// when it was not the learned one) landed a refresh deeper three
    /// judged readings in a row, the pacer's frame called at the ceiling
    /// then landed at the floor, and a judged frame after it landed a
    /// refresh late again. Those misses were the reserve's: on the current
    /// key it steps up as a reserve miss (when given), remembered and
    /// ending the fast descent however young or thin the lead window, and
    /// the window's leads go, its age kept.
    pub fn proven_miss(&mut self, frame_reserve_ns: Option<i64>, presented_ns: u64) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            if let Some(reserve_ns) = frame_reserve_ns {
                entry.counts.proven_misses += 1;
                entry.reserve_miss(reserve_ns, presented_ns, true);
            }
            entry.clear_leads();
        }
    }

    /// Hold every step down (`true`), or let them go on. The pacer holds
    /// them while its floor stands above the lowest its path has read,
    /// until a probe has run there (F-303): a held clean frame moves
    /// nothing and does not count toward the next step down.
    pub const fn hold_descent(&mut self, held: bool) {
        self.descent_held = held;
    }

    /// Test only: whether every step down is held ([`Self::hold_descent`]).
    #[cfg(test)]
    pub(crate) const fn descent_held(&self) -> bool {
        self.descent_held
    }

    /// Test only: the current key's reference kept by
    /// [`Self::floor_lowered`], while it stands.
    #[cfg(test)]
    pub(crate) fn lowered_lead(&self) -> Option<i64> {
        self.current
            .and_then(|index| self.entries[index].as_ref())
            .and_then(|entry| entry.lowered_lead)
    }

    /// Test only: the current key's learned on-time phase, if known.
    #[cfg(test)]
    pub(crate) fn phase_ns(&self) -> Option<i64> {
        self.current
            .and_then(|index| self.entries[index].as_ref())
            .and_then(|entry| entry.phase_ns)
    }

    /// Test only: seed the current key's on-time phase directly, to test
    /// downstream recovery when an off-grid phase is already in place.
    #[cfg(test)]
    pub(crate) fn force_phase_ns(&mut self, phase_ns: i64) {
        if let Some(entry) = self.current.and_then(|index| self.entries[index].as_mut()) {
            entry.phase_ns = Some(phase_ns);
            entry.moved_run = 0;
            entry.early_ns = 0;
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
    /// display depth `depth`. It reads the refreshes after the target from
    /// the outcome's own period; [`Self::observe_refreshes`] takes them
    /// read.
    pub fn observe(&mut self, outcome: &PresentedOutcome, depth: Option<i64>) -> Landing {
        match refreshes_after_target(outcome.presented_ns, outcome.target_ns, outcome.period_ns) {
            Some(refreshes) => self.observe_refreshes(outcome, depth, refreshes),
            None => Landing::Off,
        }
    }

    /// [`Self::observe`] with the outcome's refreshes after its target
    /// already read ([`refreshes_after_target`]), so a caller that reads
    /// them for itself divides once per reading (F-340). The pacer hands
    /// its own lateness, read on its learned grid period, with the floor
    /// read from the same latenesses as `depth`: the reserve's lateness,
    /// `refreshes - depth`, is then the pacer's `late - floor`.
    pub fn observe_refreshes(
        &mut self,
        outcome: &PresentedOutcome,
        depth: Option<i64>,
        refreshes: i64,
    ) -> Landing {
        let (Some(index), Some(depth)) = (self.current, depth) else {
            return Landing::Off;
        };
        if !outcome.exact || outcome.deadline_ns == 0 || outcome.present_returned_ns == 0 {
            return Landing::Off;
        }
        let floor_ns = self.floor_ns;
        let descent_held = self.descent_held;
        let Some(entry) = self.entries[index].as_mut() else {
            return Landing::Off;
        };
        entry.set_period(outcome.period_ns, floor_ns);
        let target = signed(outcome.target_ns);
        // An end-lead key's frame planned without its plan, or whose GPU end
        // is not known at its reading, is held.
        let held = entry.end_lead
            && outcome
                .gpu_end
                .is_none_or(|gpu| gpu.held || gpu.measured.is_none());
        #[cfg(test)]
        {
            let at_ceiling = if entry.end_lead {
                target - signed(outcome.deadline_ns) >= entry.ceiling_ns
            } else {
                entry.reserve_ns >= entry.ceiling_ns
            };
            entry.counts.frames_at_ceiling += u64::from(at_ceiling);
            entry.counts.frames_held += u64::from(held);
        }
        let lateness = entry.lateness(outcome, refreshes.saturating_sub(depth));
        entry.learned |= entry.phase_ns.is_some();
        let lead = if entry.end_lead {
            outcome
                .gpu_end
                .and_then(|gpu| gpu.measured)
                .map(|(end_ns, _)| target - signed(end_ns))
        } else {
            Some(target - signed(outcome.present_returned_ns))
        };
        if lateness <= 0 {
            if held {
                entry.expire_miss(outcome.presented_ns);
            } else {
                entry.clean(floor_ns, outcome.presented_ns, descent_held);
            }
            // A call-lead frame whose call returned past the slack landed by
            // luck: its lead is no reference for the judge (F-303).
            let late_call = entry.paced
                && !entry.end_lead
                && outcome.present_returned_ns
                    > outcome.deadline_ns.saturating_add(nanos(PACED_CALL_SLACK));
            entry.note_lead(lead.filter(|_| !late_call));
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
    /// `None` before the first [`Self::follow`]. On an end-lead key it is
    /// E, not a call lead: the pacer plans that key's call lead with
    /// [`Self::schedule`].
    pub fn reserve_to_schedule(&self) -> Option<Duration> {
        self.reserve_to_schedule_ns().map(duration_of)
    }

    /// [`Self::reserve_to_schedule`] in ns, signed.
    pub fn reserve_to_schedule_ns(&self) -> Option<i64> {
        let entry = self.entries[self.current?].as_ref()?;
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
                .and_then(|index| self.entries[index].as_ref())
                .map(|entry| entry.key),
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

/// Whether `phase` lies within [`PHASE_TIGHT_PERMILLE`] of a whole refresh of
/// `period`: an on-grid landing on a paced key, whose targets sit on the
/// presented grid.
const fn phase_on_grid(phase: i64, period: i64) -> bool {
    if period <= 0 {
        return false;
    }
    let tight = (period / 1_000) * PHASE_TIGHT_PERMILLE;
    let rem = phase.rem_euclid(period);
    rem < tight || rem > period - tight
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
    const LEAD_WINDOW: u64 = LEAD_WINDOW_FRAMES as u64;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    const PANEL: ReserveKey = ReserveKey {
        display: 1,
        frame_latency: 1,
        path: PacePath::WINDOWED,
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
            gpu_end: None,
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
            gpu_end: None,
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
            path: PacePath::WINDOWED,
        };
        const LG: ReserveKey = ReserveKey {
            display: 3,
            frame_latency: 1,
            path: PacePath::WINDOWED,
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

    /// The refreshes a caller hands in are the ones read (F-340): the pacer
    /// hands its own lateness, read on its grid's period. An outcome its
    /// own period reads as on time is a reserve miss when handed one
    /// refresh late, and a late one handed as on time is clean.
    #[test]
    fn observe_refreshes_reads_the_refreshes_it_is_handed() {
        let on_time = frame(T120, 0, 2 * MS, 2 * MS + 100 * US, 0);
        let mut own = panel_from(2 * MS);
        assert_eq!(own.observe(&on_time, Some(0)), Landing::Clean);
        let mut handed = panel_from(2 * MS);
        assert_eq!(
            handed.observe_refreshes(&on_time, Some(0), 1),
            Landing::ReserveMiss
        );
        assert_eq!(handed.reserve(), Some(us(2_500)));
        let late = frame(T120, 0, 2 * MS, 2 * MS + 100 * US, 1);
        let mut back = panel_from(2 * MS);
        assert_eq!(back.observe_refreshes(&late, Some(0), 0), Landing::Clean);
        assert_eq!(back.reserve(), Some(ms(2)));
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
    /// restarted. A ninth key replaces the oldest.
    #[test]
    fn each_display_and_latency_keeps_its_own_reserve() {
        let t = Duration::from_nanos(T120);
        let latency_2 = ReserveKey {
            display: 1,
            frame_latency: 2,
            path: PacePath::WINDOWED,
        };
        let other_display = ReserveKey {
            display: 2,
            frame_latency: 1,
            path: PacePath::WINDOWED,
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

        // A ninth key replaces the oldest, the panel's.
        for display in 3..=8 {
            let key = ReserveKey {
                display,
                frame_latency: 1,
                path: PacePath::WINDOWED,
            };
            controller.follow(key, t, None);
        }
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
            path: PacePath::WINDOWED,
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
                gpu_end: None,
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
                    gpu_end: None,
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
            gpu_end: None,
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
            gpu_end: None,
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

    /// The panel's key on the GPU-end plan.
    const PANEL_END: ReserveKey = PANEL;

    /// A prediction of `ns` whose recent median is `ns` too.
    const fn prediction(ns: u64) -> GpuPrediction {
        GpuPrediction {
            predicted_ns: ns,
            recent_median_ns: ns,
        }
    }

    /// An end-lead frame `k` at 120 Hz planned as `plan` with the GPU time
    /// `predicted`: its call at target − lead, its submit 100 us before the
    /// call, its GPU taking `gpu` (`None`: not known at its reading), shown
    /// `refreshes` after its target.
    fn gpu_frame(
        k: u64,
        plan: Scheduled,
        predicted: u64,
        gpu: Option<u64>,
        refreshes: u64,
    ) -> PresentedOutcome {
        let target = BASE + k * T120;
        let call = target.saturating_add_signed(-plan.lead_ns);
        let submitted = call - 100 * US;
        PresentedOutcome {
            presented_ns: target + refreshes * T120 + 20 * US,
            exact: true,
            target_ns: target,
            deadline_ns: call,
            present_returned_ns: call + 20 * US,
            period_ns: T120,
            gpu_end: Some(GpuEndOutcome {
                margin_ns: plan.margin_ns.unwrap_or(0),
                held: plan.held || plan.margin_ns.is_none(),
                held_at_minimum: plan.held_at_minimum && plan.margin_ns.is_some(),
                predicted_ns: predicted,
                measured: gpu.map(|gpu| (submitted + gpu, gpu)),
            }),
        }
    }

    /// A controller on the panel's end-lead key with its phase learned (one
    /// clean frame at the ceiling) and E anchored by a 1.4 ms prediction:
    /// E = 1.5 − 1.4 ms = 100 us. Returns it and the next frame index.
    fn end_lead_panel() -> (ReserveController, u64) {
        let mut controller = ReserveController::new();
        assert!(!controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
        let ceiling = signed(T120 * 3 / 4);
        let first = controller.schedule(Some(prediction(1_400 * US)), false, None);
        assert_eq!(
            first,
            Some(Scheduled {
                lead_ns: ceiling,
                margin_ns: None,
                held: true,
                held_at_minimum: false,
            }),
            "the ceiling until the phase is learned"
        );
        let first = first.expect("a plan");
        let landing = controller.observe(&gpu_frame(0, first, 0, Some(1_400 * US), 0), Some(0));
        assert_eq!(landing, Landing::Clean);
        assert!(controller.learned());
        let warm = controller.schedule(Some(prediction(1_400 * US)), false, None);
        assert_eq!(
            warm,
            Some(Scheduled {
                lead_ns: signed(1_500 * US),
                margin_ns: Some(signed(100 * US)),
                held: false,
                held_at_minimum: false,
            })
        );
        (controller, 1)
    }

    /// `n` clean end-lead frames from frame `k`, each predicted and taking
    /// `gpu` on the GPU: returns the next frame index.
    fn clean_gpu_frames(controller: &mut ReserveController, k: u64, n: u64, gpu: u64) -> u64 {
        for i in 0..n {
            let plan = controller
                .schedule(Some(prediction(gpu)), false, None)
                .expect("a key");
            let landing = controller.observe(&gpu_frame(k + i, plan, gpu, Some(gpu), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
        }
        k + n
    }

    /// An end-lead key (ADR-050): E is anchored by the first frame planned
    /// from a prediction, at the 1.5 ms start less it; a frame with no
    /// prediction, or cold, is planned at the start and held; the call lead
    /// is E + g_hat within [0.5 ms, 3/4 T], held at a bound; a fixed E (a
    /// measurement arm) replaces the key's own in the plan; and following
    /// the key again keeps E.
    #[test]
    fn an_end_lead_key_plans_e_plus_the_predicted_gpu_time() {
        let mut controller = ReserveController::new();
        controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120));
        let first = controller.schedule(None, false, None).expect("the ceiling");
        controller.observe(&gpu_frame(0, first, 0, None, 0), Some(0));
        let start = signed_nanos(PACED_RESERVE_START);
        let cold = Scheduled {
            lead_ns: start,
            margin_ns: None,
            held: true,
            held_at_minimum: false,
        };
        assert_eq!(controller.schedule(None, false, None), Some(cold));
        assert_eq!(
            controller.schedule(Some(prediction(1_400 * US)), true, None),
            Some(cold)
        );
        let plan = |c: &mut ReserveController, g_us: u64, fixed: Option<i64>| {
            let plan = c
                .schedule(Some(prediction(g_us * US)), false, fixed)
                .expect("a key");
            (
                plan.lead_ns / 1_000,
                plan.margin_ns.map(|e| e / 1_000),
                plan.held,
            )
        };
        assert_eq!(
            plan(&mut controller, 1_400, None),
            (1_500, Some(100), false)
        );
        assert_eq!(
            plan(&mut controller, 1_800, None),
            (1_900, Some(100), false)
        );
        assert_eq!(
            plan(&mut controller, 200, None),
            (500, Some(100), true),
            "the minimum"
        );
        assert_eq!(
            plan(&mut controller, 7_000, None),
            (6_249, Some(100), true),
            "3/4 T"
        );
        assert_eq!(
            plan(&mut controller, 1_400, Some(-700_000)),
            (700, Some(-700), false),
            "a fixed E"
        );
        assert_eq!(
            controller
                .schedule(None, true, None)
                .map(|plan| plan.margin_ns),
            Some(Some(signed(100 * US))),
            "cold, with E anchored"
        );
        // Cold with a prediction: the start, or the warm lead when that is
        // longer (F-508 council C-2), held either way.
        let cold_of = |c: &mut ReserveController, g_us: u64| {
            let plan = c
                .schedule(Some(prediction(g_us * US)), true, None)
                .expect("a key");
            (
                plan.lead_ns / 1_000,
                plan.margin_ns.map(|e| e / 1_000),
                plan.held,
                plan.held_at_minimum,
            )
        };
        assert_eq!(
            cold_of(&mut controller, 1_000),
            (1_500, Some(100), true, false),
            "a light window: the start"
        );
        assert_eq!(
            cold_of(&mut controller, 3_000),
            (3_100, Some(100), true, false),
            "a heavy window: no shorter than warm"
        );
        assert_eq!(
            cold_of(&mut controller, 7_000),
            (6_249, Some(100), true, false),
            "within 3/4 T"
        );
        assert!(controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
        assert_eq!(controller.reserve_ns(), Some(signed(100 * US)));
    }

    /// A cold frame with its G-time predicted, on a learned key whose E is
    /// not anchored yet, is led no shorter than the warm lead its first
    /// warm frame would plan, E being the one that frame would anchor
    /// (F-508 council C-2): predicted 3.0 ms over a recent median of
    /// 1.0 ms, E = 1.5 − 1.0 ms = 500 us and the lead 3.5 ms, not the
    /// 1.5 ms start; no margin, held. The warm frame then anchors E at
    /// 500 us, and cold again the lead is the same, its margin E. So a
    /// parked present deadline's solve before the start anchors E and the
    /// one after it agree.
    #[test]
    fn a_cold_lead_before_e_is_anchored_is_the_warm_lead_it_would_anchor() {
        let mut controller = ReserveController::new();
        assert!(!controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
        let first = controller.schedule(None, false, None).expect("the ceiling");
        controller.observe(&gpu_frame(0, first, 0, None, 0), Some(0));
        assert!(controller.learned());
        let heavy = Some(GpuPrediction {
            predicted_ns: 3_000 * US,
            recent_median_ns: 1_000 * US,
        });
        let cold = Scheduled {
            lead_ns: signed(3_500 * US),
            margin_ns: None,
            held: true,
            held_at_minimum: false,
        };
        assert_eq!(
            controller.scheduled(heavy, true, None),
            Some(cold),
            "no write"
        );
        assert_eq!(
            controller.schedule(heavy, true, None),
            Some(cold),
            "the warm lead E would give, not the 1.5 ms start"
        );
        assert_eq!(
            controller.schedule(heavy, false, None),
            Some(Scheduled {
                lead_ns: signed(3_500 * US),
                margin_ns: Some(signed(500 * US)),
                held: false,
                held_at_minimum: false,
            }),
            "the first warm frame anchors E at 1.5 - 1.0 ms"
        );
        assert_eq!(controller.reserve_ns(), Some(signed(500 * US)));
        assert_eq!(
            controller.schedule(heavy, true, None),
            Some(Scheduled {
                margin_ns: Some(signed(500 * US)),
                ..cold
            }),
            "anchored: the same lead"
        );
    }

    /// E steps down 50 us a 120 clean frames, through zero, and a miss
    /// judged on the GPU end steps it up 100 us, added (not max(0.25 ms,
    /// E/4), which means nothing for a negative E); a frame planned with
    /// the E before that step, still in flight, is counted and steps
    /// nothing.
    #[test]
    fn e_steps_up_by_an_added_100_us() {
        let (mut controller, k) = end_lead_panel();
        let k = clean_gpu_frames(&mut controller, k, 16 * FAST, 1_400 * US);
        assert_eq!(controller.reserve_ns(), Some(-signed(700 * US)));
        let plan = controller
            .schedule(Some(prediction(1_400 * US)), false, None)
            .expect("a key");
        assert_eq!(plan.lead_ns, signed(700 * US));
        // Its GPU ran 200 us past the prediction: it ended later than any
        // clean frame's, so the miss is E's.
        let late = gpu_frame(k, plan, 1_400 * US, Some(1_600 * US), 1);
        assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
        assert_eq!(controller.reserve_ns(), Some(-signed(600 * US)));
        let in_flight = gpu_frame(k + 1, plan, 1_400 * US, Some(1_600 * US), 1);
        assert_eq!(
            controller.observe(&in_flight, Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(controller.reserve_ns(), Some(-signed(600 * US)));
        let counts = counts(&controller);
        assert_eq!(
            (counts.steps_down, counts.steps_up, counts.reserve_misses),
            (16, 1, 2)
        );
    }

    /// A frame whose call lead the minimum held is not E's on time: no
    /// clean count, so E does not wind down at the minimum it cannot go
    /// below. Its reserve miss is E's (it was called earlier than E asked):
    /// E steps up, here in a young window, so the miss is not remembered.
    #[test]
    fn a_lead_held_at_the_minimum_is_es_only_when_it_misses() {
        let (mut controller, mut k) = end_lead_panel();
        // A 0.2 ms GPU time puts E + g_hat under the 0.5 ms minimum.
        for _ in 0..2 * FAST {
            let plan = controller
                .schedule(Some(prediction(200 * US)), false, None)
                .expect("a key");
            assert!(plan.held && plan.held_at_minimum);
            let frame = gpu_frame(k, plan, 200 * US, Some(200 * US), 0);
            assert_eq!(controller.observe(&frame, Some(0)), Landing::Clean);
            k += 1;
        }
        assert_eq!(controller.reserve_ns(), Some(signed(100 * US)));
        let plan = controller
            .schedule(Some(prediction(200 * US)), false, None)
            .expect("a key");
        assert!(plan.held);
        let late = gpu_frame(k, plan, 200 * US, Some(600 * US), 1);
        assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
        assert_eq!(controller.reserve_ns(), Some(signed(200 * US)));
        let counts = counts(&controller);
        assert_eq!(
            (counts.steps_down, counts.steps_up, counts.reserve_misses),
            (0, 1, 1)
        );
        assert_eq!(counts.young_misses, 1);
        assert_eq!(
            counts.frames_held,
            2 * FAST + 2,
            "and the first, at the ceiling"
        );
        let entry = controller.report().entries[0].expect("the panel's entry");
        assert_eq!(entry.miss_level(), None, "a young miss is not remembered");
    }

    /// A late frame whose G-time ran more than 0.5 ms past its prediction,
    /// or was not known at its reading, is the GPU's: counted, and E does
    /// not move. 0.4 ms past it is E's (the positive control).
    #[test]
    fn a_gpu_overrun_or_an_unknown_gpu_time_is_the_gpus() {
        let (mut controller, k) = end_lead_panel();
        let k = clean_gpu_frames(&mut controller, k, 10, 1_400 * US);
        let plan = controller
            .schedule(Some(prediction(1_400 * US)), false, None)
            .expect("a key");
        let e = controller.reserve_ns();
        let overran = gpu_frame(k, plan, 1_400 * US, Some(1_901 * US), 1);
        assert_eq!(controller.observe(&overran, Some(0)), Landing::GpuMiss);
        let unknown = gpu_frame(k + 1, plan, 1_400 * US, None, 1);
        assert_eq!(controller.observe(&unknown, Some(0)), Landing::GpuMiss);
        assert_eq!(controller.reserve_ns(), e);
        assert_eq!(counts(&controller).gpu_misses, 2);
        let within = gpu_frame(k + 2, plan, 1_400 * US, Some(1_800 * US), 1);
        assert_eq!(controller.observe(&within, Some(0)), Landing::ReserveMiss);
        assert_ne!(controller.reserve_ns(), e);
    }

    /// The end-lead judge compares GPU ends, where the call-lead judge
    /// compares present calls. Clean frames call 1.5 ms early and their GPU
    /// ends 0.2 ms early. A frame planned 0.5 ms later from a GPU time
    /// 0.5 ms shorter ends as early: a refresh late, it is the
    /// compositor's, where the call-lead judge reads a reserve miss. A
    /// frame called as early whose GPU ran 0.3 ms longer ends later: it is
    /// E's, where the call-lead judge reads the compositor's.
    #[test]
    fn the_end_lead_judge_reads_the_gpu_end() {
        let at = |lead_us: i64, margin_us: i64| Scheduled {
            lead_ns: lead_us * 1_000,
            margin_ns: Some(margin_us * 1_000),
            held: false,
            held_at_minimum: false,
        };
        let later_call = |k| gpu_frame(k, at(1_000, 100), 900 * US, Some(900 * US), 1);
        let longer_gpu = |k| gpu_frame(k, at(1_500, 100), 1_400 * US, Some(1_700 * US), 1);

        let (mut end_lead, k) = end_lead_panel();
        let k = clean_gpu_frames(&mut end_lead, k, 10, 1_400 * US);
        assert_eq!(
            end_lead.observe(&later_call(k), Some(0)),
            Landing::CompositorMiss
        );
        assert_eq!(
            end_lead.observe(&longer_gpu(k + 1), Some(0)),
            Landing::ReserveMiss
        );

        let mut call_lead = ReserveController::new();
        call_lead.follow_paced(PANEL, Duration::from_nanos(T120));
        for i in 0..10 {
            let clean = gpu_frame(i, at(1_500, 0), 1_400 * US, Some(1_400 * US), 0);
            assert_eq!(call_lead.observe(&clean, Some(0)), Landing::Clean);
        }
        assert_eq!(
            call_lead.observe(&later_call(10), Some(0)),
            Landing::ReserveMiss
        );
        assert_eq!(
            call_lead.observe(&longer_gpu(11), Some(0)),
            Landing::CompositorMiss
        );
    }

    /// Each path keeps its own E (full screen is another surface), and a
    /// call-lead key and an end-lead key for the same key replace each
    /// other.
    #[test]
    fn each_path_and_kind_keeps_its_own_lead() {
        let (mut controller, k) = end_lead_panel();
        clean_gpu_frames(&mut controller, k, 2 * FAST, 1_400 * US);
        assert_eq!(controller.reserve_ns(), Some(0));
        let full_screen = ReserveKey {
            path: PacePath {
                full_screen: true,
                ..PacePath::WINDOWED
            },
            ..PANEL_END
        };
        let period = Duration::from_nanos(T120);
        assert!(
            !controller.follow_end_lead(full_screen, period),
            "a new key"
        );
        assert!(controller.follow_end_lead(PANEL_END, period));
        assert_eq!(controller.reserve_ns(), Some(0), "the windowed E");
        assert_eq!(
            controller.follow_paced(PANEL_END, period),
            signed_nanos(PACED_RESERVE_START),
            "a call-lead key in its place"
        );
        assert!(
            !controller.follow_end_lead(PANEL_END, period),
            "E was replaced"
        );
        let keys = controller.report().entries.iter().flatten().count();
        assert_eq!(keys, 2);
    }

    /// E is anchored from the prediction's recent median, not g_hat: two
    /// slow frames among the first G-times (a 4 ms g_hat over a 1.4 ms
    /// median) anchor E at 1.5 - 1.4 ms, and the frame is called E + 4 ms
    /// before its target, later than the start, never earlier.
    #[test]
    fn e_is_anchored_from_the_recent_median() {
        let mut controller = ReserveController::new();
        controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120));
        let first = controller.schedule(None, false, None).expect("the ceiling");
        controller.observe(&gpu_frame(0, first, 0, None, 0), Some(0));
        let slow_start = Some(GpuPrediction {
            predicted_ns: 4 * MS,
            recent_median_ns: 1_400 * US,
        });
        let plan = controller.schedule(slow_start, false, None).expect("a key");
        assert_eq!(controller.reserve_ns(), Some(signed(100 * US)));
        assert_eq!(plan.lead_ns, signed(4_100 * US));
        assert!(!plan.held);
    }

    /// A clean frame whose G-time was not known at its reading is held: E
    /// does not step down on frames whose GPU end it cannot see (their late
    /// ones are the GPU's and step nothing up). The same frames with their
    /// G-times step E down (the positive control).
    #[test]
    fn a_clean_frame_with_no_gpu_end_moves_nothing() {
        let run = |known: bool| {
            let (mut controller, k) = end_lead_panel();
            for i in 0..4 * FAST {
                let plan = controller
                    .schedule(Some(prediction(1_400 * US)), false, None)
                    .expect("a key");
                let gpu = known.then_some(1_400 * US);
                let frame = gpu_frame(k + i, plan, 1_400 * US, gpu, 0);
                assert_eq!(controller.observe(&frame, Some(0)), Landing::Clean);
            }
            (controller.reserve_ns(), counts(&controller).steps_down)
        };
        assert_eq!(run(false), (Some(signed(100 * US)), 0));
        assert_eq!(run(true), (Some(-signed(100 * US)), 4));
    }

    /// Which held frame's miss is E's: one held at the minimum was called
    /// earlier than E asked and still missed, so E steps up, the miss is
    /// remembered and the fast descent is over, as for an unheld frame's
    /// miss (the positive control). The judge comes first: the same frame
    /// whose GPU end leads as much as a recent clean frame's is the
    /// compositor's. One held at the ceiling was called later than E asked,
    /// one planned cold was not planned with E, and one held at another
    /// key's minimum (in flight across a path change: held, not at this
    /// key's minimum) was not this E's: each moves nothing (the ceiling's
    /// forgets the phase, as any miss there does), and E steps down again
    /// after 120 clean frames.
    #[test]
    fn a_miss_held_at_the_minimum_is_es_and_one_at_the_ceiling_is_not() {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Held {
            Minimum,
            MinimumCompositor,
            Ceiling,
            Cold,
            OtherKey,
            No,
        }
        let after = |held: Held| {
            let (mut controller, k) = end_lead_panel();
            // A full lead window (five fast steps: E from 100 to -150 us),
            // so the miss is not a young one.
            let k = clean_gpu_frames(&mut controller, k, LEAD_WINDOW, 1_400 * US);
            // Clean GPU ends lead their targets by -50 us at the least. A
            // 0.4 ms prediction holds the call at the 0.5 ms minimum (E +
            // 0.4 ms is under it), a 6.5 ms one at the 6.25 ms ceiling; each
            // frame's GPU end, 0.3 ms past its prediction, leads by under
            // -50 us. The compositor's frame's GPU runs as predicted: its
            // end, held at the minimum, leads by 200 us.
            let predicted = match held {
                Held::Minimum | Held::MinimumCompositor | Held::OtherKey => 400 * US,
                Held::Ceiling => 6_500 * US,
                Held::Cold | Held::No => 1_400 * US,
            };
            let mut plan = controller
                .schedule(Some(prediction(predicted)), held == Held::Cold, None)
                .expect("a key");
            assert_eq!(plan.held, held != Held::No, "{held:?}");
            if held == Held::OtherKey {
                // What `Pacer::hold_in_flight` makes of it.
                plan.held_at_minimum = false;
            }
            let gpu = match held {
                Held::MinimumCompositor => predicted,
                _ => predicted + 300 * US,
            };
            let late = gpu_frame(k, plan, predicted, Some(gpu), 1);
            let landing = controller.observe(&late, Some(0));
            let e = controller.reserve_ns();
            let remembered = memory(&controller).0.is_some();
            let steps_up = counts(&controller).steps_up;
            clean_gpu_frames(&mut controller, k + 1, FAST, 1_400 * US);
            (landing, e, remembered, steps_up, controller.reserve_ns())
        };
        for held in [Held::Minimum, Held::No] {
            let (landing, e, remembered, steps_up, after_e) = after(held);
            assert_eq!(landing, Landing::ReserveMiss, "{held:?}");
            assert_eq!(e, Some(-signed(50 * US)), "{held:?}: the miss steps E up");
            assert!(remembered, "{held:?}: and is remembered");
            assert_eq!(steps_up, 1, "{held:?}");
            assert_eq!(after_e, e, "{held:?}: the fast descent is over");
        }
        let (landing, e, remembered, steps_up, after_e) = after(Held::MinimumCompositor);
        assert_eq!(landing, Landing::CompositorMiss, "the judge first");
        assert_eq!(
            (e, remembered, steps_up),
            (Some(-signed(150 * US)), false, 0)
        );
        assert_eq!(after_e, Some(-signed(200 * US)));
        for held in [Held::Ceiling, Held::Cold, Held::OtherKey] {
            let (landing, e, remembered, steps_up, after_e) = after(held);
            assert_eq!(landing, Landing::ReserveMiss, "{held:?}");
            assert_eq!(
                e,
                Some(-signed(150 * US)),
                "{held:?}: the miss moved nothing"
            );
            assert!(!remembered, "{held:?}");
            assert_eq!(steps_up, 0, "{held:?}");
            assert_eq!(
                after_e,
                Some(-signed(200 * US)),
                "{held:?}: a step after 120 frames"
            );
        }
    }

    /// The current key's remembered miss, and its young misses (F-244).
    fn memory(controller: &ReserveController) -> (Option<Duration>, u64) {
        let report = controller.report();
        let key = report.current.expect("a key");
        let entry = report
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.key() == key)
            .expect("the current key's entry");
        (entry.miss_level(), entry.counts().young_misses)
    }

    /// F-244's startup guard on an end-lead key: a reserve miss read while
    /// the lead window is young (fewer than [`LEAD_WINDOW_FRAMES`] frames
    /// read) steps E up, but is not remembered and keeps the fast descent:
    /// 120 clean frames later E steps down again. The same miss once the
    /// window is full is remembered and ends the descent. A window that
    /// starts over (a display change) is young again.
    #[test]
    fn a_miss_against_a_young_lead_window_is_not_remembered() {
        let miss_after = |clean: u64, restart: bool| {
            let (mut controller, k) = end_lead_panel();
            let mut k = clean_gpu_frames(&mut controller, k, clean, 1_400 * US);
            if restart {
                // Followed again (a display change): E stays, the phase is
                // learned again on one frame held at the ceiling.
                assert!(controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
                let first = controller
                    .schedule(Some(prediction(1_400 * US)), false, None)
                    .expect("a plan");
                assert!(first.held);
                let landing =
                    controller.observe(&gpu_frame(k, first, 0, Some(1_400 * US), 0), Some(0));
                assert_eq!(landing, Landing::Clean);
                k += 1;
            }
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let late = gpu_frame(k, plan, 1_400 * US, Some(1_600 * US), 1);
            assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
            let up = controller.reserve_ns();
            let remembered = memory(&controller);
            clean_gpu_frames(&mut controller, k + 1, FAST, 1_400 * US);
            (plan.margin_ns, up, controller.reserve_ns(), remembered)
        };
        // Frame 2 of the key: E = 100 us steps to 200 us, and descends.
        let (before, up, after, remembered) = miss_after(0, false);
        assert_eq!(before, Some(signed(100 * US)));
        assert_eq!(up, Some(signed(200 * US)), "the young miss steps E up");
        assert_eq!(remembered, (None, 1), "not remembered, counted young");
        assert_eq!(after, Some(signed(150 * US)), "the fast descent goes on");
        // The window full (600 frames, five fast steps to -150 us).
        let (before, up, after, remembered) = miss_after(LEAD_WINDOW, false);
        assert_eq!(before, Some(-signed(150 * US)));
        assert_eq!(up, Some(-signed(50 * US)));
        assert_eq!(remembered.1, 0, "not a young miss");
        assert!(remembered.0.is_some(), "remembered");
        assert_eq!(after, up, "the descent is over");
        // The same full window started over: the miss is young again.
        let (before, up, after, remembered) = miss_after(LEAD_WINDOW, true);
        assert_eq!(before, Some(-signed(150 * US)), "E stayed");
        assert_eq!(up, Some(-signed(50 * US)));
        assert_eq!(remembered, (None, 1), "young after the restart");
        assert_eq!(after, Some(-signed(100 * US)), "the fast descent goes on");
    }

    /// The lead window is young up to its 600th frame read: a miss on the
    /// 599th steps E up and is not remembered, and a frame in flight
    /// planned with the old E that misses on the 600th is answered already:
    /// it ends neither the fast descent nor counts as young. A miss on the
    /// 600th frame of a full window is remembered (the positive control).
    #[test]
    fn the_lead_window_is_young_to_its_600th_frame() {
        let run = |clean: u64, in_flight: bool| {
            // end_lead_panel reads one frame: `clean` more make the window
            // 1 + clean frames old at the miss.
            let (mut controller, k) = end_lead_panel();
            let k = clean_gpu_frames(&mut controller, k, clean, 1_400 * US);
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let late = |k| gpu_frame(k, plan, 1_400 * US, Some(1_600 * US), 1);
            assert_eq!(controller.observe(&late(k), Some(0)), Landing::ReserveMiss);
            let mut k = k + 1;
            if in_flight {
                assert_eq!(controller.observe(&late(k), Some(0)), Landing::ReserveMiss);
                k += 1;
            }
            let up = controller.reserve_ns();
            let remembered = memory(&controller);
            let steps_up = counts(&controller).steps_up;
            clean_gpu_frames(&mut controller, k, FAST, 1_400 * US);
            (up, remembered, steps_up, controller.reserve_ns())
        };
        let young = LEAD_WINDOW - 2;
        // 598 clean frames: four steps down, E from 100 to -100 us.
        let (up, remembered, steps_up, after) = run(young, true);
        assert_eq!(up, Some(0), "one step up for both misses");
        assert_eq!((remembered, steps_up), ((None, 1), 1), "young, once");
        assert_eq!(after, Some(-signed(50 * US)), "the fast descent goes on");
        let (up, remembered, _, after) = run(young + 1, false);
        assert_eq!(up, Some(0));
        assert_eq!(remembered.1, 0, "the 600th frame is not young");
        assert!(remembered.0.is_some());
        assert_eq!(after, up, "the descent is over");
    }

    /// A phase learned on late frames is moved by two frames landing a
    /// refresh before it (see `lateness`), and the lead window starts over
    /// with it: a miss after a full window is then young. Without the move,
    /// the same miss is remembered (the positive control).
    #[test]
    fn a_phase_moved_early_starts_the_lead_window_over() {
        let run = |moved: bool| {
            let mut controller = ReserveController::new();
            controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120));
            // The first frame lands a refresh late; read with a depth of 1,
            // it starts the phase there.
            let first = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a plan");
            let landing = controller.observe(&gpu_frame(0, first, 0, Some(1_400 * US), 1), Some(1));
            assert_eq!(landing, Landing::Clean);
            let mut k = 1;
            let mut frames = |controller: &mut ReserveController, n: u64, refreshes: u64| {
                for _ in 0..n {
                    let plan = controller
                        .schedule(Some(prediction(1_400 * US)), false, None)
                        .expect("a key");
                    let frame = gpu_frame(k, plan, 1_400 * US, Some(1_400 * US), refreshes);
                    assert_eq!(controller.observe(&frame, Some(1)), Landing::Clean);
                    k += 1;
                }
            };
            frames(&mut controller, LEAD_WINDOW, 1);
            // Two frames a refresh earlier: the second moves the phase.
            let earlier = u64::from(!moved);
            frames(&mut controller, 2, earlier);
            let refreshes = earlier + 1;
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let late = gpu_frame(k, plan, 1_400 * US, Some(1_700 * US), refreshes);
            assert_eq!(controller.observe(&late, Some(1)), Landing::ReserveMiss);
            memory(&controller)
        };
        assert_eq!(run(true), (None, 1), "young after the move");
        let control = run(false);
        assert_eq!(control.1, 0);
        assert!(control.0.is_some(), "remembered");
    }

    /// The same guard on a call-lead paced key: a miss in the first frames
    /// steps m up by the paced step and is not remembered, and m keeps
    /// descending at the fast rate; after a full window it is remembered.
    #[test]
    fn a_call_lead_keys_young_miss_is_not_remembered() {
        let miss_after = |clean: u64| {
            let mut controller = ReserveController::new();
            controller.follow_paced(PANEL, Duration::from_nanos(T75));
            let mut k = 0;
            while k < clean {
                let m = controller.reserve_ns().expect("a key");
                let landing = controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
                assert_eq!(landing, Landing::Clean);
                k += 1;
            }
            let m = controller.reserve_ns().expect("a key");
            assert_eq!(
                controller.observe(&paced_frame(k, m, signed(200 * US), 1), Some(0)),
                Landing::ReserveMiss
            );
            let up = controller.reserve_ns().expect("a key");
            let remembered = memory(&controller);
            for i in 1..=FAST {
                let m = controller.reserve_ns().expect("a key");
                controller.observe(&paced_frame(k + i, m, signed(20 * US), 0), Some(0));
            }
            (m, up, controller.reserve_ns().expect("a key"), remembered)
        };
        // max(m + 0.25 ms, 1.25 m), as any paced miss.
        let step = |m: i64| signed_nanos(RESERVE_STEP_UP).max(m / 4);
        // After one clean frame (the phase is learned on it): m at its
        // 1.5 ms start, stepped to 1.875 ms.
        let (m, up, after, remembered) = miss_after(1);
        assert_eq!(m, signed_nanos(PACED_RESERVE_START));
        assert_eq!(up, m + step(m));
        assert_eq!(remembered, (None, 1));
        assert_eq!(after, up - signed_nanos(RESERVE_STEP_DOWN), "a fast step");
        // After a full window m has taken five fast steps, to 1.25 ms.
        let (m, up, after, remembered) = miss_after(LEAD_WINDOW);
        assert_eq!(m, signed(1_250 * US));
        assert_eq!(up, m + step(m));
        assert_eq!(remembered.1, 0);
        assert!(remembered.0.is_some());
        assert_eq!(after, up, "the descent is over");
    }

    /// F-244's anti-windup: on an end-lead key E never steps down below the
    /// call minimum less the median of the newest eight G-times at the
    /// latest plan, so the median frame is never planned under the minimum
    /// by a step down. With a 0.9 ms G-time, E descends from its 0.6 ms
    /// anchor to 500 - 900 = -400 us and stays there, and no frame is held.
    /// A 1.2 ms prediction over the same 0.9 ms median moves the floor
    /// nothing (it is the median's); when the G-time rises to 1.2 ms the
    /// floor follows it down; when the median falls back, the floor rises
    /// over E and E stays, though frames still count (their 1.2 ms
    /// prediction keeps them off the minimum): a step down never raises it.
    #[test]
    fn e_never_steps_below_the_call_minimum_less_the_recent_g_time() {
        let mut controller = ReserveController::new();
        controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120));
        let first = controller
            .schedule(Some(prediction(900 * US)), false, None)
            .expect("a plan");
        controller.observe(&gpu_frame(0, first, 0, Some(900 * US), 0), Some(0));
        let k = clean_gpu_frames(&mut controller, 1, 40 * FAST, 900 * US);
        assert_eq!(controller.reserve_ns(), Some(-signed(400 * US)));
        assert_eq!(
            counts(&controller).frames_held,
            1,
            "the cold first frame only"
        );
        // A 1.2 ms prediction over a 0.9 ms median.
        let tail = |controller: &mut ReserveController, k: u64, n: u64| {
            let tail = GpuPrediction {
                predicted_ns: 1_200 * US,
                recent_median_ns: 900 * US,
            };
            for i in 0..n {
                let plan = controller.schedule(Some(tail), false, None).expect("a key");
                let frame = gpu_frame(k + i, plan, 1_200 * US, Some(1_200 * US), 0);
                assert_eq!(controller.observe(&frame, Some(0)), Landing::Clean);
            }
            k + n
        };
        let k = tail(&mut controller, k, 10 * FAST);
        assert_eq!(
            controller.reserve_ns(),
            Some(-signed(400 * US)),
            "the median's floor"
        );
        let k = clean_gpu_frames(&mut controller, k, 10 * FAST, 1_200 * US);
        assert_eq!(controller.reserve_ns(), Some(-signed(700 * US)));
        let held = counts(&controller).frames_held;
        tail(&mut controller, k, 10 * FAST);
        assert_eq!(counts(&controller).frames_held, held, "they count");
        assert_eq!(
            controller.reserve_ns(),
            Some(-signed(700 * US)),
            "never raised"
        );
        assert_eq!(counts(&controller).steps_up, 0);
    }

    /// A restart (the key followed again) forgets the stored G-time median
    /// with the rest of the key's learning: frames read before the next
    /// warm plan step E down with no anti-windup floor, not with the old
    /// one. Through the pacer no such frame counts (every frame before the
    /// first warm plan is held), so this is the controller's own contract.
    #[test]
    fn a_restart_forgets_the_stored_g_time_median() {
        let mut controller = ReserveController::new();
        controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120));
        let first = controller
            .schedule(Some(prediction(900 * US)), false, None)
            .expect("a plan");
        controller.observe(&gpu_frame(0, first, 0, Some(900 * US), 0), Some(0));
        let k = clean_gpu_frames(&mut controller, 1, 40 * FAST, 900 * US);
        let e = controller.reserve_ns().expect("a key");
        assert_eq!(e, -signed(400 * US), "at the floor");
        assert!(controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
        let plan = Scheduled {
            lead_ns: e + signed(900 * US),
            margin_ns: Some(e),
            held: false,
            held_at_minimum: false,
        };
        for i in 0..2 * FAST {
            let frame = gpu_frame(k + i, plan, 900 * US, Some(900 * US), 0);
            assert_eq!(controller.observe(&frame, Some(0)), Landing::Clean);
        }
        assert!(controller.reserve_ns().expect("a key") < e, "no floor");
    }

    /// F-281: the end-lead judge compares a late frame's GPU end lead with
    /// the k-th least clean one of the lead window. With E held at 0 a
    /// frame's GPU end leads by 1.5 ms less its G-time: clean frames whose
    /// GPU ran 0.4 ms long (deep ones) lead by -300 us and the rest by
    /// 100 us. Each case starts the lead window over, at rank 1 too.
    /// - A late frame leading by -100 us is the compositor's at ranks 1 to
    ///   5 and E's at rank 6 beside five deep frames, whether they fell in
    ///   one block or one in each.
    /// - Eight distinct deep leads, -300 to -230 us, noted out of order:
    ///   one leading by -235 us is E's at rank 8 (the storage's edge) and
    ///   the compositor's at rank 7; one leading by -225 us is the
    ///   compositor's at rank 8.
    /// - With fewer clean leads than the rank in the window, the least is
    ///   the reference, within one block and across two (frames with no
    ///   G-time note no lead).
    /// - The window ages at a rank above 1 too: six deep frames in its
    ///   first block are gone 600 frames on, and six in the block that then
    ///   takes that block's place count.
    #[test]
    fn the_judge_compares_with_the_kth_least_clean_lead() {
        let judged = |rank: u8, clean: u64, gpu: &dyn Fn(u64) -> Option<u64>, late: u64| {
            let (mut controller, mut k) = end_lead_panel();
            let other = if rank == JUDGE_RANK_MAX {
                1
            } else {
                JUDGE_RANK_MAX
            };
            controller.set_judge_rank(other);
            controller.set_judge_rank(rank);
            assert_eq!(controller.judge_rank(), rank);
            let frame = |controller: &mut ReserveController, k: u64, gpu, refreshes| {
                let plan = controller
                    .schedule(Some(prediction(1_400 * US)), false, Some(0))
                    .expect("a key");
                gpu_frame(k, plan, 1_400 * US, gpu, refreshes)
            };
            for i in 0..clean {
                let clean = frame(&mut controller, k, gpu(i), 0);
                assert_eq!(controller.observe(&clean, Some(0)), Landing::Clean);
                k += 1;
            }
            let late = frame(&mut controller, k, Some(late), 1);
            controller.observe(&late, Some(0))
        };
        let landing = |rank: u8, clean: u64, deep: &dyn Fn(u64) -> bool| {
            let gpu = |i| Some(if deep(i) { 1_800 * US } else { 1_400 * US });
            judged(rank, clean, &gpu, 1_600 * US)
        };
        // 599 frames keep every block of the window; one deep frame in each.
        let spread = |i: u64| i % u64::from(LEAD_BLOCK_FRAMES) == 60;
        let together = |i: u64| (300..305).contains(&i);
        for rank in [1, 5] {
            assert_eq!(
                landing(rank, 599, &spread),
                Landing::CompositorMiss,
                "{rank}"
            );
        }
        assert_eq!(landing(6, 599, &spread), Landing::ReserveMiss);
        assert_eq!(landing(5, 599, &together), Landing::CompositorMiss);
        assert_eq!(landing(6, 599, &together), Landing::ReserveMiss);

        // Frames 300 to 307 lead by -300 + 10 j us, j in this order.
        let order = [3, 7, 0, 5, 1, 6, 2, 4];
        let distinct = |i: u64| {
            let j = usize::try_from(i.wrapping_sub(300))
                .ok()
                .and_then(|at| order.get(at));
            Some(j.map_or(1_400 * US, |&j| (1_800 - 10 * j) * US))
        };
        assert_eq!(
            judged(8, 599, &distinct, 1_735 * US),
            Landing::ReserveMiss,
            "below the eighth"
        );
        assert_eq!(
            judged(7, 599, &distinct, 1_735 * US),
            Landing::CompositorMiss,
            "at or above the seventh"
        );
        assert_eq!(
            judged(8, 599, &distinct, 1_725 * US),
            Landing::CompositorMiss,
            "at or above the eighth"
        );

        assert_eq!(
            landing(6, 3, &|_| true),
            Landing::CompositorMiss,
            "fewer than six"
        );
        assert_eq!(landing(6, 3, &|_| false), Landing::ReserveMiss);
        assert_eq!(
            landing(6, 3, &|i| i == 0),
            Landing::CompositorMiss,
            "the least of three in one block"
        );
        let two_blocks = |i: u64| match i {
            0 => Some(1_800 * US),
            1..=129 => None,
            _ => Some(1_400 * US),
        };
        assert_eq!(
            judged(6, 132, &two_blocks, 1_600 * US),
            Landing::CompositorMiss,
            "the least of three across two blocks"
        );

        let first = |i: u64| (10..16).contains(&i);
        assert_eq!(landing(6, 720, &first), Landing::ReserveMiss, "aged out");
        assert_eq!(
            landing(6, 720, &|i| first(i) || (610..616).contains(&i)),
            Landing::CompositorMiss,
            "the block that took the first one's place"
        );
    }

    /// The judge rank is clamped to 1 to [`JUDGE_RANK_MAX`] and set on the
    /// end-lead keys only (a call-lead key keeps the least); an end-lead
    /// key followed after it is set takes it. A new rank starts each
    /// end-lead key's lead window over, so the next miss is young; setting
    /// the same rank again keeps the window.
    #[test]
    fn a_new_judge_rank_starts_the_lead_window_over() {
        let mut controller = ReserveController::new();
        controller.set_judge_rank(0);
        assert_eq!(controller.judge_rank(), 1);
        controller.set_judge_rank(u8::MAX);
        assert_eq!(controller.judge_rank(), JUDGE_RANK_MAX);
        controller.follow_paced(PANEL, Duration::from_nanos(T75));
        controller.set_judge_rank(6);
        let call_lead = controller
            .entries
            .iter()
            .flatten()
            .find(|entry| !entry.end_lead);
        assert_eq!(call_lead.map(|entry| entry.judge_rank), Some(1));
        assert!(!controller.follow_end_lead(PANEL_END, Duration::from_nanos(T120)));
        let end_lead = controller
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.end_lead);
        assert_eq!(
            end_lead.map(|entry| entry.judge_rank),
            Some(6),
            "followed after the rank was set"
        );

        let young_after = |again: u8| {
            let (mut controller, k) = end_lead_panel();
            let k = clean_gpu_frames(&mut controller, k, LEAD_WINDOW, 1_400 * US);
            controller.set_judge_rank(again);
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let late = gpu_frame(k, plan, 1_400 * US, Some(1_600 * US), 1);
            assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
            memory(&controller).1
        };
        assert_eq!(young_after(6), 1, "a new rank: young");
        assert_eq!(young_after(1), 0, "the same rank: not young");
    }

    /// A GPU miss of a frame called at the ceiling (a GPU event holds frames
    /// there) keeps the phase, an overrun's or an unknown G-time's; any
    /// other miss there forgets it, as on the call-lead keys (the positive
    /// control: a compositor miss, its GPU end lead above the recent clean
    /// ones).
    #[test]
    fn a_gpu_miss_at_the_ceiling_keeps_the_phase() {
        let ceiling = |gpu: Option<u64>| {
            let (mut controller, k) = end_lead_panel();
            let k = clean_gpu_frames(&mut controller, k, 10, 1_400 * US);
            let held = Scheduled {
                lead_ns: signed(T120 * 3 / 4),
                margin_ns: Some(signed(100 * US)),
                held: false,
                held_at_minimum: false,
            };
            let late = gpu_frame(k, held, 1_400 * US, gpu, 1);
            let landing = controller.observe(&late, Some(0));
            let phase = controller.entries[0].and_then(|entry| entry.phase_ns);
            (landing, phase.is_some())
        };
        assert_eq!(ceiling(Some(9 * MS)), (Landing::GpuMiss, true));
        assert_eq!(ceiling(None), (Landing::GpuMiss, true));
        assert_eq!(ceiling(Some(1_400 * US)), (Landing::CompositorMiss, false));
    }

    /// A paced key with a full lead window of clean frames, each call back
    /// 20 us after its instant (lead m − 20 us): the next frame index.
    fn mature_paced(controller: &mut ReserveController) -> u64 {
        controller.follow_paced(PANEL, Duration::from_nanos(T75));
        for k in 0..LEAD_WINDOW {
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
        }
        LEAD_WINDOW
    }

    /// F-303: the pacer's floor moved, so the leads read at the old depth
    /// go; the window keeps its age, but is thin. A clean frame whose call
    /// came back 0.2 ms after its instant (in the slack) set the window's
    /// least lead; after the move a frame a refresh late whose call came
    /// back 0.1 ms after has no clean lead to be the compositor's against,
    /// so it is m's: m steps up, but the miss leaves no 10-minute memory
    /// and the fast descent goes on. Without the move, the same frame reads
    /// as the compositor's.
    #[test]
    fn a_floor_move_clears_the_leads_and_a_thin_window_remembers_no_miss() {
        let read = |moved: bool| {
            let mut controller = ReserveController::new();
            let k = mature_paced(&mut controller);
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(200 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
            if moved {
                controller.floor_moved();
            }
            let landing = controller.observe(&paced_frame(k + 1, m, signed(100 * US), 1), Some(0));
            let up = controller.reserve_ns().expect("a key") - m;
            (landing, memory(&controller), counts(&controller), up)
        };
        let (landing, (remembered, young), counts, up) = read(true);
        assert_eq!(landing, Landing::ReserveMiss);
        assert!(up > 0, "m steps up");
        assert_eq!(remembered, None, "thin: not remembered");
        assert_eq!((young, counts.thin_misses), (0, 1));
        let (landing, (remembered, _), _, up) = read(false);
        assert_eq!(landing, Landing::CompositorMiss);
        assert_eq!((remembered, up), (None, 0));
    }

    /// F-303: the window stays thin until [`THIN_LEADS_PER_RANK`] clean
    /// leads per judge rank have joined it after a clear. With one fewer, a
    /// miss is not remembered; with that many, it is.
    #[test]
    fn a_thin_window_remembers_again_after_five_clean_leads_per_rank() {
        let after = |clean: u64| {
            let mut controller = ReserveController::new();
            let k = mature_paced(&mut controller);
            controller.floor_moved();
            let m = controller.reserve_ns().expect("a key");
            for i in 0..clean {
                let landing =
                    controller.observe(&paced_frame(k + i, m, signed(20 * US), 0), Some(0));
                assert_eq!(landing, Landing::Clean);
            }
            let late = paced_frame(k + clean, m, signed(100 * US), 1);
            assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
            (memory(&controller).0, counts(&controller).thin_misses)
        };
        let rank = u64::from(THIN_LEADS_PER_RANK);
        assert_eq!(after(rank - 1), (None, 1));
        assert!(after(rank).0.is_some(), "remembered");
        assert_eq!(after(rank).1, 0);
    }

    /// F-805: a floor lowered below the pacer's lowest keeps the judge's
    /// reference. The same frame as in the floor move's test (a refresh
    /// late, its call back 0.1 ms after its instant, against a least clean
    /// lead back 0.2 ms after) reads as the compositor's after
    /// [`ReserveController::floor_lowered`], and m stays; after
    /// [`ReserveController::floor_moved`] it is m's, and m steps up.
    #[test]
    fn a_lowered_floor_judges_against_the_reference_before_it() {
        let read = |lowered: bool| {
            let mut controller = ReserveController::new();
            let k = mature_paced(&mut controller);
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(200 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
            if lowered {
                controller.floor_lowered();
                assert!(controller.lowered_lead().is_some());
            } else {
                controller.floor_moved();
                assert_eq!(controller.lowered_lead(), None);
            }
            let landing = controller.observe(&paced_frame(k + 1, m, signed(100 * US), 1), Some(0));
            (landing, controller.reserve_ns().expect("a key") - m)
        };
        assert_eq!(read(true), (Landing::CompositorMiss, 0));
        let (landing, up) = read(false);
        assert_eq!(landing, Landing::ReserveMiss);
        assert!(up > 0, "m steps up");
    }

    /// F-805: the reference kept at a lowered floor caps the window's own
    /// while the window is thin, not only while it is empty. After the
    /// lowering, a clean lead joins with its call back 0.05 ms after its
    /// instant: alone, it would be the reference, and the frame back 0.1 ms
    /// after would be m's; capped, it is the compositor's. Once
    /// [`THIN_LEADS_PER_RANK`] times the rank have joined, the window's own
    /// reference is the judge's again, and a proven miss ends the cap at
    /// once.
    #[test]
    fn a_lowered_reference_caps_a_thin_window() {
        let read = |joined: u64, proven: bool| {
            let mut controller = ReserveController::new();
            let k = mature_paced(&mut controller);
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(200 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
            controller.floor_lowered();
            let mut k = k + 1;
            for _ in 0..joined {
                let m = controller.reserve_ns().expect("a key");
                let landing = controller.observe(&paced_frame(k, m, signed(50 * US), 0), Some(0));
                assert_eq!(landing, Landing::Clean);
                k += 1;
            }
            if proven {
                controller.proven_miss(None, BASE + k * T75);
                assert_eq!(controller.lowered_lead(), None, "a proven miss ends it");
            }
            let m = controller.reserve_ns().expect("a key");
            controller.observe(&paced_frame(k, m, signed(100 * US), 1), Some(0))
        };
        let thin = u64::from(THIN_LEADS_PER_RANK);
        assert_eq!(read(1, false), Landing::CompositorMiss, "one lead: capped");
        assert_eq!(
            read(thin - 1, false),
            Landing::CompositorMiss,
            "thin: capped"
        );
        assert_eq!(read(thin, false), Landing::ReserveMiss, "no longer thin");
        assert_eq!(read(0, true), Landing::ReserveMiss, "proven: no reference");
    }

    /// F-805: the reference kept at a lowered floor ends with the window it
    /// caps. A second lowering keeps it (the window it reads is the empty
    /// one the first left, capped by it), a later floor move ends it (its
    /// frame a refresh late is m's again), and so does a judge rank change
    /// on an end-lead key, which starts its lead window over. A lowering
    /// with no clean lead in the window keeps none.
    #[test]
    fn a_kept_reference_ends_with_its_window() {
        let read = |then: fn(&mut ReserveController)| {
            let mut controller = ReserveController::new();
            let k = mature_paced(&mut controller);
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k, m, signed(200 * US), 0), Some(0));
            assert_eq!(landing, Landing::Clean);
            controller.floor_lowered();
            then(&mut controller);
            let kept = controller.lowered_lead().is_some();
            let m = controller.reserve_ns().expect("a key");
            let landing = controller.observe(&paced_frame(k + 1, m, signed(100 * US), 1), Some(0));
            (kept, landing)
        };
        assert_eq!(read(|_| {}), (true, Landing::CompositorMiss), "kept");
        assert_eq!(
            read(ReserveController::floor_lowered),
            (true, Landing::CompositorMiss),
            "lowered again"
        );
        assert_eq!(
            read(ReserveController::floor_moved),
            (false, Landing::ReserveMiss),
            "moved"
        );

        let (mut controller, k) = end_lead_panel();
        clean_gpu_frames(&mut controller, k, LEAD_WINDOW, 1_400 * US);
        controller.floor_lowered();
        assert!(controller.lowered_lead().is_some(), "an end-lead key's");
        controller.set_judge_rank(6);
        assert_eq!(controller.lowered_lead(), None, "a rank change");

        let mut controller = ReserveController::new();
        mature_paced(&mut controller);
        controller.floor_moved();
        controller.floor_lowered();
        assert_eq!(controller.lowered_lead(), None, "no clean lead");
    }

    /// F-303 with F-281's rank: on an end-lead key judged at rank 6 (the
    /// DELL's), a window is thin until 5 × 6 = 30 clean leads have joined it
    /// again after a floor move. A thin miss steps E up but leaves no memory
    /// and does not end the fast descent: E steps down again within the
    /// fast run's clean frames, where after a remembered miss it does not.
    #[test]
    fn a_thin_end_lead_window_needs_five_clean_leads_per_rank() {
        let after = |clean: u64| {
            let (mut controller, k) = end_lead_panel();
            controller.set_judge_rank(6);
            let k = clean_gpu_frames(&mut controller, k, LEAD_WINDOW, 1_400 * US);
            controller.floor_moved();
            let k = clean_gpu_frames(&mut controller, k, clean, 1_400 * US);
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let late = gpu_frame(k, plan, 1_400 * US, Some(1_600 * US), 1);
            assert_eq!(controller.observe(&late, Some(0)), Landing::ReserveMiss);
            let thin = (memory(&controller).0, counts(&controller).thin_misses);
            let down = counts(&controller).steps_down;
            clean_gpu_frames(&mut controller, k + 1, FAST, 1_400 * US);
            (thin, counts(&controller).steps_down - down)
        };
        let leads = u64::from(THIN_LEADS_PER_RANK) * 6;
        let (thin, down) = after(leads - 1);
        assert_eq!(thin, (None, 1));
        assert!(down > 0, "the fast descent goes on");
        let ((memory, thin), down) = after(leads);
        assert!(memory.is_some(), "remembered");
        assert_eq!((thin, down), (0, 0));
    }

    /// F-303: a clean call-lead frame whose call came back past the slack
    /// landed by luck; its lead is no reference. A frame a refresh late
    /// whose call came back 0.1 ms after its instant is m's against the
    /// window's on-time leads, not the compositor's against the late call's.
    #[test]
    fn a_late_calls_clean_frame_sets_no_lead() {
        let mut controller = ReserveController::new();
        let k = mature_paced(&mut controller);
        let m = controller.reserve_ns().expect("a key");
        let late = signed(nanos(PACED_CALL_SLACK) + 50 * US);
        let landing = controller.observe(&paced_frame(k, m, late, 0), Some(0));
        assert_eq!(landing, Landing::Clean);
        let landing = controller.observe(&paced_frame(k + 1, m, signed(100 * US), 1), Some(0));
        assert_eq!(landing, Landing::ReserveMiss);
        // A call back inside the slack still sets the least lead.
        let mut controller = ReserveController::new();
        let k = mature_paced(&mut controller);
        let m = controller.reserve_ns().expect("a key");
        let inside = signed(nanos(PACED_CALL_SLACK));
        controller.observe(&paced_frame(k, m, inside, 0), Some(0));
        let landing = controller.observe(&paced_frame(k + 1, m, signed(100 * US), 1), Some(0));
        assert_eq!(landing, Landing::CompositorMiss);
    }

    /// F-303: the late-call filter is the call-lead keys' only. An end-lead
    /// key's lead is its GPU end, which a late call does not make lucky:
    /// clean frames whose calls came back past the slack still set the
    /// least GPU end lead, and a frame a refresh late whose GPU ended as
    /// early is the compositor's.
    #[test]
    fn an_end_lead_keys_late_call_still_sets_its_lead() {
        let (mut controller, k) = end_lead_panel();
        let slack = nanos(PACED_CALL_SLACK);
        for i in 0..10 {
            let plan = controller
                .schedule(Some(prediction(1_400 * US)), false, None)
                .expect("a key");
            let mut frame = gpu_frame(k + i, plan, 1_400 * US, Some(1_400 * US), 0);
            frame.present_returned_ns = frame.deadline_ns + slack + 50 * US;
            assert_eq!(controller.observe(&frame, Some(0)), Landing::Clean);
        }
        let later_call = Scheduled {
            lead_ns: signed(1_000 * US),
            margin_ns: Some(signed(100 * US)),
            held: false,
            held_at_minimum: false,
        };
        let frame = gpu_frame(k + 10, later_call, 900 * US, Some(900 * US), 1);
        assert_eq!(controller.observe(&frame, Some(0)), Landing::CompositorMiss);
    }

    /// F-303 on an end-lead key: a proven miss steps E by
    /// [`PACED_MARGIN_STEP_UP`], remembered, and the leads go; a held
    /// descent steps E down nothing where the same clean frames step it
    /// down when not held.
    #[test]
    fn an_end_lead_keys_proven_miss_and_held_descent() {
        let (mut controller, k) = end_lead_panel();
        let k = clean_gpu_frames(&mut controller, k, 10, 1_400 * US);
        let e = controller.reserve_ns().expect("E");
        controller.proven_miss(Some(e), BASE + k * T120);
        assert_eq!(
            controller.reserve_ns(),
            Some(e + signed_nanos(PACED_MARGIN_STEP_UP))
        );
        assert_eq!(memory(&controller), (Some(duration_of(e)), 0));
        assert_eq!(counts(&controller).proven_misses, 1);

        let descend = |held: bool| {
            let (mut controller, k) = end_lead_panel();
            controller.hold_descent(held);
            clean_gpu_frames(&mut controller, k, 600, 1_400 * US);
            counts(&controller).steps_down
        };
        assert_eq!(descend(true), 0);
        assert!(descend(false) > 0);
    }

    /// F-303: a miss the pacer proved with a frame at the ceiling steps m
    /// up as any reserve miss, and is remembered and ends the fast descent
    /// even in the young window's first frames; the window's leads go and
    /// its age stays. With no reserve to step from (the readings' lead was
    /// not the learned one) only the leads go.
    #[test]
    fn a_proven_miss_is_remembered_however_young_the_window() {
        let mut controller = ReserveController::new();
        controller.follow_paced(PANEL, Duration::from_nanos(T75));
        let mut k = 0;
        for _ in 0..10 {
            let m = controller.reserve_ns().expect("a key");
            controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
            k += 1;
        }
        let m = controller.reserve_ns().expect("a key");
        controller.proven_miss(Some(m), BASE + k * T75);
        let up = controller.reserve_ns().expect("a key");
        assert_eq!(up, m + signed_nanos(RESERVE_STEP_UP).max(m / 4));
        assert_eq!(memory(&controller), (Some(duration_of(m)), 0));
        let counts = counts(&controller);
        assert_eq!((counts.proven_misses, counts.reserve_misses), (1, 1));
        // The leads went: a frame a refresh late at the new m is m's.
        let landing = controller.observe(&paced_frame(k, up, signed(20 * US), 1), Some(0));
        assert_eq!(landing, Landing::ReserveMiss);
        // The fast descent is over: 120 clean frames step nothing.
        for i in 1..=FAST {
            let m = controller.reserve_ns().expect("a key");
            controller.observe(&paced_frame(k + i, m, signed(20 * US), 0), Some(0));
        }
        assert_eq!(counts_steps_down(&controller), 0);
        // No reserve given: nothing steps, nothing is remembered.
        let mut controller = ReserveController::new();
        let k = mature_paced(&mut controller);
        let m = controller.reserve_ns().expect("a key");
        controller.proven_miss(None, BASE + k * T75);
        assert_eq!(controller.reserve_ns(), Some(m));
        assert_eq!(memory(&controller).0, None);
        let landing = controller.observe(&paced_frame(k, m, signed(20 * US), 1), Some(0));
        assert_eq!(landing, Landing::ReserveMiss, "the leads went");
    }

    fn counts_steps_down(controller: &ReserveController) -> u64 {
        counts(controller).steps_down
    }

    /// F-303: while the pacer holds the descent, clean frames step nothing
    /// and do not count toward the next step; let go, the count goes on
    /// from where it was.
    #[test]
    fn a_held_descent_steps_nothing_and_counts_nothing() {
        let mut controller = ReserveController::new();
        controller.follow_paced(PANEL, Duration::from_nanos(T75));
        let mut k = 0;
        let mut clean = |controller: &mut ReserveController, n: u64| {
            for _ in 0..n {
                let m = controller.reserve_ns().expect("a key");
                controller.observe(&paced_frame(k, m, signed(20 * US), 0), Some(0));
                k += 1;
            }
        };
        clean(&mut controller, FAST - 1);
        assert_eq!(counts_steps_down(&controller), 0);
        controller.hold_descent(true);
        clean(&mut controller, 3 * FAST);
        assert_eq!(counts_steps_down(&controller), 0, "held");
        controller.hold_descent(false);
        clean(&mut controller, 1);
        assert_eq!(counts_steps_down(&controller), 1, "the 120th clean frame");
    }

    /// A key keeps the glass depth last learned on it (F-667), apart from
    /// its entry, at the period it was learned at: learned again, the newer
    /// depth and period; at another period, or on a key never learned,
    /// none; past [`RESERVE_KEYS`] keys the one learned least recently is
    /// the one forgotten.
    #[test]
    fn a_key_keeps_the_glass_depth_last_learned() {
        let mut controller = ReserveController::new();
        let key = |display| ReserveKey { display, ..PANEL };
        let (t, t_60) = (8_333_333, 16_666_667);
        assert_eq!(controller.depth(PANEL, t), None);
        controller.learn_depth(PANEL, t, 2);
        controller.learn_depth(key(2), t, 1);
        controller.learn_depth(PANEL, t, 3);
        assert_eq!(
            (controller.depth(PANEL, t), controller.depth(key(2), t)),
            (Some(3), Some(1))
        );
        assert_eq!(controller.depth(key(3), t), None);
        // Learned at one period, it is not taken at another; within 1/1024
        // of it, the same rate.
        assert_eq!(controller.depth(PANEL, t_60), None);
        assert_eq!(controller.depth(PANEL, t + t / 2048), Some(3));
        assert_eq!(controller.depth(PANEL, t + t / 512), None);
        controller.follow(PANEL, Duration::from_nanos(t), None);
        assert_eq!(controller.depth(PANEL, t), Some(3), "kept by a follow");
        // Six more keys fill the table; a ninth replaces the one learned
        // least recently: the display-2 key (the panel was learned again).
        for display in 3..=8 {
            controller.learn_depth(key(display), t, 1);
        }
        assert_eq!(controller.depth(PANEL, t), Some(3));
        controller.learn_depth(key(9), t, 2);
        assert_eq!(
            (
                controller.depth(PANEL, t),
                controller.depth(key(2), t),
                controller.depth(key(9), t)
            ),
            (Some(3), None, Some(2))
        );
        // Learned again at another period, the key's one slot holds that
        // period's depth only (no new slot).
        controller.learn_depth(PANEL, t_60, 1);
        assert_eq!(
            (controller.depth(PANEL, t), controller.depth(PANEL, t_60)),
            (None, Some(1))
        );
        assert_eq!(controller.depth(key(3), t), Some(1), "no key forgotten");
        // Then the oldest, the display-3 key, makes room for a tenth.
        controller.learn_depth(key(10), t, 1);
        assert_eq!(controller.depth(key(3), t), None);
    }

    /// On a paced key, a frame landing half a refresh after its target does
    /// not teach the on-time phase while the phase is unknown: it returns
    /// grid lateness 0, leaves `phase_ns` unset, and subsequent late frames
    /// still read as misses until an on-grid frame sets the phase. Unpaced
    /// latch keys keep learning arbitrary target offsets.
    #[test]
    fn paced_off_grid_landing_does_not_teach_the_phase() {
        let mut controller = ReserveController::new();
        controller.follow_paced(PANEL, Duration::from_nanos(T120));
        let m = 2 * MS;
        // Half a refresh late (4.16 ms): rounds to grid 0, must NOT set phase.
        let half_off = landing(BASE, T120, 0, m, (T120 / 2 - 1_000) as i64, m + MS);
        assert_eq!(
            controller.observe_refreshes(&half_off, Some(0), 0),
            Landing::Clean
        );
        assert_eq!(
            controller.phase_ns(),
            None,
            "half-refresh landing must leave paced phase unlearned"
        );
        // Because the phase stayed unlearned, a full-refresh-late frame still
        // reads lateness 1 (grid) and steps the reserve up instead of reading Clean.
        let late_frame = landing(BASE, T120, 1, m, T120 as i64, m + 100 * US);
        assert_eq!(
            controller.observe_refreshes(&late_frame, Some(0), 1),
            Landing::ReserveMiss
        );
        assert_eq!(controller.phase_ns(), None);
        // An on-grid frame (within PHASE_TIGHT of 0 or T) learns the phase.
        let on_grid = landing(BASE, T120, 2, m, 20_000, m + MS);
        assert_eq!(
            controller.observe_refreshes(&on_grid, Some(0), 0),
            Landing::Clean
        );
        assert_eq!(controller.phase_ns(), Some(20_000));
        // After a floor change forgets the phase, a negative near-grid offset
        // (-20 us, within tight of period) still learns cleanly, while +T/2 does not.
        controller.floor_moved();
        assert_eq!(controller.phase_ns(), None);
        let half_again = landing(BASE, T120, 3, m, (T120 / 2 - 500) as i64, m + MS);
        assert_eq!(
            controller.observe_refreshes(&half_again, Some(0), 0),
            Landing::Clean
        );
        assert_eq!(controller.phase_ns(), None);
        let near_neg = landing(BASE, T120, 4, m, -20_000, m + MS);
        assert_eq!(
            controller.observe_refreshes(&near_neg, Some(0), 0),
            Landing::Clean
        );
        assert_eq!(controller.phase_ns(), Some(-20_000));
        // Boundary checks on phase_on_grid directly.
        assert!(phase_on_grid(0, T120 as i64));
        assert!(phase_on_grid(T120 as i64, T120 as i64));
        assert!(phase_on_grid(-50_000, T120 as i64));
        assert!(!phase_on_grid((T120 / 2) as i64, T120 as i64));
        assert!(!phase_on_grid(-((T120 / 2) as i64), T120 as i64));
        assert!(!phase_on_grid((T120 + T120 / 2) as i64, T120 as i64));
        assert!(!phase_on_grid(0, 0));

        // Unpaced latch keys keep learning arbitrary target offsets so the
        // scheduler leaves the ceiling once a clean frame arrives.
        let mut unpaced = ReserveController::new();
        unpaced.follow(PANEL, Duration::from_nanos(T120), None);
        let offset = 3_500_000_i64;
        let frame = landing(BASE, T120, 0, m, offset, m + MS);
        assert_eq!(unpaced.observe(&frame, Some(0)), Landing::Clean);
        assert_eq!(
            unpaced.phase_ns(),
            Some(offset),
            "unpaced key must learn its arbitrary target offset"
        );
        assert_ne!(
            unpaced.reserve_to_schedule(),
            Some(RESERVE_CEILING_CAP),
            "learned unpaced key must leave the ceiling"
        );
    }
}
