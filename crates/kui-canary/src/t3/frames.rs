//! Per-frame records of a windowed run (`kui-canary t3 --frames-out`).
//!
//! The run's driver thread already copies every FrameTimings record out of
//! the window's ring into one buffer, reserved before the measured interval
//! for the run's expected frame count, so the copy is a bounded `memcpy`
//! per frame with no allocation. Nothing here runs until the interval and
//! the window have ended: [`FrameLog::from_records`] converts the buffer and
//! [`write_frame_log`] writes it, only when the option asks for the file.
//!
//! Every time is nanoseconds since the process's timing epoch
//! ([`kui_frame::timings::timing_epoch`], a `std::time::Instant`:
//! `CLOCK_UPTIME_RAW` on macOS). The host converts an input's OS event time
//! (`NSEvent.timestamp`) onto that clock when it stamps the event, and the
//! drawing thread converts a drawable's presented time (`presentedTime`,
//! host-time seconds) onto it through kui-frame's host clock, resampled at
//! most once a second. A time that was not taken is `null`, never 0.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use kui_frame::timings::{FrameGroup, FrameOutcome, FrameStage, FrameTimings, PresentedSource};
use serde::{Deserialize, Serialize};

use crate::scene::T3Script;
use crate::t3::latch::gpu_term_check_ns;
use crate::t3::stages::OsTimeCause;

/// Version of [`FrameLog`].
///
/// 4: each record carries the late latch's terms ([`LatchRecord`]).
pub const FRAME_LOG_VERSION: u32 = 4;

/// The clock every time in a [`FrameLog`] is on.
pub const FRAME_LOG_CLOCK: &str = "ns since the process timing epoch (std::time::Instant, \
     CLOCK_UPTIME_RAW on macOS); OS event times are converted onto it by the host's event \
     clock, drawable presented times by kui-frame's host clock (resampled at most once a second)";

/// What a frame record cannot say yet, and where the framework would have to
/// take it.
pub const NOT_RECORDED: [NotRecorded; 1] = [NotRecorded {
    field: "slot_missed",
    place: "a missed slot is a slot with demand and no present, counted when the slot \
                closes (kui::metrics::LinkSlotAccountant), not a property of one frame; per \
                frame, slot_gap and refreshes_after_target are what the record shows",
}];

/// A field a [`FrameRecord`] lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct NotRecorded {
    /// The field.
    pub field: &'static str,
    /// Why, and where it would be taken.
    pub place: &'static str,
}

/// A record's terminal outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordOutcome {
    /// `Queue::present` returned.
    Presented,
    /// The acquire failed transiently.
    SkippedTransient,
    /// The window was occluded.
    SkippedOccluded,
    /// Its damage was empty, so nothing was presented.
    SkippedEmptyDamage,
    /// A newer frame replaced it in the mailbox before the drawing thread
    /// took it; that frame carries its input.
    Replaced,
    /// Not terminal: a framework bug, kept rather than dropped.
    Pending,
}

impl From<FrameOutcome> for RecordOutcome {
    fn from(outcome: FrameOutcome) -> Self {
        match outcome {
            FrameOutcome::Submitted => Self::Presented,
            FrameOutcome::SkippedTransient => Self::SkippedTransient,
            FrameOutcome::SkippedOccluded => Self::SkippedOccluded,
            FrameOutcome::SkippedEmptyDamage => Self::SkippedEmptyDamage,
            FrameOutcome::Overwritten => Self::Replaced,
            FrameOutcome::Pending => Self::Pending,
        }
    }
}

/// The group of a record's class (`kui_frame::timings::FrameClass::group`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordGroup {
    /// It repainted its damage only.
    PaintOnly,
    /// It reconciled, changed the tree or an overlay, or laid out.
    Reconciled,
    /// It did neither but redrew the whole frame.
    FullDamage,
}

impl From<FrameGroup> for RecordGroup {
    fn from(group: FrameGroup) -> Self {
        match group {
            FrameGroup::PaintOnly => Self::PaintOnly,
            FrameGroup::Reconciled => Self::Reconciled,
            FrameGroup::FullDamage => Self::FullDamage,
        }
    }
}

