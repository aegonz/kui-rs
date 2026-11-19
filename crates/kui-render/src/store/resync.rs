//! RESYNC: when the window's retained state cannot be trusted, it asks the
//! app thread for a FULL delta and rebuilds from it alone.
//!
//! A request comes from an overflowed delta (its changes were dropped), an
//! upload wait past its bound (a slab may hold stale bytes) or a loss of
//! the slabs' contents. Until the FULL delta lands, a lost window keeps its
//! last picture: its frames draw nothing new. The FULL delta drops every
//! block and rebuilds the store, the rows, the palette and the globals in
//! one transition frame, which is counted.

/// The window's resync state.
#[derive(Debug, Default)]
pub(crate) struct Resync {
    /// The slabs' contents were lost: draw nothing until a FULL delta.
    lost: bool,
    /// Requests made: one per overflowed delta, timed-out wait or loss, and
    /// one per apply while a loss waits for its FULL delta.
    pub(crate) requests: u64,
    /// FULL deltas applied: transition frames.
    pub(crate) fulls: u64,
    /// Of those, the ones that answered a loss.
    pub(crate) recoveries: u64,
    /// The largest FULL delta's arena, in bytes.
    pub(crate) largest_full: u64,
}

impl Resync {
    /// A request; returns `true` for the report.
    pub(crate) const fn request(&mut self) -> bool {
        self.requests += 1;
        true
    }

    /// The slabs' contents are gone: a FULL delta must rebuild them.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) const fn lose(&mut self) {
        self.lost = true;
        self.requests += 1;
    }

    /// Whether the window waits for a FULL delta after a loss.
    pub(crate) const fn is_lost(&self) -> bool {
        self.lost
    }

    /// A FULL delta of `arena_bytes` is applied; whether it answers a loss.
    pub(crate) fn full(&mut self, arena_bytes: u64) -> bool {
        self.fulls += 1;
        self.largest_full = self.largest_full.max(arena_bytes);
        let recovered = std::mem::take(&mut self.lost);
        if recovered {
            self.recoveries += 1;
        }
        recovered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loss_waits_for_a_full_delta() {
        let mut resync = Resync::default();
        assert!(!resync.full(10), "a FULL with nothing lost");
        resync.lose();
        assert!(resync.is_lost());
        assert!(resync.request());
        assert!(resync.full(40), "the FULL answers the loss");
        assert!(!resync.is_lost());
        assert_eq!(
            (
                resync.requests,
                resync.fulls,
                resync.recoveries,
                resync.largest_full
            ),
            (2, 2, 1, 40)
        );
    }
}
