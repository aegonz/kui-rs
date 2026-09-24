//! Layout cache miss reason enum + reason-set bitmask.

/// Reason a layout cache lookup missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutCacheMissReason {
    /// Caller did not provide a more specific reason.
    Unspecified,
    /// Element was explicitly marked as needing layout.
    Dirty,
    /// No previous proposal was cached.
    MissingProposal,
    /// No cache version was cached.
    MissingVersion,
    /// No cached size was available.
    MissingSize,
    /// The proposed size changed.
    ProposalChanged,
    /// The cache-key version changed.
    VersionChanged,
}

impl LayoutCacheMissReason {
    /// Total number of distinct reasons. Kept in sync with the enum.
    pub const COUNT: usize = 7;

    const fn bit(self) -> u64 {
        match self {
            Self::Unspecified => 1 << 0,
            Self::Dirty => 1 << 1,
            Self::MissingProposal => 1 << 2,
            Self::MissingVersion => 1 << 3,
            Self::MissingSize => 1 << 4,
            Self::ProposalChanged => 1 << 5,
            Self::VersionChanged => 1 << 6,
        }
    }

    /// Stable index in `[0, COUNT)`. Used to address per-reason counters.
    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::Unspecified => 0,
            Self::Dirty => 1,
            Self::MissingProposal => 2,
            Self::MissingVersion => 3,
            Self::MissingSize => 4,
            Self::ProposalChanged => 5,
            Self::VersionChanged => 6,
        }
    }

    /// Iterate over every reason in stable index order.
    pub const fn all() -> [Self; Self::COUNT] {
        [
            Self::Unspecified,
            Self::Dirty,
            Self::MissingProposal,
            Self::MissingVersion,
            Self::MissingSize,
            Self::ProposalChanged,
            Self::VersionChanged,
        ]
    }
}

/// Compact set of layout cache miss reasons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayoutCacheMissReasons {
    pub(super) bits: u64,
}

impl LayoutCacheMissReasons {
    /// Empty reason set.
    pub const EMPTY: Self = Self { bits: 0 };

    /// Build a set containing one reason.
    #[inline]
    pub const fn one(reason: LayoutCacheMissReason) -> Self {
        Self { bits: reason.bit() }
    }

    /// Raw bits for metrics and tracing.
    #[inline]
    pub const fn bits(self) -> u64 {
        self.bits
    }

    /// Returns true when `reason` is present.
    #[inline]
    pub const fn contains(self, reason: LayoutCacheMissReason) -> bool {
        self.bits & reason.bit() != 0
    }

    /// Returns true when no miss reason is recorded.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Add one layout miss reason.
    #[inline]
    pub fn insert(&mut self, reason: LayoutCacheMissReason) {
        self.bits |= reason.bit();
    }
}