/// Where a record's on-screen time stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlassSource {
    /// `presented_ns` is the drawable's own presented time.
    Exact,
    /// The drawable reported no time.
    Missing,
    /// Its reading had not arrived when the run ended.
    NotArrived,
    /// The frame was never presented.
    NotPresented,
}

/// The newest input a frame answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnsweredInput {
    /// Redraw-requesting inputs folded into the frame.
    pub count: u32,
    /// The newest input's event time: the OS event time, or its receipt for
    /// input without one (injected input).
    pub event_ns: u64,
    /// When the host's main thread received it; `null` in a record from
    /// before the receipt was carried.
    pub received_ns: Option<u64>,
    /// When the window task dequeued it.
    pub dequeued_ns: Option<u64>,
    /// The oldest input's event time.
    pub oldest_event_ns: u64,
    /// When the host's main thread received the oldest input.
    pub oldest_received_ns: Option<u64>,
    /// What the host knew of the newest input's OS event time.
    pub os_time: OsTimeCause,
    /// The OS time the host did not use, for a stale, rejected or skewed
    /// stamp.
    pub unused_os_event_ns: Option<u64>,
    /// The newest input came from a frame this one displaced: the frame
    /// answered no input of its own.
    pub carried: bool,
    /// Frames whose input this one folded in when it displaced them.
    pub folded_frames: u32,
}

/// What the late latch took and computed for one frame (L4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatchRecord {
    /// u: the step's start to its first reading after the publish returned.
    pub latch_ui_ns: Option<u64>,
    /// r: the drawing thread's check plus its render to the present call's
    /// return, the acquire wait left out.
    pub render_cost_ns: Option<u64>,
    /// The measured GPU cost, from the submit's return.
    pub gpu_cost_ns: Option<u64>,
    /// g: the latch's GPU term.
    pub latch_gpu_ns: Option<u64>,
    /// u + r + g, once the latch joined the frame.
    pub latch_sample_ns: Option<u64>,
    /// The estimate the slot's latch point was computed from.
    pub latch_estimate_ns: Option<u64>,
    /// The reserve the slot's latch point left after the estimate.
    pub latch_reserve_ns: Option<u64>,
    /// The slot's latch point L(k), on the log's clock.
    pub latch_point_ns: Option<u64>,
    /// `gpu_cost_ns − latch_gpu_ns − (present_called_ns − submitted_ns)`:
    /// near zero unless the term was capped or fixed.
    pub gpu_check_ns: Option<i64>,
}

impl LatchRecord {
    fn of(record: &FrameTimings) -> Self {
        Self {
            latch_ui_ns: record.latch_ui_ns,
            render_cost_ns: record.render_cost_ns,
            gpu_cost_ns: record.gpu_cost_ns,
            latch_gpu_ns: record.latch_gpu_ns,
            latch_sample_ns: record.latch_sample_ns(),
            latch_estimate_ns: record.latch_estimate_ns,
            latch_reserve_ns: record.latch_reserve_ns,
            latch_point_ns: record.latch_point_ns,
            gpu_check_ns: gpu_term_check_ns(record),
        }
    }
}

