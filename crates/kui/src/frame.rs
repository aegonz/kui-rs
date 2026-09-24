//! Frame demand vocabulary (KUI v2, ADR-047 rule 2).
//!
//! Re-exported from `kui_frame` so apps, widgets and the host name one path.
//! Every frame registration names a [`Lane`] and an [`Activity`], with no
//! default: see [`crate::lifecycle::MountContext::on_frame`] and
//! [`crate::scheduler::SchedulerBinding::on_frame`].

pub use kui_frame::{
    Activity, ActivityState, ControlFlow, FrameDemand, FrameInfo, FrameKind, Lane, SlotIndex,
};

/// A key, unoccluded window with neither Low Power Mode nor Reduce Motion.
///
/// It is the activity state until the host reports otherwise, and
/// `kui_test::Harness`'s default. It is kui-frame's `ActivityState::ACTIVE`.
pub const FOREGROUND: ActivityState = ActivityState::ACTIVE;
