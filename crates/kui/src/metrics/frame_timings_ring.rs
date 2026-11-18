//! Fixed-capacity per-window FrameTimings ring (KUI v2 V0, `metrics`).
//!
//! One record per published frame, committed by whichever thread owns the
//! frame's terminal outcome: the render loop, or `RenderThread::publish` for
//! latest-wins overwrites. Storage is allocated once in [`FrameTimingsRing::new`];
//! `commit`, `amend_gpu`, `amend_gpu_cost` and `amend_presented` never
//! allocate, and readers reserve their output before taking the lock.
//!
//! Records sit in commit order, which is not `frame_id` order:
//! - The render thread commits `Submitted`, `SkippedTransient` and
//!   `SkippedOccluded` records in dequeue order, which is `frame_id` order.
//! - The UI thread commits `Overwritten` records as frames are displaced.
//!   They can interleave with the render thread's commits by any number of
//!   frames: during one long present, several later frames can be displaced
//!   and committed before the presenting frame's own record.
//!
//! A consumer that needs frame order sorts a
//! [`read_since`](FrameTimingsRing::read_since) batch by `frame_id`, or
//! filters it by outcome.

use kui_frame::timings::{DrawableReading, FrameTimings, GpuFrameTiming};
use parking_lot::Mutex;

/// Default ring capacity: about 8.5 s at 120 Hz.
pub const DEFAULT_FRAME_TIMINGS_CAPACITY: usize = 1024;

/// How many of the newest records the amendments search.
///
/// [`FrameTimingsRing::amend_gpu`] and [`FrameTimingsRing::amend_presented`]
/// look this far back. It is also the recommended `hold_back` for
/// incremental readers that want those amendments.
pub const GPU_AMEND_SCAN: usize = 32;

/// Result of [`FrameTimingsRing::read_since`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingRead {
    /// Pass back as `cursor` on the next read.
    pub next_cursor: u64,
    /// Records overwritten before this reader saw them.
    pub dropped: u64,
}

struct RingState {
    records: Box<[FrameTimings]>,
    committed: u64,
}

/// Allocation-free ring of the most recent [`FrameTimings`] records.
pub struct FrameTimingsRing {
    /// Fixed at construction, so it is read without taking the lock.
    capacity: usize,
    state: Mutex<RingState>,
}

impl FrameTimingsRing {
    /// A ring holding the latest `capacity` records.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is zero.
    pub fn new(capacity: usize) -> Self {
        assert!(capacity > 0, "FrameTimingsRing capacity must be non-zero");
        Self {
            capacity,
            state: Mutex::new(RingState {
                records: vec![FrameTimings::default(); capacity].into_boxed_slice(),
                committed: 0,
            }),
        }
    }

    /// Records the ring holds before wrapping. Does not take the lock.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records committed since construction, including overwritten ones.
    pub fn total_committed(&self) -> u64 {
        self.state.lock().committed
    }

    /// Append `record`, overwriting the oldest one when full.
    pub fn commit(&self, record: FrameTimings) {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        let index = (state.committed % capacity) as usize;
        state.records[index] = record;
        state.committed += 1;
    }

    /// Attach `gpu` to the newest record with `frame_id`, searching at most
    /// [`GPU_AMEND_SCAN`] records back. Returns whether a record matched.
    pub fn amend_gpu(&self, frame_id: u64, gpu: GpuFrameTiming) -> bool {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        let scan = state.committed.min(capacity).min(GPU_AMEND_SCAN as u64);
        for back in 1..=scan {
            let index = ((state.committed - back) % capacity) as usize;
            if state.records[index].frame_id == frame_id {
                state.records[index].gpu = Some(gpu);
                return true;
            }
        }
        false
    }

    /// Set the GPU cost of the newest record with `frame_id`, in ns,
    /// searching at most [`GPU_AMEND_SCAN`] records back, as
    /// [`Self::amend_gpu`] does. Returns whether a record matched.
    ///
    /// The cost arrives with a later frame's present, one to four frames
    /// after the record was committed; until then a reader sees `None`.
    pub fn amend_gpu_cost(&self, frame_id: u64, gpu_cost_ns: u64) -> bool {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        let scan = state.committed.min(capacity).min(GPU_AMEND_SCAN as u64);
        for back in 1..=scan {
            let index = ((state.committed - back) % capacity) as usize;
            if state.records[index].frame_id == frame_id {
                state.records[index].gpu_cost_ns = Some(gpu_cost_ns);
                return true;
            }
        }
        false
    }

