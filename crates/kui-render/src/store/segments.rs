//! The segment table: dense by `SegmentId` index, with each segment's
//! generation, order key, layer, root row and clip group, its runs (kind,
//! count, row, bounds and pad, in painter's order), and where each kind's
//! records sit.
//!
//! Runs live in one table shared by every segment. A rewrite with as many
//! drawable runs as before overwrites its runs in place; any other leaves
//! them behind as garbage and appends. When the table is full it is
//! compacted into its spare twin (both sized when the window is made), in
//! one pass over the live segments; it grows only when the live runs alone
//! fill it, a structural frame, counted.

use kui_records::{KindId, Layer, Run};

use super::alloc::Block;
use crate::kinds::{CHART_FREE, DRAWN};

/// No container yet: a run whose footprint was never computed.
pub(crate) const NO_CONTAINER: u32 = u32::MAX - 1;

/// One run of a segment, as the store keeps it, with what the layering
/// (`encode::layers`) last computed for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RunInfo {
    /// The records' local box in `row`'s units.
    pub(crate) bounds: [f32; 4],
    /// Records.
    pub(crate) count: u32,
    /// The resolved row the records are drawn with.
    pub(crate) row: u32,
    /// Device pixels drawn past the transformed bounds.
    pub(crate) pad: f32,
    pub(crate) kind: KindId,
    /// The recorder's run flags (`kui_records::Run::SNAPPED_PLAIN`, `WIDE`,
    /// `SLIM`, `NO_INSET`).
    pub(crate) flags: u8,
    /// The footprint the layering last computed, in its container's units.
    pub(crate) foot: [f32; 4],
    /// Whether the layering last found the run exact (`encode::layers`):
    /// its pixels lie inside its bounds snapped to whole device pixels.
    pub(crate) exact: bool,
    /// The container row `foot` is in, or [`NO_CONTAINER`].
    pub(crate) container: u32,
    /// The group the layer was computed in (see `encode::layers`).
    pub(crate) group: u64,
    /// The run's layer within that group.
    pub(crate) layer: i32,
    /// Bounds, row, pad, kind or flags changed since the layering last saw
    /// the run, or it became one record or more than one (or it is new):
    /// its footprint, exactness and layer are recomputed.
    pub(crate) stale: bool,
}

impl Default for RunInfo {
    fn default() -> Self {
        Self {
            bounds: [0.0; 4],
            count: 0,
            row: 0,
            pad: 0.0,
            kind: KindId::Quad,
            flags: 0,
            foot: [0.0; 4],
            exact: false,
            container: NO_CONTAINER,
            group: u64::MAX,
            layer: 0,
            stale: true,
        }
    }
}

impl RunInfo {
    /// Whether `other` draws over the same box, row and kind, with the same
    /// run flags but the class ([`super::CLASS`]: which pipeline and strip
    /// draw it, not where),
    /// and (for a plain run that is not wide, whose exactness reads it) is
    /// one record exactly when this is: its cached footprint, exactness and
    /// layer still hold. (A plain quad that becomes a shadow of no reach
    /// keeps its bounds and pad, and loses the flags; a narrow quad split
    /// in two along its box keeps its bounds and flags, and is exact no
    /// longer.)
    ///
    /// `K`: the kinds the caller walks; over [`CHART_FREE`] no kept run is
    /// a series draw, so the series pipeline bits are not compared.
    /// `flags_diff`: `self.flags ^ other.flags`, already in hand from the
    /// caller's readdress check.
    #[inline]
    pub(crate) fn same_shape_in<const K: usize>(&self, other: &Self, flags_diff: u8) -> bool {
        self.bounds == other.bounds
            && self.row == other.row
            && self.pad == other.pad
            && self.kind == other.kind
            && flags_diff & !super::CLASS_AND_PIPE == 0
            && (K == CHART_FREE || flags_diff & Run::SERIES_PIPE == 0)
            && (self.flags & (Run::SNAPPED_PLAIN | Run::WIDE) != Run::SNAPPED_PLAIN
                || (self.count == 1) == (other.count == 1))
    }
}

/// Where a segment's records of one kind sit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Place {
    /// Nowhere: the segment has none, or they did not fit anywhere.
    #[default]
    None,
    /// A block of the kind's retained space.
    Retained(Block),
    /// A span of the kind's transient region, at this record offset in it:
    /// the over-budget path.
    Transient { first: u32 },
}

