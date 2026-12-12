//! Fixed-capacity per-window FrameTimings ring (KUI v2 V0, `metrics`).
//!
//! One record per frame the window loop ends, in the order it ends them,
//! which is `frame_id` order. Storage is allocated once in
//! [`FrameTimingsRing::new`]; `commit`, `commit_with_gpu`, `amend_presented`,
//! and `amend_gpu` never allocate, and [`FrameTimingsRing::latest`] reserves
//! its output before taking the lock.

use std::num::NonZeroU32;

use kui_frame::timings::{DrawableReading, FrameTimings, PaceSample};
use parking_lot::Mutex;

use crate::graphics::gpu_completion::FrameGpuCost;

/// How many of the newest records [`FrameTimingsRing::amend_presented`]
/// searches.
const AMEND_SCAN: usize = 32;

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

    /// Records committed since construction, including overwritten ones.
    pub fn total_committed(&self) -> u64 {
        self.state.lock().committed
    }

    /// Append `record`, overwriting the oldest one when full.
    pub fn commit(&self, record: FrameTimings) {
        self.commit_with_gpu(record, &[]);
    }

    /// Amend completed earlier frames from `gpu_done` and append `record` under
    /// a single ring lock, overwriting the oldest record when full.
    ///
    /// Never allocates after construction.
    pub fn commit_with_gpu(&self, record: FrameTimings, gpu_done: &[FrameGpuCost]) {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        for done in gpu_done {
            let gpu_ns = u64::try_from(done.cost.as_nanos()).unwrap_or(u64::MAX);
            let late_ns = done.late_start.map(|late| {
                let ns = u32::try_from(late.as_nanos()).unwrap_or(u32::MAX);
                NonZeroU32::new(ns).unwrap_or(NonZeroU32::MIN)
            });
            let _ = Self::amend_gpu_locked(&mut state, capacity, done.frame_id, gpu_ns, late_ns);
        }
        let index = (state.committed % capacity) as usize;
        state.records[index] = record;
        state.committed += 1;
    }

    fn amend_gpu_locked(
        state: &mut RingState,
        capacity: u64,
        frame_id: u64,
        gpu_cost_ns: u64,
        late_start_ns: Option<NonZeroU32>,
    ) -> Option<FrameTimings> {
        let scan = state.committed.min(capacity).min(AMEND_SCAN as u64);
        for back in 1..=scan {
            let index = ((state.committed - back) % capacity) as usize;
            if state.records[index].frame_id == frame_id {
                state.records[index].gpu_cost_ns = Some(gpu_cost_ns);
                if late_start_ns.is_some() {
                    state.records[index].gpu_late_start_ns = late_start_ns;
                }
                return Some(state.records[index]);
            }
        }
        None
    }

    /// Apply a drawable's presented `reading`, and the pacer's reading of
    /// the frame when it read one (`pace`, F-451), to the newest record
    /// with `frame_id`, searching at most 32 records back (`AMEND_SCAN`).
    /// Returns a copy of the amended record, or `None` when no record
    /// matched. One lock for both.
    ///
    /// The reading arrives one to three refreshes after the record was
    /// committed with its present-call lower bound; until then a reader
    /// sees that bound, under `PresentCallLowerBound`, and a paced record
    /// reads [`PaceSample::Unread`].
    pub fn amend_presented(
        &self,
        frame_id: u64,
        reading: DrawableReading,
        pace: Option<PaceSample>,
    ) -> Option<FrameTimings> {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        let scan = state.committed.min(capacity).min(AMEND_SCAN as u64);
        for back in 1..=scan {
            let index = ((state.committed - back) % capacity) as usize;
            let record = &mut state.records[index];
            if record.frame_id == frame_id {
                record.apply_drawable_reading(reading);
                if let Some(pace) = pace {
                    record.pace = pace;
                }
                return Some(*record);
            }
        }
        None
    }

    /// Record the measured GPU completion cost `gpu_cost_ns` on the newest
    /// record with `frame_id`, searching at most 32 records back
    /// (`AMEND_SCAN`). Returns a copy of the amended record, or `None` when
    /// no record matched.
    ///
    /// GPU completion arrives on a later frame's present (1–4 frames after
    /// commit); until then, and off Metal, [`FrameTimings::gpu_cost_ns`] stays
    /// `None`.
    pub fn amend_gpu(&self, frame_id: u64, gpu_cost_ns: u64) -> Option<FrameTimings> {
        let capacity = self.capacity as u64;
        let mut state = self.state.lock();
        Self::amend_gpu_locked(&mut state, capacity, frame_id, gpu_cost_ns, None)
    }

    /// Append the newest `max` records to `out`, oldest first. `out` is
    /// reserved before the lock is taken; a caller that reuses one `Vec`,
    /// cleared between reads, allocates nothing once it has grown.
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
    fn a_full_ring_keeps_the_newest_records_in_commit_order() {
        let ring = FrameTimingsRing::new(4);
        for frame_id in 1..=10 {
            ring.commit(record(frame_id));
        }
        let mut out = Vec::new();
        ring.latest(8, &mut out);
        assert_eq!(ids(&out), [7, 8, 9, 10]);
        assert_eq!(ring.total_committed(), 10);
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
        let read = PaceSample::Read { late: 2, floor: 2 };
        let amended = ring
            .amend_presented(3, DrawableReading::Presented(25_000_000), Some(read))
            .expect("frame 3 is in the ring");
        assert_eq!(
            (amended.frame_id, amended.presented_ns, amended.pace),
            (3, 25_000_000, read),
            "the copy is the amended record, with the pacer's reading"
        );
        assert!(
            ring.amend_presented(4, DrawableReading::Missing, None)
                .is_some()
        );
        assert!(
            ring.amend_presented(99, DrawableReading::Missing, Some(read))
                .is_none(),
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
        let paces: Vec<_> = out.iter().map(|record| record.pace).collect();
        assert_eq!(
            paces,
            [
                PaceSample::Unpaced,
                PaceSample::Unpaced,
                read,
                PaceSample::Unpaced,
                PaceSample::Unpaced,
            ],
            "only the reading the pacer read is amended"
        );
        assert_eq!(
            out[3].presented_ns,
            out[3].stamps_ns[FrameStage::PresentCalled.index()]
        );
    }

    /// F-451: the record's pacer reading serializes as its variant's name,
    /// or an object with its two counts, for the record readers.
    #[test]
    fn a_records_pace_sample_serializes_by_its_variant() {
        let mut record = record(1);
        let pace = |record: &FrameTimings| {
            serde_json::to_value(record).expect("a record serializes")["pace"].clone()
        };
        assert_eq!(pace(&record), serde_json::json!("Unpaced"));
        record.pace = PaceSample::Unread;
        assert_eq!(pace(&record), serde_json::json!("Unread"));
        record.pace = PaceSample::Read { late: 3, floor: 2 };
        assert_eq!(
            pace(&record),
            serde_json::json!({ "Read": { "late": 3, "floor": 2 } })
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
            ring.amend_presented(back_33, DrawableReading::Presented(7), None)
                .is_none()
        );
        assert!(
            ring.amend_presented(41 - 32, DrawableReading::Presented(7), None)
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
    fn amend_gpu_sets_the_gpu_cost_on_the_matching_record() {
        let ring = FrameTimingsRing::new(8);
        for frame_id in 1..=5 {
            ring.commit(record(frame_id));
        }
        let amended = ring
            .amend_gpu(3, 1_234_567)
            .expect("frame 3 is in the ring");
        assert_eq!(
            (amended.frame_id, amended.gpu_cost_ns),
            (3, Some(1_234_567))
        );
        assert!(
            ring.amend_gpu(99, 500_000).is_none(),
            "an unknown frame is reported, not invented"
        );
        let mut out = Vec::new();
        ring.latest(8, &mut out);
        assert_eq!(out[2].gpu_cost_ns, Some(1_234_567));
        assert_eq!(out[3].gpu_cost_ns, None);
    }

    #[test]
    fn amend_gpu_misses_a_record_older_than_the_scan() {
        let ring = FrameTimingsRing::new(64);
        for frame_id in 0..=40 {
            ring.commit(record(frame_id));
        }
        let back_33 = 41 - 33;
        assert!(ring.amend_gpu(back_33, 999).is_none());
        assert!(ring.amend_gpu(41 - 32, 999).is_some());
        let mut out = Vec::new();
        ring.latest(64, &mut out);
        assert_eq!(out[back_33 as usize].gpu_cost_ns, None);
    }

    #[test]
    fn commit_with_gpu_amends_earlier_records_and_appends_under_one_lock() {
        use std::time::Duration;

        let ring = FrameTimingsRing::new(8);
        ring.commit(record(1));
        ring.commit(record(2));
        ring.commit_with_gpu(
            record(3),
            &[
                FrameGpuCost {
                    frame_id: 1,
                    cost: Duration::from_micros(320),
                    late_start: None,
                },
                FrameGpuCost {
                    frame_id: 2,
                    cost: Duration::from_micros(410),
                    late_start: Some(Duration::from_micros(270)),
                },
            ],
        );
        let mut out = Vec::new();
        ring.latest(8, &mut out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].gpu_cost_ns, Some(320_000));
        assert_eq!(out[1].gpu_cost_ns, Some(410_000));
        assert_eq!(out[2].gpu_cost_ns, None);
        assert_eq!(
            [0, 1, 2].map(|at| out[at].gpu_late_start_ns.map(NonZeroU32::get)),
            [None, Some(270_000), None],
            "a late start is amended with its frame's cost, and only where read"
        );
        // A cost amended alone keeps the late start already read.
        assert!(ring.amend_gpu(2, 415_000).is_some());
        out.clear();
        ring.latest(8, &mut out);
        assert_eq!(
            (
                out[1].gpu_cost_ns,
                out[1].gpu_late_start_ns.map(NonZeroU32::get)
            ),
            (Some(415_000), Some(270_000))
        );
        // A late start past `u32::MAX` ns saturates; one of 0 reads 1 ns.
        ring.commit_with_gpu(
            record(4),
            &[FrameGpuCost {
                frame_id: 3,
                cost: Duration::from_secs(6),
                late_start: Some(Duration::from_secs(5)),
            }],
        );
        ring.commit_with_gpu(
            record(5),
            &[FrameGpuCost {
                frame_id: 4,
                cost: Duration::from_micros(90),
                late_start: Some(Duration::ZERO),
            }],
        );
        out.clear();
        ring.latest(8, &mut out);
        assert_eq!(
            [2, 3].map(|at| out[at].gpu_late_start_ns),
            [Some(NonZeroU32::MAX), Some(NonZeroU32::MIN)]
        );
    }

    #[test]
    fn commit_and_amend_are_allocation_free_after_construction() {
        use std::time::Duration;

        let ring = FrameTimingsRing::new(64);
        let done = [FrameGpuCost {
            frame_id: 9_998,
            cost: Duration::from_micros(420),
            late_start: None,
        }];
        let before = crate::alloc_counter::thread_snapshot();
        for frame_id in 0..10_000 {
            ring.commit(record(frame_id));
        }
        ring.commit_with_gpu(record(10_000), &done);
        let _ = ring.amend_presented(9_998, DrawableReading::Missing, None);
        let _ = ring.amend_gpu(9_999, 430_000);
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
