//! KUI v2 frame core (V1): when a window produces a frame.
//!
//! - [`FrameScheduler`]: a pure state machine. The host feeds it
//!   [`SchedulerEvent`]s and steps it once per loop iteration with one
//!   `Instant`; it answers [`Decision::Produce`], [`Decision::WaitUntil`] or
//!   [`Decision::Idle`] (ADR-047 rules 1 and 3).
//! - The demand vocabulary of S03: [`Lane`], [`Activity`], [`FrameDemand`],
//!   [`ControlFlow`] and [`FrameInfo`], free of KUI types so `on_frame`
//!   keeps its shape through V2's FrameStep and V3's `Widget::mount`.
//! - [`ActivityPolicy`]: ambient caps and pauses (ADR-047 O1).
//! - [`VsyncSource`] and the passive [`DeadlineGrid`] fallback, which the
//!   process link thread ([`link_thread`]) polls; that thread also fires the
//!   deadlines a frame loop arms. The macOS display links (`vsync::macos`)
//!   land in the display-link-host plan. They and the thread-QoS module are
//!   the only modules that may relax `unsafe_code` (denied here, not
//!   forbidden).
//! - [`timings`]: the FrameTimings record types and their stamp clock.
//!
//! The crate depends only on `serde` (the timing records derive
//! `Serialize`) and, on macOS only, `libc` (thread QoS, [`qos`]). Nothing
//! that schedules reads a clock except [`SystemClock`], the grid's `start`
//! and the link thread ([`link_thread`]); [`timings::timing_epoch`] reads
//! `Instant::now` once, for stamps only. It has no feature that changes
//! scheduling. The `testing` feature adds `ManualClock`, `ScriptedLink` and
//! `LinkScript` for the T0 suite (`cargo test -p kui-frame`).

#![deny(unsafe_code)]

mod activity;
mod clock;
mod demand;
mod info;
mod latch;
pub mod link_thread;
pub mod qos;
mod scheduler;
mod slot;
pub mod timings;
pub mod vsync;

pub use activity::{ActivityPolicy, ActivityState, Admission};
#[cfg(feature = "testing")]
pub use clock::ManualClock;
pub use clock::{Clock, SystemClock};
pub use demand::{Activity, ControlFlow, FrameDemand, Lane};
pub use info::{FrameInfo, FrameKind, SlotIndex};
pub use latch::{
    HANDOFF_AND_ACQUIRE, LATCH_RESERVE, MIN_STAGE_COST_SAMPLES, REFERENCE_PERIOD,
    STAGE_COST_WINDOW, StageBudgets, StageCostEstimator, latch_point, latch_reserve,
};
pub use scheduler::{
    Decision, FrameScheduler, InputRule, Presented, Produce, SchedulerConfig, SchedulerEvent,
};
pub use vsync::{DeadlineGrid, LinkSink, LinkTick, VsyncKind, VsyncSource};
#[cfg(feature = "testing")]
pub use vsync::{LinkScript, ScriptedLink};