/// A segment's records of one drawn kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Part {
    pub(crate) place: Place,
    /// Records written.
    pub(crate) used: u32,
    /// The submission the part's block was handed out for when it came
    /// fresh (no submission reads it); 0 otherwise. Until that submission
    /// goes out, writes into the block are made in place even while an
    /// earlier frame still runs.
    pub(crate) fresh_for: u64,
}

/// A segment's run range in the run table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct RunSpan {
    pub(crate) start: u32,
    pub(crate) len: u32,
}

/// One row of the table.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Segment {
    pub(crate) generation: u32,
    pub(crate) live: bool,
    pub(crate) layer: Layer,
    pub(crate) key: u64,
    pub(crate) root_row: u32,
    pub(crate) clip_group: u32,
    pub(crate) runs: RunSpan,
    pub(crate) parts: [Part; DRAWN.len()],
    /// The kinds whose parts hold a place: bit `slot` is set while
    /// `parts[slot]` is not [`Place::None`].
    pub(crate) kinds: u8,
    /// The segment's first entry in the store's painter list.
    pub(crate) painter: u32,
    /// Its entries in the painter list as the last refresh left them: with
    /// [`Self::painter`], its old range when a write changed its run count
    /// since (F-771).
    pub(crate) painter_len: u32,
    /// Its place in the store's sorted order as the last sort left it, or
    /// [`UNSORTED`] once it is removed, moved or placed anew: then that
    /// entry no longer stands for it until the next sort, even if it moves
    /// back to the entry's key.
    pub(crate) order_at: u32,
}

/// [`Segment::order_at`] of a segment removed, moved or placed since the
/// last sort.
pub(crate) const UNSORTED: u32 = u32::MAX;

/// The table and its runs.
#[derive(Debug)]
pub(crate) struct SegmentTable {
    segments: Vec<Segment>,
    runs: Vec<RunInfo>,
    spare: Vec<RunInfo>,
    /// Runs in `runs` that no live segment owns.
    garbage: usize,
    live: u32,
    /// Run-table compactions.
    pub(crate) compactions: u64,
    /// Times the segment or run table grew past what was reserved.
    pub(crate) grows: u64,
}

impl SegmentTable {
    /// A table reserved for `segments` indices and `runs` runs.
    pub(crate) fn new(segments: usize, runs: usize) -> Self {
        let runs = runs.max(64);
        Self {
            segments: Vec::with_capacity(segments),
            runs: Vec::with_capacity(runs),
            spare: Vec::with_capacity(runs),
            garbage: 0,
            live: 0,
            compactions: 0,
            grows: 0,
        }
    }

    /// Rows in the table: one past the largest index written.
    pub(crate) fn len(&self) -> usize {
        self.segments.len()
    }

    /// Live segments.
    pub(crate) const fn live(&self) -> u32 {
        self.live
    }

    /// Runs held, garbage included.
    pub(crate) fn runs_held(&self) -> usize {
        self.runs.len()
    }

    /// The run table's reserved size.
    #[cfg(test)]
    pub(crate) fn run_capacity(&self) -> usize {
        self.runs.capacity()
    }