    /// Apply a drawable's presented `reading` to the newest record with
    /// `frame_id`, searching at most [`GPU_AMEND_SCAN`] records back, as
    /// [`Self::amend_gpu`] does. Returns a copy of the amended record, or
    /// `None` when no record matched.
    ///
    /// The reading arrives one to three refreshes after the record was
    /// committed with its present-call lower bound; until then a reader
    /// sees that bound, under `PresentCallLowerBound`.
    pub fn amend_presented(&self, frame_id: u64, reading: DrawableReading) -> Option<FrameTimings> {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        let scan = state.committed.min(capacity).min(GPU_AMEND_SCAN as u64);
        for back in 1..=scan {
            let index = ((state.committed - back) % capacity) as usize;
            if state.records[index].frame_id == frame_id {
                state.records[index].apply_drawable_reading(reading);
                return Some(state.records[index]);
            }
        }
        None
    }

    /// Append records committed at sequence numbers `>= cursor` to `out`,
    /// oldest first, leaving the newest `hold_back` records unread.
    ///
    /// "Oldest first" is commit order, not `frame_id` order: `Overwritten`
    /// records can interleave with the render thread's by any number of
    /// frames (see the module docs). Sort the batch by `frame_id`, or filter
    /// it by outcome, when frame order matters.
    ///
    /// `out` is reserved for the largest possible read before the lock is
    /// taken, so a reader never grows its `Vec` while holding the lock the
    /// render thread commits under. Callers should reuse one `Vec`,
    /// pre-sized with [`capacity`](Self::capacity) and cleared between
    /// reads, so that the reservation never allocates either.
    ///
    /// The cursor only moves forward, so each record is read or reported as
    /// dropped exactly once. A `hold_back` of [`capacity`](Self::capacity)
    /// or more reads nothing: the cursor then advances only past records
    /// that have already left the ring, so a reader that keeps `hold_back`
    /// that large sees every record reported as dropped. A `cursor` ahead
    /// of [`total_committed`](Self::total_committed) is kept as-is: nothing
    /// is read or dropped, and `next_cursor == cursor`.
    pub fn read_since(&self, cursor: u64, hold_back: u64, out: &mut Vec<FrameTimings>) -> RingRead {
        let capacity = self.capacity as u64;
        let hold_back = hold_back.min(capacity);
        out.reserve(self.capacity - hold_back as usize);
        let state = self.state.lock();
        let oldest = state.committed.saturating_sub(capacity);
        let end = state.committed.saturating_sub(hold_back);
        let start = cursor.max(oldest);
        for sequence in start..end {
            out.push(state.records[(sequence % capacity) as usize]);
        }
        RingRead {
            next_cursor: end.max(cursor),
            dropped: oldest.saturating_sub(cursor),
        }
    }

