//! Frame demand vocabulary (KUI v2, ADR-047 rule 2).
//!
//! Re-exported from `kui_frame` so apps, widgets and the host name one path.
//! Every frame registration names a [`Lane`] and an [`Activity`], with no
//! default: see [`crate::lifecycle::MountContext::on_frame`] and
//! [`crate::scheduler::SchedulerBinding::on_frame`].

use std::sync::Arc;
use std::time::Instant;

use kui_frame::{Clock, SystemClock};

pub use kui_frame::{
    Activity, ActivityState, ControlFlow, FrameDemand, FrameInfo, FrameKind, Lane, SlotIndex,
    WorkBudget,
};

use crate::interaction::ElementId;

/// A key, unoccluded window with neither Low Power Mode nor Reduce Motion.
///
/// It is the activity state until the host reports otherwise, and
/// `kui_test::Harness`'s default. It is kui-frame's `ActivityState::ACTIVE`.
pub const FOREGROUND: ActivityState = ActivityState::ACTIVE;

/// One piece of frame work deferred to a later frame (ADR-047 rule 5;
/// FW1').
///
/// The frame step applies each item after publish, and each re-arms demand
/// (rule 2): a lane item marks its target on the window's dirty registry,
/// whose wake makes the next frame; an accessibility item wakes the window
/// so that its next step finishes the build. A rebuild or layout outside a
/// step marks its own lane items as it returns, since no step collects
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferredWork {
    /// `target` has `lane`'s work left
    /// ([`LayoutCtx::defer`](crate::component::LayoutCtx::defer),
    /// [`BuildContext::defer`](crate::component::BuildContext::defer)).
    Lane {
        /// The element the work belongs to.
        target: ElementId,
        /// The lane that does it.
        lane: Lane,
    },
    /// Accessibility subtrees are left to build and send.
    Accessibility,
}

/// The container's window onto the frame step's work budget (FW1'): the
/// loop's clock, and the step's deadline while a step runs.
#[derive(Clone)]
pub(crate) struct FrameWorkBudget {
    clock: Arc<dyn Clock>,
    deadline: Option<Instant>,
}

impl FrameWorkBudget {
    /// Use `clock`, the window loop's clock.
    pub(crate) fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// A step began: its budget ends at `deadline`.
    pub(crate) const fn open(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    /// The step ended: work is unbounded again.
    pub(crate) const fn close(&mut self) {
        self.deadline = None;
    }

    /// Whether a step is running.
    pub(crate) const fn is_open(&self) -> bool {
        self.deadline.is_some()
    }

    /// The budget as work reads it.
    pub(crate) fn budget(&self) -> WorkBudget<'_> {
        match self.deadline {
            Some(deadline) => WorkBudget::until(deadline, &*self.clock),
            None => WorkBudget::unbounded(),
        }
    }
}

impl Default for FrameWorkBudget {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            deadline: None,
        }
    }
}
