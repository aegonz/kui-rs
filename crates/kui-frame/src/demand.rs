//! Demand vocabulary (S03): lanes, activity classes, the fired-lane
//! bitset and the `on_frame` control flow.

use std::time::Instant;

/// What a firing registration or a mark invalidates. There is no default
/// lane: every registration names one (ADR-047 rule 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Repaint only: the node's recorded primitives change.
    Paint,
    /// Relayout the node (and repaint).
    Layout,
    /// Rebuild the node's subtree (and relayout and repaint).
    Rebuild,
}

impl Lane {
    /// Every lane, in increasing cost.
    pub const ALL: [Self; 3] = [Self::Paint, Self::Layout, Self::Rebuild];

    const fn bit(self) -> u8 {
        match self {
            Self::Paint => 1,
            Self::Layout => 1 << 1,
            Self::Rebuild => 1 << 2,
        }
    }
}

/// Whether a registration is subject to the ambient or reduce-motion activity
/// policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Activity {
    /// Purposeful motion (scrolling, spinners, playheads): runs at full refresh
    /// whenever the window is visible (paused only when occluded).
    Essential,
    /// Finite one-shot polish transitions (press return, hover fade, tick
    /// flash): runs at full refresh while visible, snapped to end under Reduce
    /// Motion and paused when occluded.
    Decorative,
    /// Looping ambient motion (the pulse, the caret blink, drifts): paced by
    /// visible change up to native refresh while visible (including non-key
    /// background windows), and paused when occluded or Reduce Motion is on.
    Ambient,
}

/// The union of the lanes that fired in one slot (P2: demand is what fired,
/// never what is registered).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameDemand(u8);

impl FrameDemand {
    /// No lane fired.
    pub const EMPTY: Self = Self(0);

    /// Add `lane`.
    pub const fn insert(&mut self, lane: Lane) {
        self.0 |= lane.bit();
    }

    /// Whether `lane` fired.
    pub const fn contains(self, lane: Lane) -> bool {
        self.0 & lane.bit() != 0
    }

    /// The lanes in either demand.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether no lane fired.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl From<Lane> for FrameDemand {
    fn from(lane: Lane) -> Self {
        Self(lane.bit())
    }
}

/// What a frame registration wants after it fired. This is a KUI type, not
/// `std::ops::ControlFlow`, because deadline demand (the caret toggle, a
/// tooltip delay, an idle fade) needs `WaitUntil`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlFlow {
    /// Fire again in the next slot.
    Continue,
    /// Fire again in the first frame that starts at or after this instant
    /// (`FrameInfo::now`). That can be mid-slot: the frame the deadline
    /// itself produces when its slot is free, or a pointer frame that starts
    /// after it in the same slot.
    WaitUntil(Instant),
    /// Stop firing; the registration stays registered but demands nothing.
    Break,
}

impl ControlFlow {
    /// The combined want of two registrations: `Continue` wins, then the
    /// earlier `WaitUntil`; `Break` is the identity.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Continue, _) | (_, Self::Continue) => Self::Continue,
            (Self::WaitUntil(a), Self::WaitUntil(b)) => Self::WaitUntil(a.min(b)),
            (Self::WaitUntil(at), Self::Break) | (Self::Break, Self::WaitUntil(at)) => {
                Self::WaitUntil(at)
            }
            (Self::Break, Self::Break) => Self::Break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{ControlFlow, FrameDemand, Lane};

    #[test]
    fn empty_demand_contains_nothing() {
        assert!(FrameDemand::EMPTY.is_empty());
        for lane in Lane::ALL {
            assert!(!FrameDemand::EMPTY.contains(lane));
        }
        assert_eq!(FrameDemand::default(), FrameDemand::EMPTY);
    }

    #[test]
    fn insert_and_union_track_each_lane() {
        let mut demand = FrameDemand::EMPTY;
        demand.insert(Lane::Layout);
        assert!(demand.contains(Lane::Layout));
        assert!(!demand.contains(Lane::Paint));
        let both = demand.union(FrameDemand::from(Lane::Paint));
        assert!(both.contains(Lane::Paint) && both.contains(Lane::Layout));
        assert!(!both.contains(Lane::Rebuild));
        assert!(!both.is_empty());
        demand.insert(Lane::Layout);
        assert_eq!(demand, FrameDemand::from(Lane::Layout));
    }

    #[test]
    fn merge_prefers_continue_then_the_earlier_deadline() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(500);
        let cases = [
            (ControlFlow::Break, ControlFlow::Break, ControlFlow::Break),
            (
                ControlFlow::Break,
                ControlFlow::WaitUntil(t1),
                ControlFlow::WaitUntil(t1),
            ),
            (
                ControlFlow::WaitUntil(t1),
                ControlFlow::WaitUntil(t0),
                ControlFlow::WaitUntil(t0),
            ),
            (
                ControlFlow::WaitUntil(t0),
                ControlFlow::Continue,
                ControlFlow::Continue,
            ),
            (
                ControlFlow::Continue,
                ControlFlow::Break,
                ControlFlow::Continue,
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(a.merge(b), want, "{a:?} merge {b:?}");
            assert_eq!(b.merge(a), want, "{b:?} merge {a:?}");
        }
    }
}