/// One frame of a windowed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameRecord {
    /// The window's frame counter.
    pub frame_id: u64,
    /// The scheduler slot the frame was produced for.
    pub slot_index: u64,
    /// Slots since the previous presented frame's (1 = the next slot);
    /// `null` for the first presented frame and for a frame not presented.
    pub slot_gap: Option<u64>,
    /// The frame's outcome.
    pub outcome: RecordOutcome,
    /// The frame's class as its step recorded it
    /// (`kui_frame::timings::FrameClass`), as its bits.
    pub frame_class: u16,
    /// The group of that class.
    pub frame_group: RecordGroup,
    /// Taken in place of the frame the drawing thread woke for: its
    /// `dequeued_ns` precedes its own `published_ns`.
    pub swapped_after_acquire: bool,
    /// The newest input the frame answers, if any.
    pub input: Option<AnsweredInput>,
    /// App thread: the producing iteration's loop-top clock read.
    pub produce_start_ns: Option<u64>,
    /// App thread: the frame step began, after the iteration's event batch.
    pub step_start_ns: Option<u64>,
    /// App thread: the rebuild returned.
    pub rebuilt_ns: Option<u64>,
    /// App thread: layout and scene sync finished.
    pub laid_out_ns: Option<u64>,
    /// App thread: primitives recorded.
    pub recorded_ns: Option<u64>,
    /// App thread: handed to the drawing thread's mailbox (its work ends).
    pub published_ns: Option<u64>,
    /// Drawing thread: woke for the slot.
    pub dequeued_ns: Option<u64>,
    /// Drawing thread: took this frame from the mailbox.
    pub taken_ns: Option<u64>,
    /// Drawing thread: the damage diff finished.
    pub damage_diffed_ns: Option<u64>,
    /// Drawing thread: the drawable was acquired.
    pub acquired_ns: Option<u64>,
    /// Drawing thread: the commands were encoded.
    pub encoded_ns: Option<u64>,
    /// Drawing thread: `Queue::submit` returned.
    pub submitted_ns: Option<u64>,
    /// Drawing thread: `Queue::present` returned.
    pub present_called_ns: Option<u64>,
    /// The drawable's presented time, when `glass` is `exact`.
    pub presented_ns: Option<u64>,
    /// Where the presented time stands.
    pub glass: GlassSource,
    /// The refresh the frame aimed at, V(k+1).
    pub target_ns: Option<u64>,
    /// The display's native refresh period.
    pub refresh_period_ns: Option<u64>,
    /// Refreshes between the target and the presented time, rounded.
    pub refreshes_after_target: Option<i64>,
    /// Work its rebuild and layout deferred to a later frame.
    pub deferred_items: u32,
    /// Main-pass GPU busy time, for a frame `gpu-timing` timed.
    pub gpu_busy_ns: Option<u64>,
    /// The late latch's terms.
    pub latch: LatchRecord,
}

const fn known(stamp: u64) -> Option<u64> {
    if stamp == 0 { None } else { Some(stamp) }
}

impl FrameRecord {
    /// The record of one FrameTimings record; `previous_presented_slot` is
    /// the slot of the presented frame before it, in frame order.
    pub fn from_timings(record: &FrameTimings, previous_presented_slot: Option<u64>) -> Self {
        let presented = record.outcome == FrameOutcome::Submitted;
        let glass = match (presented, record.presented_source) {
            (false, _) => GlassSource::NotPresented,
            (true, PresentedSource::DrawablePresentedTime) => GlassSource::Exact,
            (true, PresentedSource::DrawableMissing) => GlassSource::Missing,
            (true, PresentedSource::PresentCallLowerBound | PresentedSource::None) => {
                GlassSource::NotArrived
            }
        };
        let presented_ns = (glass == GlassSource::Exact).then_some(record.presented_ns);
        let input = (record.input_count > 0).then(|| AnsweredInput {
            count: record.input_count,
            event_ns: record.input_newest_ns,
            received_ns: known(record.input_newest_received_ns),
            dequeued_ns: known(record.input_newest_dequeued_ns),
            oldest_event_ns: record.input_oldest_ns,
            oldest_received_ns: known(record.input_oldest_received_ns),
            os_time: record.input_newest_os.into(),
            unused_os_event_ns: known(record.input_newest_os_ns),
            carried: record.input_newest_carried,
            folded_frames: record.input_folded_frames,
        });
        let stamp = |stage| record.stamp(stage);
        Self {
            frame_id: record.frame_id,
            slot_index: record.slot_index,
            slot_gap: presented
                .then(|| previous_presented_slot.map(|slot| record.slot_index.saturating_sub(slot)))
                .flatten(),
            outcome: record.outcome.into(),
            frame_class: record.class.bits(),
            frame_group: record.class.group().into(),
            swapped_after_acquire: record.swapped_after_acquire,
            input,
            produce_start_ns: stamp(FrameStage::ProduceStart),
            step_start_ns: known(record.step_start_ns),
            rebuilt_ns: stamp(FrameStage::Rebuilt),
            laid_out_ns: stamp(FrameStage::LaidOut),
            recorded_ns: stamp(FrameStage::Recorded),
            published_ns: stamp(FrameStage::Published),
            dequeued_ns: stamp(FrameStage::Dequeued),
            taken_ns: stamp(FrameStage::TakeLatest),
            damage_diffed_ns: stamp(FrameStage::DamageDiffed),
            acquired_ns: stamp(FrameStage::Acquired),
            encoded_ns: stamp(FrameStage::Encoded),
            submitted_ns: stamp(FrameStage::Submitted),
            present_called_ns: stamp(FrameStage::PresentCalled),
            presented_ns,
            glass,
            target_ns: known(record.link_target),
            refresh_period_ns: known(record.native_period_ns),
            refreshes_after_target: presented_ns.and_then(|presented| {
                kui_frame::refreshes_after_target(
                    presented,
                    record.link_target,
                    record.native_period_ns,
                )
            }),
            deferred_items: record.deferred_items,
            gpu_busy_ns: record
                .gpu
                .filter(kui_frame::timings::GpuFrameTiming::is_valid)
                .map(|gpu| gpu.busy_ns),
            latch: LatchRecord::of(record),
        }
    }
}