    /// Append the newest `max` records to `out`, oldest first.
    ///
    /// As in [`read_since`](Self::read_since), `out` is reserved before the
    /// lock is taken. Callers should reuse one `Vec`, pre-sized with
    /// [`capacity`](Self::capacity) and cleared between reads.
    pub fn latest(&self, max: usize, out: &mut Vec<FrameTimings>) {
        let capacity = self.capacity as u64;
        out.reserve(max.min(self.capacity));
        let state = self.state.lock();
        let take = state.committed.min(capacity).min(max as u64);
        for sequence in state.committed - take..state.committed {
            out.push(state.records[(sequence % capacity) as usize]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(frame_id: u64) -> FrameTimings {
        FrameTimings::new(frame_id)
    }

    fn ids(records: &[FrameTimings]) -> Vec<u64> {
        records.iter().map(|record| record.frame_id).collect()
    }

    #[test]
    fn reads_every_record_in_commit_order_before_wraparound() {
        let ring = FrameTimingsRing::new(4);
        for frame_id in 1..=3 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        let read = ring.read_since(0, 0, &mut out);
        assert_eq!(
            read,
            RingRead {
                next_cursor: 3,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [1, 2, 3]);
        assert_eq!(ring.total_committed(), 3);
        assert_eq!(ring.capacity(), 4);
    }

    #[test]
    fn wraparound_reports_records_dropped_before_the_reader_caught_up() {
        let ring = FrameTimingsRing::new(4);
        for frame_id in 1..=10 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        let read = ring.read_since(0, 0, &mut out);
        assert_eq!(
            read,
            RingRead {
                next_cursor: 10,
                dropped: 6,
            }
        );
        assert_eq!(ids(&out), [7, 8, 9, 10]);

        out.clear();
        ring.commit(record(11));
        let next = ring.read_since(read.next_cursor, 0, &mut out);
        assert_eq!(
            next,
            RingRead {
                next_cursor: 11,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [11]);
    }

    #[test]
    fn hold_back_leaves_the_newest_records_for_gpu_amendment() {
        let ring = FrameTimingsRing::new(8);
        for frame_id in 1..=5 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        let read = ring.read_since(0, 2, &mut out);
        assert_eq!(
            read,
            RingRead {
                next_cursor: 3,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [1, 2, 3]);
    }

    #[test]
    fn hold_back_at_capacity_reads_nothing_and_never_double_counts_drops() {
        let ring = FrameTimingsRing::new(4);
        for frame_id in 1..=6 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        let first = ring.read_since(0, 10, &mut out);
        assert_eq!(
            first,
            RingRead {
                next_cursor: 2,
                dropped: 2,
            },
            "the cursor only passes records that already left the ring"
        );
        assert!(out.is_empty(), "a hold_back >= capacity reads nothing");

        for frame_id in 7..=10 {
            ring.commit(record(frame_id));
        }
        let second = ring.read_since(first.next_cursor, 10, &mut out);
        assert_eq!(
            second,
            RingRead {
                next_cursor: 6,
                dropped: 4,
            },
            "records 1-2 were reported once already; only 3-6 are new drops"
        );
        assert!(out.is_empty());

        let third = ring.read_since(second.next_cursor, 0, &mut out);
        assert_eq!(
            third,
            RingRead {
                next_cursor: 10,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [7, 8, 9, 10]);
        assert_eq!(
            first.dropped + second.dropped + third.dropped + out.len() as u64,
            ring.total_committed(),
            "every record is read or dropped exactly once"
        );
    }

    #[test]
    fn growing_hold_back_never_moves_the_cursor_backwards() {
        let ring = FrameTimingsRing::new(8);
        for frame_id in 1..=5 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        let first = ring.read_since(0, 1, &mut out);
        assert_eq!(
            first,
            RingRead {
                next_cursor: 4,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [1, 2, 3, 4]);

        out.clear();
        let second = ring.read_since(first.next_cursor, 3, &mut out);
        assert_eq!(
            second,
            RingRead {
                next_cursor: 4,
                dropped: 0,
            },
            "a larger hold_back keeps the cursor where it was"
        );
        assert!(out.is_empty(), "nothing already read is re-read");

        let third = ring.read_since(second.next_cursor, 0, &mut out);
        assert_eq!(
            third,
            RingRead {
                next_cursor: 5,
                dropped: 0,
            }
        );
        assert_eq!(ids(&out), [5], "only the unread record follows");
    }

    #[test]
    fn amend_gpu_reaches_exactly_gpu_amend_scan_records_and_the_newest_duplicate() {
        let ring = FrameTimingsRing::new(64);
        // Frame ids equal commit sequence numbers 0..=40, so the record
        // `back` commits from the newest has frame_id 41 - back.
        for frame_id in 0..=40 {
            ring.commit(record(frame_id));
        }
        let gpu = GpuFrameTiming {
            frame_id: 0,
            pass_count: 1,
            degenerate_pass_count: 0,
            busy_ns: 500_000,
            span_ns: 600_000,
        };
        let back_33 = 41 - 33;
        let back_32 = 41 - 32;
        assert!(
            !ring.amend_gpu(back_33, gpu),
            "a record 33 commits back is outside the scan"
        );
        assert!(
            ring.amend_gpu(back_32, gpu),
            "a record exactly GPU_AMEND_SCAN commits back is inside it"
        );
        let mut out = Vec::new();
        ring.latest(64, &mut out);
        assert_eq!(out[back_33 as usize].gpu, None);
        assert_eq!(out[back_32 as usize].gpu, Some(gpu));

        let duplicates = FrameTimingsRing::new(8);
        for frame_id in [1, 7, 2, 7, 3] {
            duplicates.commit(record(frame_id));
        }
        assert!(duplicates.amend_gpu(7, gpu));
        out.clear();
        duplicates.latest(8, &mut out);
        assert_eq!(ids(&out), [1, 7, 2, 7, 3]);
        assert_eq!(out[1].gpu, None, "the older duplicate is left alone");
        assert_eq!(
            out[3].gpu,
            Some(gpu),
            "only the newest duplicate is amended"
        );
    }

    #[test]
    fn latest_returns_the_newest_records_oldest_first() {
        let ring = FrameTimingsRing::new(4);
        for frame_id in 1..=6 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        ring.latest(2, &mut out);
        assert_eq!(ids(&out), [5, 6]);
    }

    #[test]
    fn amend_gpu_updates_the_matching_recent_record() {
        let ring = FrameTimingsRing::new(8);
        for frame_id in 1..=5 {
            ring.commit(record(frame_id));
        }
        let gpu = GpuFrameTiming {
            frame_id: 4,
            pass_count: 2,
            degenerate_pass_count: 0,
            busy_ns: 900_000,
            span_ns: 1_000_000,
        };
        assert!(ring.amend_gpu(4, gpu));
        assert!(
            !ring.amend_gpu(99, gpu),
            "unknown frame ids are reported, not invented"
        );
        let mut out = Vec::new();
        ring.latest(8, &mut out);
        assert_eq!(
            out.iter()
                .find(|record| record.frame_id == 4)
                .and_then(|record| record.gpu),
            Some(gpu)
        );
    }

    #[test]
    fn amend_presented_sets_the_drawable_reading_on_the_matching_record() {
        use kui_frame::timings::{DrawableReading, FrameStage, PresentedSource, timing_epoch};

        let ring = FrameTimingsRing::new(8);
        for frame_id in 1..=5 {
            let mut record = record(frame_id);
            record.set_stamp(
                FrameStage::PresentCalled,
                timing_epoch() + std::time::Duration::from_millis(frame_id),
            );
            record.set_presented_lower_bound();
            ring.commit(record);
        }
        let amended = ring
            .amend_presented(3, DrawableReading::Presented(25_000_000))
            .expect("frame 3 is in the ring");
        assert_eq!(
            (amended.frame_id, amended.presented_ns),
            (3, 25_000_000),
            "the copy is the amended record"
        );
        assert!(ring.amend_presented(4, DrawableReading::Missing).is_some());
        assert!(
            ring.amend_presented(99, DrawableReading::Missing).is_none(),
            "an unknown frame is reported, not invented"
        );
        let mut out = Vec::new();
        ring.latest(8, &mut out);
        let sources: Vec<_> = out.iter().map(|record| record.presented_source).collect();
        assert_eq!(
            sources,
            [
                PresentedSource::PresentCallLowerBound,
                PresentedSource::PresentCallLowerBound,
                PresentedSource::DrawablePresentedTime,
                PresentedSource::DrawableMissing,
                PresentedSource::PresentCallLowerBound,
            ]
        );
        assert_eq!(out[2].presented_ns, 25_000_000);
        assert_eq!(
            out[3].presented_ns,
            out[3].stamps_ns[FrameStage::PresentCalled.index()]
        );
    }

    #[test]
    fn amend_presented_misses_a_record_older_than_the_scan() {
        use kui_frame::timings::{DrawableReading, PresentedSource};

        let ring = FrameTimingsRing::new(64);
        for frame_id in 0..=40 {
            ring.commit(record(frame_id));
        }
        let back_33 = 41 - 33;
        assert!(
            ring.amend_presented(back_33, DrawableReading::Presented(7))
                .is_none()
        );
        assert!(
            ring.amend_presented(41 - 32, DrawableReading::Presented(7))
                .is_some()
        );
        let mut out = Vec::new();
        ring.latest(64, &mut out);
        assert_eq!(
            out[back_33 as usize].presented_source,
            PresentedSource::None
        );
    }

    #[test]
    fn amend_gpu_cost_sets_the_matching_record_and_misses_an_old_one() {
        let ring = FrameTimingsRing::new(64);
        for frame_id in 0..40 {
            ring.commit(record(frame_id));
        }
        assert!(ring.amend_gpu_cost(37, 900_000));
        assert!(
            !ring.amend_gpu_cost(3, 900_000),
            "frame 3 is older than the scan"
        );
        let mut records = Vec::new();
        ring.latest(4, &mut records);
        let costs: Vec<(u64, Option<u64>)> = records
            .iter()
            .map(|record| (record.frame_id, record.gpu_cost_ns))
            .collect();
        assert_eq!(
            costs,
            [(36, None), (37, Some(900_000)), (38, None), (39, None)]
        );
    }

    #[test]
    fn commit_and_amend_are_allocation_free_after_construction() {
        let ring = FrameTimingsRing::new(64);
        let before = crate::alloc_counter::thread_snapshot();
        for frame_id in 0..10_000 {
            ring.commit(record(frame_id));
        }
        let _ = ring.amend_gpu(9_999, GpuFrameTiming::default());
        let _ = ring.amend_presented(9_998, kui_frame::timings::DrawableReading::Missing);
        let _ = ring.amend_gpu_cost(9_997, 1_200_000);
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert!(
            delta.is_zero(),
            "steady-state commits must not allocate: {delta:?}"
        );
    }

    #[test]
    #[should_panic(expected = "capacity must be non-zero")]
    fn zero_capacity_is_rejected() {
        let _ = FrameTimingsRing::new(0);
    }
}
