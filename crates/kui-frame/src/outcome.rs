//! The outcome of a frame slot (A9, `design.md` §2 rule 9).
//!
//! One public enum names what a slot ended as, for the counters CA9'
//! reports and for the render thread's recovery policy. The design's
//! twelve outcomes plus `Occluded`, which V1 already reports, and
//! `NotVsynced`, the never-tear refusal (F-110). The counts are
//! not a partition of slots: `WaitedForLatch` is counted beside the
//! frame's own outcome, and `SkippedMissed` is the link-slot accountant's.

use serde::ser::{Serialize, SerializeMap, Serializer};

/// What a frame slot ended as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum SlotOutcome {
    /// The slot's frame reached a present: `Queue::present` returned. A
    /// headless run's capture sink, which takes the frame in place of a
    /// present, counts it here too, as it records it `Submitted`.
    Produced,
    /// The slot's produce found the tree clean and published nothing.
    Clean,
    /// A demanded slot closed with no presented frame (the link-slot
    /// accountant's `slots_missed`).
    SkippedMissed,
    /// The slot's frame waited for an instant inside its slot before it
    /// was produced: in practice the latch point L(k). Counted beside the
    /// frame's own outcome.
    WaitedForLatch,
    /// A newer publication replaced the frame after its check and the
    /// acquire; the newer one is presented in its place.
    Replaced,
    /// The frame's rows changed nothing on screen. No producer before the
    /// core track (render-side row application); stays 0.
    NoDamage,
    /// The frame's composite was identical to the screen: its damage was
    /// empty, so it acquired nothing and presented nothing (V1-D14, A9).
    IdenticalComposite,
    /// The surface was lost (or failed validation) and was reconfigured; a
    /// retry can succeed.
    SurfaceLost,
    /// The surface was outdated and was reconfigured; a retry can succeed.
    SurfaceOutdated,
    /// The acquire timed out; a retry can succeed.
    AcquireTimeout,
    /// The GPU device was lost. No producer before the core track; stays 0.
    DeviceLost,
    /// The frame re-sent full content after lost state. No producer before
    /// the core track's `RESYNC`; stays 0.
    Resynced,
    /// The OS reports the window as not visible, so nothing was presented.
    /// Un-occlusion re-renders with full damage.
    Occluded,
    /// The surface's layer did not read display sync on after its last
    /// configure, so the frame was not presented: KUI never tears (owner
    /// decision 2026-11-19). Not transient: only a configure that reads it
    /// on again lifts the refusal.
    NotVsynced,
}

impl SlotOutcome {
    /// Every outcome, in index order.
    pub const ALL: [Self; 14] = [
        Self::Produced,
        Self::Clean,
        Self::SkippedMissed,
        Self::WaitedForLatch,
        Self::Replaced,
        Self::NoDamage,
        Self::IdenticalComposite,
        Self::SurfaceLost,
        Self::SurfaceOutdated,
        Self::AcquireTimeout,
        Self::DeviceLost,
        Self::Resynced,
        Self::Occluded,
        Self::NotVsynced,
    ];

    /// Whether a re-produce can succeed: the surface and acquire failures.
    /// The render thread signals `RETRY` for these (H-3).
    pub const fn is_transient(self) -> bool {
        matches!(
            self,
            Self::SurfaceLost | Self::SurfaceOutdated | Self::AcquireTimeout
        )
    }

    /// The outcome's index in [`Self::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }

    /// The variant's name, the key it serializes under in
    /// [`SlotOutcomeCounts`].
    pub const fn name(self) -> &'static str {
        match self {
            Self::Produced => "Produced",
            Self::Clean => "Clean",
            Self::SkippedMissed => "SkippedMissed",
            Self::WaitedForLatch => "WaitedForLatch",
            Self::Replaced => "Replaced",
            Self::NoDamage => "NoDamage",
            Self::IdenticalComposite => "IdenticalComposite",
            Self::SurfaceLost => "SurfaceLost",
            Self::SurfaceOutdated => "SurfaceOutdated",
            Self::AcquireTimeout => "AcquireTimeout",
            Self::DeviceLost => "DeviceLost",
            Self::Resynced => "Resynced",
            Self::Occluded => "Occluded",
            Self::NotVsynced => "NotVsynced",
        }
    }
}

/// A count per [`SlotOutcome`]. Serializes as a map from the variant's name
/// to its count, every outcome present.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlotOutcomeCounts([u64; SlotOutcome::ALL.len()]);

impl SlotOutcomeCounts {
    /// The count of `outcome`.
    pub const fn get(&self, outcome: SlotOutcome) -> u64 {
        self.0[outcome.index()]
    }

    /// Add `count` to `outcome`'s count, saturating.
    pub const fn add(&mut self, outcome: SlotOutcome, count: u64) {
        let index = outcome.index();
        self.0[index] = self.0[index].saturating_add(count);
    }
}

impl Serialize for SlotOutcomeCounts {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(SlotOutcome::ALL.len()))?;
        for outcome in SlotOutcome::ALL {
            map.serialize_entry(outcome.name(), &self.get(outcome))?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::{SlotOutcome, SlotOutcomeCounts};

    #[test]
    fn all_lists_each_outcome_once_in_index_order() {
        for (index, outcome) in SlotOutcome::ALL.iter().enumerate() {
            assert_eq!(outcome.index(), index, "{outcome:?}");
        }
        assert_eq!(SlotOutcome::ALL.len(), 14);
    }

    #[test]
    fn only_the_surface_and_acquire_failures_are_transient() {
        let transient: Vec<SlotOutcome> = SlotOutcome::ALL
            .into_iter()
            .filter(|outcome| outcome.is_transient())
            .collect();
        assert_eq!(
            transient,
            [
                SlotOutcome::SurfaceLost,
                SlotOutcome::SurfaceOutdated,
                SlotOutcome::AcquireTimeout
            ]
        );
    }

    #[test]
    fn counts_add_per_outcome_and_saturate() {
        let mut counts = SlotOutcomeCounts::default();
        counts.add(SlotOutcome::Replaced, 2);
        counts.add(SlotOutcome::Replaced, 3);
        counts.add(SlotOutcome::Clean, u64::MAX);
        counts.add(SlotOutcome::Clean, 1);
        assert_eq!(counts.get(SlotOutcome::Replaced), 5);
        assert_eq!(counts.get(SlotOutcome::Clean), u64::MAX);
        assert_eq!(counts.get(SlotOutcome::Produced), 0);
    }

    #[test]
    fn names_match_the_variants() {
        for outcome in SlotOutcome::ALL {
            assert_eq!(outcome.name(), format!("{outcome:?}"));
        }
    }
}
