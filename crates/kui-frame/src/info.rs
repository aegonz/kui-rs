//! What a produced frame is for: its slot, its target vsync and its kind.

use std::time::{Duration, Instant};

use serde::Serialize;

/// A display-refresh slot, numbered from the scheduler's first slot.
/// Slot k spans `[V(k), V(k+1))`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotIndex(pub u64);

/// Why a frame is produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum FrameKind {
    /// The window's first frame.
    Initial,
    /// Input was consumed (the latency guards apply).
    Input,
    /// External content demand: a data publish or a mark.
    Content,
    /// Registration-driven demand (animations, frame registrations,
    /// deadlines).
    Animation,
    /// A geometry change (resize or scale factor).
    Resize,
}

/// The frame a `Produce` decision asks for. Free of KUI types, so it can
/// cross into `on_frame` callbacks unchanged through V2 and V3.
///
/// A paced frame (`FrameScheduler::produce_paced`) is on the pacer's grid
/// instead: `slot` is the scheduler's slot containing `now`, but `begin`
/// is `target - period`, `target` the pacer's target refresh, `deadline`
/// its present call and `period` its grid's. It starts as late as its
/// target allows, so `now` lies before `begin` when its work and reserve
/// together exceed a period; `begin` and `slot` are then not one slot's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// The slot the frame is produced in.
    pub slot: SlotIndex,
    /// V(k): the start of the slot (a paced frame: see the type's docs).
    pub begin: Instant,
    /// The instant this frame's work started: the host's clock sample for
    /// the step that produced it, never before `begin` (a paced frame's
    /// can be: see the type's docs). A frame can start
    /// mid-slot (a pointer event, a registration deadline, L(k)), so `now`
    /// can lie up to a period after `begin`.
    ///
    /// Deadlines compare against `now`: a registration parked with
    /// `ControlFlow::WaitUntil` or `resume_at` fires in the first frame whose
    /// `now` reaches its deadline, and a callback that checks a stored
    /// deadline must check it against `now`. Animation curves and rate caps
    /// stay on `begin` and `target`, so they keep the vsync grid.
    pub now: Instant,
    /// The vsync the frame is meant to be visible at: V(k+1). Animations
    /// sample at this instant, not wall time.
    pub target: Instant,
    /// `target` minus the WindowServer latch reserve: the latest instant
    /// the GPU work should finish.
    pub deadline: Instant,
    /// The slot's period: the link's cadence, which anchors the slots.
    pub period: Duration,
    /// The display's native period T, which the stage budgets are sized
    /// for (`StageBudgets::for_period`). It equals `period` unless the OS
    /// runs the link below the display's maximum, when `period` is the
    /// longer cadence.
    pub native_period: Duration,
    /// Why the frame is produced.
    pub kind: FrameKind,
}

#[cfg(test)]
mod tests {
    use super::SlotIndex;

    #[test]
    fn slot_indices_order_by_value() {
        assert!(SlotIndex(3) < SlotIndex(4));
        assert_eq!(SlotIndex::default(), SlotIndex(0));
    }
}
