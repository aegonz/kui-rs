//! The pop-up layer's side of the lease (1.3, `popup-foundation` §4.1).
//!
//! Today it holds the node deadlines a lease arms from outside a handler
//! (P0): a toast host or a test arms one for a node it names, as a
//! handler does for its own node with
//! [`EventCx::arm_deadline`](super::EventCx::arm_deadline). The table, its
//! firing order and its clearing live with the input
//! (`dispatch.rs`, "Deadlines").

use std::time::Instant;

use super::Lease;
use crate::node::NodeId;

/// A planted pop-up layer bug (`mutants`), so the 1.3 flows' tests can show
/// that their checks catch it. Never planted outside them.
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PopupMutant {
    /// A node's deadline fires at the first dispatch after its arming, at
    /// that dispatch, not at its own instant (flow 10: a tooltip shown
    /// before its delay).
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
    pub fn arm_deadline(&mut self, node: NodeId, at: Option<Instant>) -> bool {
        self.phases.arm_node_deadline(node, at)
    }

    /// How many times the window has been covered
    /// ([`Phases::covered_epoch`](super::Phases::covered_epoch)).
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.phases.covered_epoch()
    }
}
