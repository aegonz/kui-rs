//! Frame scheduling: the per-window [`SchedulerBinding`] and its registry of
//! typed frame registrations (KUI v2, ADR-047 rule 2).
//!
//! Every registration names a [`Lane`](crate::frame::Lane) and an
//! [`Activity`](crate::frame::Activity), with no default:
//! [`SchedulerBinding::on_frame`] and
//! [`MountContext::on_frame`](crate::lifecycle::MountContext::on_frame).
//!
//! [`SchedulerBinding::fire`] runs once per produce attempt, and the returned
//! [`FiredDemand`] is the slot's demand. Registering, resuming or requesting
//! wakes the host but is not demand; only a firing or an explicit lane
//! request is.
//!
//! Transitional: the window host's produce loop calls `fire` itself, but the
//! kui-test harness and legacy test pumps still fire through
//! [`SchedulerBinding::handle_begin_frame`], which drops the `FiredDemand`,
//! until they move to `fire` (demand-api Task 7 and the ticker deletion).

mod binding;
mod frame_registry;
mod redraw_signal;
mod registration;
mod ticker;
mod timer_task;

pub use binding::{PersistentHandle, SchedulerBinding, SchedulerPhase};
pub(crate) use frame_registry::frame_info_at;
pub use frame_registry::{FiredDemand, RegistrationStats};
pub use redraw_signal::RedrawSignal;
pub use registration::FrameRegistration;
pub use ticker::{Ticker, TickerBuilder, TickerProvider};
pub use timer_task::TimerTask;

/// Every frame registration names its [`Lane`](crate::frame::Lane). Leaving
/// the lane out does not compile (KUI v2 V1 exit criterion; ADR-047 rule 2).
///
/// ```compile_fail
/// use kui::frame::{Activity, ControlFlow, FrameInfo};
/// use kui::lifecycle::MountContext;
///
/// fn register(ctx: &MountContext) {
///     let _frames = ctx.on_frame(Activity::Essential, |_: &FrameInfo| ControlFlow::Continue);
/// }
/// ```
///
/// The same registration with its lane compiles:
///
/// ```no_run
/// use kui::frame::{Activity, ControlFlow, FrameInfo, Lane};
/// use kui::lifecycle::MountContext;
///
/// fn register(ctx: &MountContext) {
///     let _frames = ctx.on_frame(Lane::Paint, Activity::Essential, |_: &FrameInfo| ControlFlow::Continue);
/// }
/// ```
///
/// On the binding, too:
///
/// ```compile_fail
/// use std::sync::Arc;
/// use kui::frame::{Activity, ControlFlow, FrameInfo};
/// use kui::scheduler::SchedulerBinding;
///
/// fn register(binding: &Arc<SchedulerBinding>) {
///     let _frames = binding.on_frame(Activity::Essential, None, |_: &FrameInfo| ControlFlow::Continue);
/// }
/// ```
///
/// ```no_run
/// use std::sync::Arc;
/// use kui::frame::{Activity, ControlFlow, FrameInfo, Lane};
/// use kui::scheduler::SchedulerBinding;
///
/// fn register(binding: &Arc<SchedulerBinding>) {
///     let _frames = binding.on_frame(Lane::Paint, Activity::Essential, None, |_: &FrameInfo| ControlFlow::Continue);
/// }
/// ```
#[cfg(doctest)]
pub struct OnFrameRequiresALane;