/// A windowed run's frame records, in frame order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FrameLog {
    /// [`FRAME_LOG_VERSION`].
    pub version: u32,
    /// The script.
    pub script: T3Script,
    /// [`FRAME_LOG_CLOCK`].
    pub clock: &'static str,
    /// [`NOT_RECORDED`].
    pub not_recorded: [NotRecorded; 1],
    /// The interval's start and end, on the same clock.
    pub interval_ns: [u64; 2],
    /// Records the ring overwrote before the driver read them: frames
    /// missing from `frames`.
    pub records_dropped: u64,
    /// One record per frame the window committed during the interval.
    pub frames: Vec<FrameRecord>,
}

impl FrameLog {
    /// The log of `records` (in the ring's commit order, which is not frame
    /// order: replaced frames' records interleave).
    pub fn from_records(
        script: T3Script,
        interval_ns: [u64; 2],
        records_dropped: u64,
        records: &[FrameTimings],
    ) -> Self {
        let mut order: Vec<&FrameTimings> = records.iter().collect();
        order.sort_by_key(|record| record.frame_id);
        let mut previous = None;
        let frames = order
            .into_iter()
            .map(|record| {
                let frame = FrameRecord::from_timings(record, previous);
                if record.outcome == FrameOutcome::Submitted {
                    previous = Some(record.slot_index);
                }
                frame
            })
            .collect();
        Self {
            version: FRAME_LOG_VERSION,
            script,
            clock: FRAME_LOG_CLOCK,
            not_recorded: NOT_RECORDED,
            interval_ns,
            records_dropped,
            frames,
        }
    }
}