    pub(crate) fn get(&self, index: usize) -> Option<&Segment> {
        self.segments.get(index)
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut Segment> {
        self.segments.get_mut(index)
    }

    /// Every row, by index.
    pub(crate) fn rows(&self) -> &[Segment] {
        &self.segments
    }

    /// Every row, by index, mutably.
    pub(crate) fn rows_mut(&mut self) -> &mut [Segment] {
        &mut self.segments
    }

    /// The row at `index`, the table grown to hold it (counted when that
    /// passes the reservation).
    #[inline]
    pub(crate) fn row(&mut self, index: usize) -> &mut Segment {
        if index >= self.segments.len() {
            self.grow_to(index);
        }
        &mut self.segments[index]
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, index: usize) {
        if index >= self.segments.capacity() {
            self.grows += 1;
        }
        self.segments.resize(index + 1, Segment::default());
    }

    /// The run table, every segment's runs and garbage.
    pub(crate) fn runs(&self) -> &[RunInfo] {
        &self.runs
    }

    /// The run table, mutably.
    pub(crate) fn runs_mut(&mut self) -> &mut [RunInfo] {
        &mut self.runs
    }

    /// The runs of the segment at `index`.
    pub(crate) fn runs_of(&self, index: usize) -> &[RunInfo] {
        let Some(segment) = self.segments.get(index) else {
            return &[];
        };
        let RunSpan { start, len } = segment.runs;
        &self.runs[start as usize..(start + len) as usize]
    }

    /// Mark the segment at `index` live or dead, keeping the live count.
    pub(crate) fn set_live(&mut self, index: usize, live: bool) {
        let segment = &mut self.segments[index];
        if segment.live != live {
            segment.live = live;
            if live {
                self.live += 1;
            } else {
                self.live -= 1;
            }
        }
    }

    /// Drop the runs of the segment at `index`.
    pub(crate) fn clear_runs(&mut self, index: usize) {
        let span = &mut self.segments[index].runs;
        self.garbage += span.len as usize;
        *span = RunSpan::default();
    }

    /// Room for `len` runs for the segment at `index`, its old runs
    /// replaced: the same slots when it had `len` before, else fresh ones
    /// (the old ones are left as garbage, still readable until the next
    /// compaction). Whether the runs moved.
    #[inline]
    pub(crate) fn replace_runs(&mut self, index: usize, len: usize) -> bool {
        if self.segments[index].runs.len as usize == len {
            return false;
        }
        self.replace_runs_slow(index, len)
    }

    #[cold]
    #[inline(never)]
    fn replace_runs_slow(&mut self, index: usize, len: usize) -> bool {
        let old = self.segments[index].runs;
        self.garbage += old.len as usize;
        self.segments[index].runs = RunSpan::default();
        if self.runs.len() + len > self.runs.capacity() {
            self.compact();
            if self.runs.len() + len > self.runs.capacity() {
                self.grows += 1;
            }
        }
        let start = self.runs.len();
        self.runs.resize(start + len, RunInfo::default());
        self.segments[index].runs = RunSpan {
            start: start as u32,
            len: len as u32,
        };
        true
    }

    /// The runs of the segment at `index`, mutably.
    pub(crate) fn runs_of_mut(&mut self, index: usize) -> &mut [RunInfo] {
        let RunSpan { start, len } = self.segments[index].runs;
        &mut self.runs[start as usize..(start + len) as usize]
    }

    /// Copy every live segment's runs into the spare table, in index order,
    /// and swap the tables.
    fn compact(&mut self) {
        if self.garbage == 0 {
            return;
        }
        self.compactions += 1;
        self.spare.clear();
        for segment in &mut self.segments {
            let RunSpan { start, len } = segment.runs;
            if len == 0 {
                continue;
            }
            let at = self.spare.len() as u32;
            self.spare
                .extend_from_slice(&self.runs[start as usize..(start + len) as usize]);
            segment.runs.start = at;
        }
        std::mem::swap(&mut self.runs, &mut self.spare);
        self.garbage = 0;
    }

    /// Forget every segment and run: a FULL delta.
    pub(crate) fn clear(&mut self) {
        for segment in &mut self.segments {
            *segment = Segment::default();
        }
        self.runs.clear();
        self.garbage = 0;
        self.live = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(count: u32) -> RunInfo {
        RunInfo {
            count,
            ..RunInfo::default()
        }
    }

    #[test]
    fn same_length_rewrites_stay_in_place_and_others_compact() {
        let mut table = SegmentTable::new(4, 64);
        let replace = |table: &mut SegmentTable, index: usize, len: usize, fill: u32| {
            table.replace_runs(index, len);
            table.runs_of_mut(index).fill(run(fill));
        };
        for index in 0..4 {
            table.row(index);
            replace(&mut table, index, 8, index as u32);
        }
        assert_eq!(table.runs_held(), 32);
        replace(&mut table, 1, 8, 10);
        assert_eq!(table.runs_held(), 32, "same length: in place");
        // Growing segment 2 to 16 runs fits (48 of 64); growing it again
        // needs the garbage back.
        replace(&mut table, 2, 16, 20);
        assert_eq!(table.runs_held(), 48);
        replace(&mut table, 2, 24, 30);
        assert_eq!(table.compactions, 1);
        assert_eq!(table.grows, 0);
        assert_eq!(table.runs_held(), 48, "24 live of the old 32, then 24 more");
        assert_eq!(table.runs_of(0), &[run(0); 8]);
        assert_eq!(table.runs_of(1), &[run(10); 8]);
        assert_eq!(table.runs_of(2), &[run(30); 24]);
        assert_eq!(table.runs_of(3), &[run(3); 8]);
        assert_eq!(table.run_capacity(), 64, "nothing grew");
    }

    #[test]
    fn live_counts_follow_set_live() {
        let mut table = SegmentTable::new(2, 8);
        table.row(5);
        assert_eq!(table.len(), 6);
        assert_eq!(table.grows, 1, "index 5 is past the reservation of 2");
        table.set_live(5, true);
        table.set_live(5, true);
        assert_eq!(table.live(), 1);
        table.set_live(5, false);
        assert_eq!(table.live(), 0);
    }
}
