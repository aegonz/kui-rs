//! What a windowed run's per-frame records cost while it measures.
//!
//! The window commits each frame's record to its ring; the run's driver
//! copies the new ones out about once a millisecond into one buffer
//! reserved before the interval. Neither side allocates per frame, whether
//! or not the run writes the records out: the conversion and the file come
//! after the interval, and only with `--frames-out`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui::WindowSessionId;
use kui::alloc_counter::{SystemCountingAllocator, thread_snapshot};
use kui::metrics::{DEFAULT_FRAME_TIMINGS_CAPACITY, WindowTimings};
use kui_canary::scene::T3Script;
use kui_canary::t3::frames::FrameLog;
use kui_canary::t3::stages::InputStageSection;
use kui_frame::timings::{DrawableReading, FrameOutcome, FrameStage, FrameTimings, stamp_ns};
use kui_perf_harness::frame_timings::WindowTimingsReader;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const FRAMES: u64 = 2_400;

fn frame(frame_id: u64, at: Instant) -> FrameTimings {
    let mut record = FrameTimings::new(frame_id);
    record.slot_index = frame_id;
    record.outcome = FrameOutcome::Submitted;
    record.input_count = 1;
    record.input_newest_ns = stamp_ns(at);
    record.input_oldest_ns = record.input_newest_ns;
    record.input_newest_received_ns = stamp_ns(at + Duration::from_micros(200));
    record.input_newest_dequeued_ns = stamp_ns(at + Duration::from_micros(250));
    for (offset, stage) in FrameStage::ALL.into_iter().enumerate() {
        record.set_stamp(
            stage,
            at + Duration::from_micros(1_000 + 100 * offset as u64),
        );
    }
    // The frame step starts after ProduceStart, before Rebuilt.
    record.step_start_ns = stamp_ns(at + Duration::from_micros(1_050));
    record.set_presented_lower_bound();
    record
}

#[test]
fn copying_the_interval_s_records_allocates_nothing_per_frame() {
    let hub = Arc::new(WindowTimings::new(
        WindowSessionId::next(),
        Duration::from_nanos(8_333_333),
        DEFAULT_FRAME_TIMINGS_CAPACITY,
    ));
    let base = Instant::now();
    let records = FRAMES as usize * 2 + DEFAULT_FRAME_TIMINGS_CAPACITY;
    let mut reader = WindowTimingsReader::try_start_with_capacity(Arc::clone(&hub), base, records)
        .expect("reserved before the interval");
    let reserved = reader.records_capacity();
    let before = thread_snapshot();
    for frame_id in 1..=FRAMES {
        let at = base + Duration::from_nanos(frame_id * 8_333_333);
        hub.commit_frame(frame(frame_id, at));
        hub.ring().amend_presented(
            frame_id,
            DrawableReading::Presented(stamp_ns(at + Duration::from_millis(12))),
        );
        // The driver polls about once a millisecond: several polls a frame.
        reader.poll();
        reader.poll();
    }
    let measured = thread_snapshot().delta_since(before);
    assert!(
        measured.is_zero(),
        "committing, amending and copying {FRAMES} records allocated: {measured:?}"
    );
    assert_eq!(reader.records_capacity(), reserved, "the buffer never grew");

    // After the interval: the breakdown always, the log only when asked.
    let (section, kept) = reader.finish_with_records(Instant::now());
    assert_eq!(section.records, FRAMES);
    let stages = InputStageSection::from_records(&kept);
    assert_eq!(stages.complete_frames, FRAMES);
    let log = FrameLog::from_records(T3Script::LiveTicks, [1, 2], 0, &kept);
    assert_eq!(log.frames.len() as u64, FRAMES);
}
