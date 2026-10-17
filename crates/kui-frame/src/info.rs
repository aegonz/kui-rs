//! What a produced frame is for: its slot, its target vsync and its kind.

use std::time::{Duration, Instant};

/// A display-refresh slot, numbered from the scheduler's first slot.
/// Slot k spans `[V(k), V(k+1))`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SlotIndex(pub u64);

/// Why a frame is produced. Only `Animation` frames may be pipelined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameKind {
    /// The window's first frame.
    Initial,
    /// Input was consumed (never pipelined; the latency guards apply).
    Input,
    /// External content demand: a data publish or a mark.
    Content,
    /// Registration-driven demand (animations, frame registrations,
    /// deadlines).
    Animation,
    /// A geometry change (resize or scale factor).
    Resize,
}

impl FrameKind {
    /// Whether the scheduler may pipeline a frame of this kind (+1 refresh
    /// of content age).
    pub const fn may_pipeline(self) -> bool {
        matches!(self, Self::Animation)
    }
}

/// The frame a `Produce` decision asks for. Free of KUI types, so it can
/// cross into `on_frame` callbacks unchanged through V2 and V3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// The slot the frame is produced in.
    pub slot: SlotIndex,
    /// V(k): the start of the slot.
    pub begin: Instant,
    /// The instant this frame's work started: the host's clock sample for
    /// the step that produced it, never before `begin`. A frame can start
    /// mid-slot (a pointer event, a registration deadline, L(k)), so `now`
    /// can lie up to a period after `begin`.
    ///
    /// Deadlines compare against `now`: a registration parked with
    /// `ControlFlow::WaitUntil` or `resume_at` fires in the first frame whose
    /// `now` reaches its deadline, and a callback that checks a stored
    /// deadline must check it against `now`. Animation curves and rate caps
    /// stay on `begin` and `target`, so they keep the vsync grid.
    pub now: Instant,
    /// The vsync the frame is meant to be visible at: V(k+1), or V(k+2)
    /// when pipelined. Animations sample at this instant, not wall time.
    pub target: Instant,
    /// `target` minus the WindowServer latch reserve: the latest instant
    /// the GPU work should finish.
    pub deadline: Instant,
    /// The slot's period: the link's cadence, which anchors the slots.
    /// `is_pipelined` compares against it.
    pub period: Duration,
    /// The display's native period T, which the stage budgets are sized
    /// for (`StageBudgets::for_period`). It equals `period` unless the OS
    /// runs the link below the display's maximum, when `period` is the
    /// longer cadence.
    pub native_period: Duration,
    /// Why the frame is produced.
    pub kind: FrameKind,
}

impl FrameInfo {
    /// Whether the frame targets V(k+2) instead of V(k+1).
    pub fn is_pipelined(&self) -> bool {
        self.target.saturating_duration_since(self.begin) > self.period
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{FrameInfo, FrameKind, SlotIndex};

    fn info(target_periods: u32) -> FrameInfo {
        let begin = Instant::now();
        let period = Duration::from_micros(8_333);
        let target = begin + period * target_periods;
        FrameInfo {
            slot: SlotIndex(7),
            begin,
            now: begin,
            target,
            deadline: target - Duration::from_micros(1_500),
            period,
            native_period: period,
            kind: FrameKind::Animation,
        }
    }

    #[test]
    fn only_animation_frames_may_pipeline() {
        assert!(FrameKind::Animation.may_pipeline());
        for kind in [
            FrameKind::Initial,
            FrameKind::Input,
            FrameKind::Content,
            FrameKind::Resize,
        ] {
            assert!(!kind.may_pipeline(), "{kind:?}");
        }
    }

    #[test]
    fn a_frame_targeting_two_periods_ahead_is_pipelined() {
        assert!(!info(1).is_pipelined());
        assert!(info(2).is_pipelined());
    }

    #[test]
    fn slot_indices_order_by_value() {
        assert!(SlotIndex(3) < SlotIndex(4));
        assert_eq!(SlotIndex::default(), SlotIndex(0));
    }
}
