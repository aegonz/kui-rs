//! KUI v2 frame core (V1): when a window produces a frame.
//!
//! - [`FrameScheduler`]: a pure state machine. The host feeds it
//!   [`SchedulerEvent`]s and steps it once per loop iteration with one
//!   `Instant`; it answers [`Decision::Produce`], [`Decision::WaitUntil`] or
//!   [`Decision::Idle`] (ADR-047 rules 1 and 3), and for a covered window
//!   [`Decision::Ingest`], an ingest-only step (ADR-054 D7).
//! - The demand vocabulary of S03: [`Lane`], [`Activity`], [`FrameDemand`],
//!   [`ControlFlow`] and [`FrameInfo`], free of KUI types so `on_frame`
//!   keeps its shape through V2's FrameStep and V3's `Widget::mount`.
//! - [`ActivityPolicy`]: occlusion and Reduce Motion admission gates.
//! - [`VsyncSource`] and the passive [`DeadlineGrid`] fallback, which the
//!   process link thread ([`link_thread`]) polls; that thread also fires the
//!   deadlines a frame loop arms. The macOS display link lives in
//!   `vsync::macos` (`ViewDisplayLink`, macOS 14 or later), chosen by
//!   `vsync::select_source`. `vsync::macos::{host_time, view_link}`,
//!   `link_thread::cf_loop` and [`qos`] are the only modules that may relax
//!   `unsafe_code` (denied here, not forbidden).
//! - [`timings`]: the FrameTimings record types and their stamp clock.
//! - [`WakeBits`] and [`SeqWords`]: the lock-free hand-offs into a window's
//!   UI thread, its wake word and the sequence-locked link tick and fired
//!   deadline. They are written against a `sync` shim that loom replaces in
//!   `tests/loom_handoffs.rs`, which models them under every interleaving
//!   (`RUSTFLAGS="--cfg loom"`; the commands are in that file).
//! - [`PresentedRing`]: the lock-free ring Metal's presented handlers push
//!   each drawable's `presentedTime` into for the render thread, on the same
//!   shim and checked by the same models.
//! - [`ReserveController`]: the learned latch reserve m, a pure
//!   controller the render thread feeds one joined presented outcome per
//!   frame; it reads no clock and allocates nothing.
//! - [`Pacer`]: the vsync'd pacer (KUI never tears). Per frame it answers
//!   when to start, which refresh to target and when to make the present
//!   call, from the presented readings and GPU times it is fed and the time
//!   the host gives it, with its own [`ReserveController`] for the lead. By
//!   default it plans each frame from its predicted GPU end ([`PacePlan`],
//!   ADR-050), the GPU time predicted by [`GpuTimes`]. Its module docs hold
//!   the wait the host must use and the acceptance line of the host's
//!   window proof.
//!
//! The crate depends only on `serde` (the timing records derive
//! `Serialize`) and, on macOS only, `libc` (thread QoS, [`qos`]), the objc2
//! 0.6 line (`objc2`, `objc2-foundation`, `objc2-app-kit`,
//! `objc2-quartz-core`) and `raw-window-handle` 0.6 for the display link.
//! Nothing that schedules reads a clock except [`SystemClock`], the grid's
//! `start` and the link thread ([`link_thread`]). Two more reads schedule
//! nothing: [`timings::timing_epoch`] reads `Instant::now` once, for stamps
//! only; and `vsync::macos::host_time` reads `CACurrentMediaTime`
//! (`host_now_ns`) and, in `HostClock::sample`, `Instant::now`, to pair the
//! two clocks (a view-link tick compares its own timestamp with the pair's
//! to see whether it is stale). [`WorkBudget`] reads the
//! clock its owner hands it (the window loop's injected clock), and
//! schedules nothing: it tells a step's optional work whether it still
//! fits. The crate has no feature that changes scheduling. The `testing`
//! feature adds `ManualClock`, `ScriptedLink` and `LinkScript` for the T0
//! suite (`cargo test -p kui-frame`). The `metrics` feature adds, among its
//! records, `pace_counters`: the link thread's and the pace wait's timing
//! counts, taken from clock reads the code already makes.

#![deny(unsafe_code)]

mod activity;
mod budget;
mod clock;
mod cost_join;
#[cfg(feature = "testing")]
pub mod counted;
mod demand;
mod gpu_time;
mod handoff;
mod info;
mod latch;
mod lateness;
pub mod link_thread;
mod outcome;
#[cfg(feature = "metrics")]
pub mod pace_counters;
mod pacing;
mod presented;
mod presented_join;
pub mod qos;
mod reserve;
mod scheduler;
mod slot;
mod sorted_window;
mod sync;
pub mod timings;
pub mod vsync;

