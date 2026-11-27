//! The record reserve each node declares: the most records it paints in
//! one frame.
//!
//! Warm-up alone cannot keep paint from allocating: a cell whose number
//! grows wider, or a column dragged wider, makes a node draw more records
//! than its buffers have ever held, and the frame that does it grows them.
//! So each node declares, when it mounts (and again whenever its caps
//! change), how many records it may draw, and paint sizes the node's
//! record storage and the frame delta from the declarations instead of
//! from what it has seen. The table keeps the declarations, their sum over
//! the live nodes, and the largest one any node has declared.
//!
//! Coloured glyph runs drawn from bytes the app already formatted (a
//! price, a size, a percentage) take one glyph record per byte at most, so
//! a node declares such a run by its byte length
//! ([`RecordReserve::glyph_run`]). The text itself is drawn by paint.

#![forbid(unsafe_code)]

use kui_records::KindId;

/// The records one node may draw in a frame: their bytes, in how many
/// runs (and how many of those are of a kind whose extent paint gives:
/// glyphs, series draws), and how many of them are glyphs.
///
/// Built from the record kinds' sizes, so it is exact for the layout the
/// GPU reads. Every sum saturates rather than overflows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RecordReserve {
    record_bytes: u32,
    runs: u32,
    given: u32,
    glyphs: u32,
}

impl RecordReserve {
    /// No records.
    pub const NONE: Self = Self {
        record_bytes: 0,
        runs: 0,
        given: 0,
        glyphs: 0,
    };

    /// Room for one more run of `count` records of `kind` (no run for 0).
    ///
    /// A run is the records a node draws one after another in one kind. A
    /// kind whose extent paint gives (glyphs, series draws) also starts a
    /// new run at each row change, entering a group and leaving it: a
    /// label drawn in the node's row, again in a group's row and again in
    /// the node's row is three runs. A run that reopens after another kind
    /// is one more too.
    #[must_use]
    pub const fn records(self, kind: KindId, count: u32) -> Self {
        if count == 0 {
            return self;
        }
        let bytes = count.saturating_mul(kind.record_size() as u32);
        let glyphs = if matches!(kind, KindId::Glyph) {
            count
        } else {
            0
        };
        let given = matches!(kind, KindId::Glyph | KindId::SeriesDraw) as u32;
        Self {
            record_bytes: self.record_bytes.saturating_add(bytes),
            runs: self.runs.saturating_add(1),
            given: self.given.saturating_add(given),
            glyphs: self.glyphs.saturating_add(glyphs),
        }
    }

    /// Room for one coloured glyph run drawn from up to `bytes` bytes of
    /// already formatted text: at most one glyph per byte. One run holds
    /// one row's glyphs: text drawn in several groups needs a run for
    /// each ([`Self::records`]).
    #[must_use]
    pub const fn glyph_run(self, bytes: u32) -> Self {
        self.records(KindId::Glyph, bytes)
    }

    /// The records' bytes, every kind together.
    #[must_use]
    pub const fn record_bytes(self) -> u32 {
        self.record_bytes
    }

    /// How many runs of records.
    #[must_use]
    pub const fn runs(self) -> u32 {
        self.runs
    }

    /// How many of the runs are of a kind whose extent paint gives
    /// (glyphs, series draws): each keeps its bounds beside its records.
    #[must_use]
    pub const fn given_runs(self) -> u32 {
        self.given
    }

    /// How many of the records are glyphs.
    #[must_use]
    pub const fn glyphs(self) -> u32 {
        self.glyphs
    }

    /// Each field the larger of `self`'s and `other`'s.
    #[must_use]
    pub const fn max(self, other: Self) -> Self {
        Self {
            record_bytes: if self.record_bytes > other.record_bytes {
                self.record_bytes
            } else {
                other.record_bytes
            },
            runs: if self.runs > other.runs {
                self.runs
            } else {
                other.runs
            },
            given: if self.given > other.given {
                self.given
            } else {
                other.given
            },
            glyphs: if self.glyphs > other.glyphs {
                self.glyphs
            } else {
                other.glyphs
            },
        }
    }
}

/// The reserves of every live node, summed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ReserveTotals {
    /// Record bytes.
    pub record_bytes: u64,
    /// Runs.
    pub runs: u64,
    /// Glyph records.
    pub glyphs: u64,
    /// Runs whose extent paint gives (glyph and series runs, see
    /// [`RecordReserve::given_runs`]): each takes one block more.
    pub given_runs: u64,
}

impl ReserveTotals {
    pub(crate) fn add(&mut self, reserve: RecordReserve) {
        self.record_bytes += reserve.record_bytes as u64;
        self.runs += reserve.runs as u64;
        self.glyphs += reserve.glyphs as u64;
        self.given_runs += u64::from(reserve.given);
    }

    pub(crate) fn sub(&mut self, reserve: RecordReserve) {
        self.record_bytes -= reserve.record_bytes as u64;
        self.runs -= reserve.runs as u64;
        self.glyphs -= reserve.glyphs as u64;
        self.given_runs -= u64::from(reserve.given);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reserve_counts_bytes_runs_and_glyphs_by_kind() {
        let r = RecordReserve::NONE
            .records(KindId::Quad, 4)
            .glyph_run(12)
            .records(KindId::Line, 0);
        assert_eq!(r.record_bytes(), 4 * 48 + 12 * 32);
        assert_eq!((r.runs(), r.glyphs()), (2, 12));
        let huge = RecordReserve::NONE.records(KindId::Quad, u32::MAX);
        assert_eq!(huge.record_bytes(), u32::MAX, "saturates");
        assert_eq!(r.max(huge).record_bytes(), u32::MAX);
        assert_eq!(r.max(huge).glyphs(), 12);
    }

    #[test]
    fn glyph_and_series_runs_count_as_given_runs() {
        let r = RecordReserve::NONE
            .records(KindId::Quad, 2)
            .glyph_run(3)
            .records(KindId::SeriesDraw, 1)
            .records(KindId::Glyph, 0);
        assert_eq!((r.runs(), r.given_runs()), (3, 2));
        let quads = RecordReserve::NONE.records(KindId::Line, 5);
        assert_eq!(quads.given_runs(), 0);
        assert_eq!(quads.max(r).given_runs(), 2);
        assert_eq!(r.max(quads).given_runs(), 2);
    }
}
