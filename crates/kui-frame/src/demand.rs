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

/// What a frame registration wants after it fired.
///
/// This is a KUI type, not `std::ops::ControlFlow`, because deadline demand
/// (the caret toggle, a tooltip delay, an idle fade) needs `WaitUntil`, and
/// a timed step on the frame clock (a slow loop's next step, a delayed
/// start) needs `PresentAt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlFlow {
    /// Fire again in the next slot.
    Continue,
    /// Fire again in the first frame that starts at or after this instant
    /// (`FrameInfo::now`). That can be mid-slot: the frame the deadline
    /// itself produces when its slot is free, or a pointer frame that starts
    /// after it in the same slot.
    WaitUntil(Instant),
    /// Fire again in the first frame on the glass at or after this instant,
    /// on the frame's sample clock (F-446): the first frame that samples at
    /// or after it, so its step shows. Under a pacer that is the first
    /// target whose glass estimate is at or after it, solved against the
    /// live grid, work and lead as late as that frame can start; on the
    /// slots, the first slot whose target is at or after it. A frame woken
    /// a lead before it instead could sample a refresh early and show
    /// nothing.
    PresentAt(Instant),
    /// Both deadlines of a merge (they are on different clocks, so neither
    /// is turned into the other): the first frame that starts at or after
    /// `start`, or that is on the glass at or after `present`, whichever
    /// comes first.
    Either {
        /// The `WaitUntil` deadline.
        start: Instant,
        /// The `PresentAt` deadline.
        present: Instant,
    },
    /// Stop firing; the registration stays registered but demands nothing.
    Break,
}

impl ControlFlow {
    /// The combined want of two registrations: `Continue` wins, then the
    /// earlier `WaitUntil` and the earlier `PresentAt`, both kept (as
    /// [`Self::Either`] when there are both); `Break` is the identity.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Continue, _) | (_, Self::Continue) => Self::Continue,
            (flow, Self::Break) | (Self::Break, flow) => flow,
            (Self::WaitUntil(a), Self::WaitUntil(b)) => Self::WaitUntil(a.min(b)),
            (Self::PresentAt(a), Self::PresentAt(b)) => Self::PresentAt(a.min(b)),
            (a, b) => {
                let earlier = |a: Option<Instant>, b: Option<Instant>| match (a, b) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                match (
                    earlier(a.start(), b.start()),
                    earlier(a.present(), b.present()),
                ) {
                    (Some(start), Some(present)) => Self::Either { start, present },
                    (Some(start), None) => Self::WaitUntil(start),
                    (None, Some(present)) => Self::PresentAt(present),
                    (None, None) => Self::Break,
                }
            }
        }
    }

    /// The start deadline: `WaitUntil`'s, or [`Self::Either`]'s `start`.
    #[must_use]
    pub const fn start(self) -> Option<Instant> {
        match self {
            Self::WaitUntil(start) | Self::Either { start, .. } => Some(start),
            Self::Continue | Self::PresentAt(_) | Self::Break => None,
        }
    }

    /// The present deadline: `PresentAt`'s, or [`Self::Either`]'s
    /// `present`.
    #[must_use]
    pub const fn present(self) -> Option<Instant> {
        match self {
            Self::PresentAt(present) | Self::Either { present, .. } => Some(present),
            Self::Continue | Self::WaitUntil(_) | Self::Break => None,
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

    /// A start deadline and a present deadline are on different clocks:
    /// a merge keeps the earlier of each, in either order, and `Continue`
    /// still wins.
    #[test]
    fn merge_keeps_the_earlier_start_and_the_earlier_present() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(500);
        let t2 = t0 + Duration::from_millis(900);
        let either = |start, present| ControlFlow::Either { start, present };
        let cases = [
            (
                ControlFlow::PresentAt(t1),
                ControlFlow::Break,
                ControlFlow::PresentAt(t1),
            ),
            (
                ControlFlow::PresentAt(t2),
                ControlFlow::PresentAt(t1),
                ControlFlow::PresentAt(t1),
            ),
            (
                ControlFlow::PresentAt(t2),
                ControlFlow::WaitUntil(t1),
                either(t1, t2),
            ),
            (
                ControlFlow::PresentAt(t0),
                ControlFlow::WaitUntil(t2),
                either(t2, t0),
            ),
            (either(t1, t2), ControlFlow::WaitUntil(t0), either(t0, t2)),
            (either(t1, t2), ControlFlow::PresentAt(t0), either(t1, t0)),
            (either(t1, t2), either(t2, t1), either(t1, t1)),
            (either(t1, t2), ControlFlow::Break, either(t1, t2)),
            (either(t1, t2), ControlFlow::Continue, ControlFlow::Continue),
            (
                ControlFlow::PresentAt(t1),
                ControlFlow::Continue,
                ControlFlow::Continue,
            ),
        ];
        for (a, b, want) in cases {
            assert_eq!(a.merge(b), want, "{a:?} merge {b:?}");
            assert_eq!(b.merge(a), want, "{b:?} merge {a:?}");
        }
        assert_eq!(either(t1, t2).start(), Some(t1));
        assert_eq!(either(t1, t2).present(), Some(t2));
        assert_eq!(ControlFlow::Continue.start(), None);
        assert_eq!(ControlFlow::PresentAt(t1).start(), None);
        assert_eq!(ControlFlow::WaitUntil(t1).present(), None);
    }
}
