//! The pop-up layer's side of the lease: what a pop-up's host does from
//! outside a handler.
//!
//! A node's deadline, armed here for a node the caller names, as a handler
//! arms its own with
//! [`EventCx::arm_deadline`](super::EventCx::arm_deadline) (a toast host
//! arms its toast's expiry when it shows it). The table, its firing order
//! and its clearing live with the input (`dispatch.rs`, "Deadlines").

use std::time::Instant;

use super::Lease;
use crate::node::NodeId;

/// A planted pop-up layer bug (`mutants`), so the pop-up flows' tests can
/// show that their checks catch it. Never planted outside them.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PopupMutant {
    /// A node's deadline fires at the first dispatch after its arming,
    /// input or none, not at its own instant: a tooltip shows before its
    /// delay.
    DeadlineFiresAtNow,
}

#[cfg(feature = "mutants")]
pub(super) use PopupMutant as Planted;

/// The mutants' names, which compile to nothing without the feature.
#[cfg(not(feature = "mutants"))]
#[derive(Debug, Clone, Copy)]
pub(super) enum Planted {
    DeadlineFiresAtNow,
}

impl Lease<'_> {
    /// Ask for [`Event::Deadline`](crate::input::Event::Deadline) at `at`
    /// for `node`, as its own handler would
    /// ([`EventCx::arm_deadline`](super::EventCx::arm_deadline)):
    /// replacing its earlier ask, `None` cancelling. False when `node` is
    /// not mounted, or when all eight deadlines are held by mounted nodes
    /// (counted, [`Phases::deadlines_full`](super::Phases::deadlines_full));
    /// a cancel is never refused.
    #[must_use = "a refused deadline never fires: act now or ask again"]
    pub fn arm_deadline(&mut self, node: NodeId, at: Option<Instant>) -> bool {
        self.phases.arm_node_deadline(node, at)
    }

    /// The window's covers and shows, counted
    /// ([`Phases::covered_epoch`](super::Phases::covered_epoch)).
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.phases.covered_epoch()
    }
}