/// Write `log` to `path` as JSON.
pub fn write_frame_log(path: &Path, log: &FrameLog) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let file =
        std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, log)
        .with_context(|| format!("writing {}", path.display()))?;
    writer
        .flush()
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_frame::timings::{DrawableReading, GpuFrameTiming, stamp_ns, timing_epoch};

    use super::*;

    fn at_us(micros: u64) -> u64 {
        stamp_ns(timing_epoch() + Duration::from_secs(1) + Duration::from_micros(micros))
    }

    fn presented(frame_id: u64, slot: u64) -> FrameTimings {
        let mut record = FrameTimings::new(frame_id);
        record.slot_index = slot;
        record.outcome = FrameOutcome::Submitted;
        let base = slot * 8_333;
        for (offset, stage) in FrameStage::ALL.into_iter().enumerate() {
            record.stamps_ns[stage.index()] = at_us(base + 100 * offset as u64 + 1);
        }
        record.link_target = at_us(base + 8_333);
        record.native_period_ns = 8_333_000;
        record.set_presented_lower_bound();
        record
    }

    #[test]
    fn a_record_carries_its_stamps_input_and_glass() {
        let mut record = presented(7, 3);
        record.input_count = 2;
        record.input_newest_ns = at_us(20_000);
        record.input_oldest_ns = at_us(19_000);
        record.input_newest_received_ns = at_us(20_400);
        record.input_newest_dequeued_ns = at_us(20_450);
        record.class = kui_frame::timings::FrameClass::PAINT
            .with(kui_frame::timings::FrameClass::INPUT)
            .with(kui_frame::timings::FrameClass::LAID_OUT);
        record.input_oldest_received_ns = at_us(19_300);
        record.input_newest_os = kui_frame::timings::OsEventTime::Stale;
        record.input_newest_os_ns = at_us(1_000);
        record.input_folded_frames = 1;
        record.step_start_ns = at_us(3 * 8_333 + 50);
        record.gpu = Some(GpuFrameTiming {
            frame_id: 7,
            pass_count: 1,
            degenerate_pass_count: 0,
            busy_ns: 900_000,
            span_ns: 1_000_000,
        });
        // Two refreshes after its target.
        record.apply_drawable_reading(DrawableReading::Presented(at_us(3 * 8_333 + 3 * 8_333)));
        let frame = FrameRecord::from_timings(&record, Some(2));
        assert_eq!(frame.outcome, RecordOutcome::Presented);
        assert_eq!(frame.frame_class, record.class.bits());
        assert_eq!(frame.frame_group, RecordGroup::Reconciled);
        assert_eq!(frame.slot_gap, Some(1));
        assert_eq!(
            frame.input,
            Some(AnsweredInput {
                count: 2,
                event_ns: at_us(20_000),
                received_ns: Some(at_us(20_400)),
                dequeued_ns: Some(at_us(20_450)),
                oldest_event_ns: at_us(19_000),
                oldest_received_ns: Some(at_us(19_300)),
                os_time: OsTimeCause::Stale,
                unused_os_event_ns: Some(at_us(1_000)),
                carried: false,
                folded_frames: 1,
            })
        );
        assert_eq!(frame.step_start_ns, Some(at_us(3 * 8_333 + 50)));
        assert_eq!(
            frame.produce_start_ns,
            record.stamp(FrameStage::ProduceStart)
        );
        assert_eq!(frame.taken_ns, record.stamp(FrameStage::TakeLatest));
        assert_eq!(frame.acquired_ns, record.stamp(FrameStage::Acquired));
        assert_eq!(
            frame.present_called_ns,
            record.stamp(FrameStage::PresentCalled)
        );
        assert_eq!(frame.glass, GlassSource::Exact);
        assert_eq!(frame.presented_ns, Some(record.presented_ns));
        assert_eq!(frame.refreshes_after_target, Some(2));
        assert_eq!(frame.refresh_period_ns, Some(8_333_000));
        assert_eq!(frame.gpu_busy_ns, Some(900_000));
        assert_eq!(frame.latch.gpu_cost_ns, None);
    }

    #[test]
    fn a_record_carries_the_latch_terms_and_its_gpu_check() {
        let mut record = presented(7, 3);
        record.latch_ui_ns = Some(300_000);
        record.render_cost_ns = Some(1_200_000);
        record.gpu_cost_ns = Some(1_000_000);
        record.latch_gpu_ns = Some(800_000);
        record.latch_point_ns = Some(at_us(3 * 8_333 + 4_000));
        record.latch_estimate_ns = Some(2_500_000);
        record.latch_reserve_ns = Some(1_800_000);
        let latch = FrameRecord::from_timings(&record, Some(2)).latch;
        assert_eq!(
            latch,
            LatchRecord {
                latch_ui_ns: Some(300_000),
                render_cost_ns: Some(1_200_000),
                gpu_cost_ns: Some(1_000_000),
                latch_gpu_ns: Some(800_000),
                latch_sample_ns: Some(2_300_000),
                latch_estimate_ns: Some(2_500_000),
                latch_reserve_ns: Some(1_800_000),
                latch_point_ns: Some(at_us(3 * 8_333 + 4_000)),
                // Submitted to PresentCalled is 100 µs in `presented`.
                gpu_check_ns: Some(100_000),
            }
        );
        let json = serde_json::to_value(FrameRecord::from_timings(&record, None)).expect("json");
        assert_eq!(json["latch"]["gpu_check_ns"], 100_000);
    }

    #[test]
    fn a_time_not_taken_is_null_never_zero() {
        let lower_bound = FrameRecord::from_timings(&presented(1, 0), None);
        assert_eq!(lower_bound.glass, GlassSource::NotArrived);
        assert_eq!(
            lower_bound.presented_ns, None,
            "a lower bound is no glass time"
        );
        assert_eq!(lower_bound.slot_gap, None, "the first presented frame");
        assert_eq!(lower_bound.input, None);
        assert_eq!(lower_bound.step_start_ns, None);
        let mut missing = presented(2, 1);
        missing.apply_drawable_reading(DrawableReading::Missing);
        assert_eq!(
            FrameRecord::from_timings(&missing, Some(0)).glass,
            GlassSource::Missing
        );
        let mut replaced = FrameTimings::new(3);
        replaced.outcome = FrameOutcome::Overwritten;
        replaced.stamps_ns[FrameStage::ProduceStart.index()] = at_us(1);
        replaced.stamps_ns[FrameStage::Published.index()] = at_us(2);
        let frame = FrameRecord::from_timings(&replaced, Some(0));
        assert_eq!(frame.outcome, RecordOutcome::Replaced);
        assert_eq!(frame.glass, GlassSource::NotPresented);
        assert_eq!(
            (frame.slot_gap, frame.taken_ns, frame.target_ns),
            (None, None, None)
        );
        let json = serde_json::to_value(frame).expect("serialize");
        assert!(json["taken_ns"].is_null(), "{json}");
    }

    #[test]
    fn the_log_is_in_frame_order_with_gaps_between_presented_slots() {
        let mut replaced = FrameTimings::new(2);
        replaced.outcome = FrameOutcome::Overwritten;
        replaced.slot_index = 1;
        // Commit order: the replaced frame's record lands after its survivor's.
        let records = [presented(1, 0), presented(3, 1), replaced, presented(4, 4)];
        let log = FrameLog::from_records(T3Script::LiveTicks, [1, 2], 0, &records);
        let ids: Vec<u64> = log.frames.iter().map(|frame| frame.frame_id).collect();
        assert_eq!(ids, [1, 2, 3, 4]);
        let gaps: Vec<Option<u64>> = log.frames.iter().map(|frame| frame.slot_gap).collect();
        assert_eq!(gaps, [None, None, Some(1), Some(3)]);
        let json = serde_json::to_value(&log).expect("serialize");
        assert_eq!(json["version"], FRAME_LOG_VERSION);
        assert_eq!(json["not_recorded"][0]["field"], "slot_missed");
        assert_eq!(json["frames"][0]["frame_group"], "paint_only");
        assert!(
            json["clock"]
                .as_str()
                .is_some_and(|clock| clock.contains("timing epoch"))
        );
        let parsed: Vec<FrameRecord> =
            serde_json::from_value(json["frames"].clone()).expect("records parse back");
        assert_eq!(parsed, log.frames);
    }

    #[test]
    fn the_log_writes_to_a_new_directory() {
        let dir = std::env::temp_dir().join(format!("kui-canary-frames-{}", std::process::id()));
        let path = dir.join("nested").join("frames.json");
        let log = FrameLog::from_records(T3Script::LiveTicks, [1, 2], 0, &[presented(1, 0)]);
        write_frame_log(&path, &log).expect("written");
        let text = std::fs::read_to_string(&path).expect("read back");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["frames"].as_array().map(Vec::len), Some(1));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