pub use activity::{ActivityPolicy, ActivityState, Admission};
pub use budget::WorkBudget;
#[cfg(feature = "testing")]
pub use clock::ManualClock;
pub use clock::{Clock, SystemClock};
pub use cost_join::{GpuTerm, JOIN_PENDING, JoinedCosts, RenderCost, StageCostJoin};
pub use demand::{Activity, ControlFlow, FrameDemand, Lane};
pub use gpu_time::{
    GPU_CAP_FRAMES, GPU_KNOWN_MIN, GPU_QUANTILE_PERMILLE, GPU_REF_FRAMES, GPU_RISE_FRAMES,
    GPU_TIMES, GpuPrediction, GpuTimes,
};
pub use handoff::{SeqWords, WakeBits};
pub use info::{FrameInfo, FrameKind, SlotIndex};
pub use latch::{
    HANDOFF_AND_ACQUIRE, LATCH_RESERVE, MIN_STAGE_COST_SAMPLES, REFERENCE_PERIOD,
    STAGE_COST_WINDOW, StageBudgets, StageCostEstimator, latch_point, latch_reserve,
};
pub use lateness::{
    FrameStart, LATENESS_BUCKETS, LATENESS_SUMMARIES, LatenessChange, LatenessHistogram,
    LatenessSummary, LinkLateness, LinkLatenessTracker, TickTaken, lateness_bucket,
    lateness_bucket_edge,
};
pub use outcome::{SlotOutcome, SlotOutcomeCounts};
pub use pacing::{
    FAST_FIXED_HZ, FAST_JUDGE_RANK, FLOOR_DROP_READINGS, FLOOR_RISE_READINGS, FLOOR_SLOTS,
    FLOOR_SPAN, FULL_SCREEN_RECHECK_FIRST_GAP, GLASS_SLEW_DIV, GRID_MAX_GAP_PERIODS, GRID_SAMPLES,
    GpuPrewarm, HELD_DRAWABLE_WAIT, LADDER_PROBES, LEAST_RANK_ADAPTIVE_MAX_HZ,
    LEAST_RANK_FIXED_MAX_HZ, LONE_DROP_READINGS, LONE_DROP_SPAN, LONE_GUARD_READINGS,
    LOWEST_CONFIRM_READINGS, MOVES_IN_A_ROW, PACE_MAX_SPIN, PREWARM_FIRST_GAP, PREWARM_MAX_GAP,
    PREWARM_TRIP_REPEATS, PREWARM_TRIP_SHARE, PREWARM_TRIP_SPAN, PROBE_FIRST_GAP, PaceCounts,
    PaceDecision, PaceDisplay, PacePlan, PaceReading, PaceStart, Pacer, PresentedGrid,
    RECHECK_FIRST_GAP, RECHECK_MAX_GAP, RefreshKind, UNREAD_SLOTS, UNWARMED_GPU_PRIOR, Warmth,
};
#[cfg(feature = "metrics")]
pub use pacing::{LeadCause, ReadingContext, RecheckState};
pub use presented::{PRESENTED_RING_CAPACITY, PresentedEntry, PresentedReader, PresentedRing};
pub use presented_join::{
    DEPTH_WINDOW, DisplayDepth, MAX_DEPTH, MIN_DEPTH, MIN_DEPTH_SAMPLES, PRESENTED_JOIN_CAPACITY,
    PendingPresent, PresentedJoin, refreshes_after_target,
};
pub use reserve::{
    CLEAN_FRAMES_PER_STEP_DOWN, FAST_CLEAN_FRAMES_PER_STEP_DOWN, GPU_MISS_EXCESS, GpuEndOutcome,
    JUDGE_RANK_MAX, LEAD_WINDOW_FRAMES, Landing, MIN_FLOOR_SAMPLES, MISS_MEMORY,
    OSCILLATION_STEPS_UP, PACED_CALL_SLACK, PACED_MARGIN_STEP_UP, PACED_RESERVE_MIN,
    PACED_RESERVE_START, PacePath, PresentedOutcome, RESERVE_CEILING_CAP, RESERVE_FLOOR_GUARD,
    RESERVE_KEYS, RESERVE_START, RESERVE_STEP_DOWN, RESERVE_STEP_UP, ReserveController,
    ReserveCounts, ReserveEntry, ReserveKey, ReserveReport, Scheduled, THIN_LEADS_PER_RANK,
    UNMEASURED_RESERVE_FLOOR, reserve_floor,
};
pub use scheduler::{
    COVERED_INGEST_PERIOD, Decision, FrameScheduler, InputRule, LatchPoint, PacedDue, PacedFrame,
    Presented, Produce, SchedulerConfig, SchedulerEvent, WaitCause,
};
pub use sorted_window::SortedWindow;
pub use vsync::{DeadlineGrid, LinkSink, LinkTick, VsyncKind, VsyncSource};
#[cfg(feature = "testing")]
pub use vsync::{LinkScript, ScriptedLink};
