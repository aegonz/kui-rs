//! T0: the pointer path at every native rate, and two boundary cases of the
//! rate test (the native-rate contract, ADR-047 as amended on 2026-09-25).
//!
//! `t0_input_rule` runs its sweeps at 120 Hz. These pin the places where the
//! pointer path reads the slot period (the cadence's pause test, the default
//! successor gap and the successor window's cap), so a constant written for
//! 120 Hz fails at 60 or 240 Hz. Each test was written against a mutant of
//! `scheduler.rs` that the rest of the suite let through (the K2 audit,
//! 2026-10-09); the mutant is named in its comment.

use std::time::{Duration, Instant};

use kui_frame::{
    Decision, FrameKind, FrameScheduler, InputRule, LATCH_RESERVE, LinkTick,
    MIN_STAGE_COST_SAMPLES, Produce, SchedulerConfig, SchedulerEvent, latch_reserve,
};

const T60: Duration = Duration::from_nanos(16_666_666);
const T120: Duration = Duration::from_nanos(8_333_333);
const T240: Duration = Duration::from_nanos(4_166_666);

fn tick(at: Instant, period: Duration) -> SchedulerEvent {
    SchedulerEvent::Link(LinkTick {
        timestamp: at,
        target: at + period,
        period,
        native_period: period,
    })
}

fn pointer(received: Instant) -> SchedulerEvent {
    SchedulerEvent::Input {
        at: received,
        received,
        pointer: true,
    }
}

fn key(received: Instant) -> SchedulerEvent {
    SchedulerEvent::Input {
        at: received,
        received,
        pointer: false,
    }
}

fn produce(decision: Decision) -> Produce {
    match decision {
        Decision::Produce(produce) => produce,
        other => panic!("expected Produce, got {other:?}"),
    }
}

/// A scheduler at `period` whose serial estimate is `work`, with the
/// initial frame produced and completed in slot 0 (V(0) is the returned instant).
fn started(period: Duration, work: Duration) -> (FrameScheduler, Instant) {
    let mut s = FrameScheduler::new(SchedulerConfig::for_period(period));
    for _ in 0..MIN_STAGE_COST_SAMPLES {
        s.observe(SchedulerEvent::StageCosts {
            u: work,
            r: Duration::ZERO,
            g: Duration::ZERO,
        });
    }
    assert_eq!(s.serial_estimate(), work);
    let v = Instant::now();
    s.observe(tick(v, period));
    produce(s.step(v));
    s.observe(SchedulerEvent::Completed { published: Some(1) });
    (s, v)
}

/// Mutant: `on_input` dedupes against the newest pending receipt.
///
/// PanZoomStart and PanZoomUpdate share one receipt, but the host may step
/// between them: the first report's frame then consumes the pending input
/// before the second report is observed. The pair is still one report for
/// the rate test, so the next slot is not fast and its event produces at once.
#[test]
fn two_reports_on_one_receipt_split_by_a_frame_count_once() {
    let work = Duration::from_millis(1);
    let (mut s, v) = started(T120, work);
    s.observe(tick(v + T120, T120));
    let first = v + T120 + Duration::from_millis(2);
    s.observe(pointer(first));
    assert_eq!(produce(s.step(first)).info.now, first);
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    // The pair's second report, observed only after the first one's frame.
    s.observe(pointer(first));
    assert!(matches!(
        s.step(first + work),
        Decision::WaitUntil(at) if at > v + T120 * 2
    ));
    s.observe(tick(v + T120 * 2, T120));
    let next = v + T120 * 2 + Duration::from_millis(2);
    s.observe(pointer(next));
    let latch = v + T120 * 3 - (work + latch_reserve(LATCH_RESERVE));
    assert!(next < latch, "the event could wait for L(2)");
    let frame = produce(s.step(next));
    assert_eq!(frame.info.now, next);
    assert_eq!(frame.info.target, v + T120 * 3);
    assert_eq!(frame.info.kind, FrameKind::Input);
}

/// Mutant: `PointerCadence::record` is given the 120 Hz period.
///
/// At 240 Hz a 6 ms gap after a 1 ms one is a pause (over T = 4.167 ms and
/// over two smoothed gaps): the cadence starts over, so the report after it
/// produces at once in its own free slot, although the report before it
/// arrived in the previous slot (which is therefore not quiet). Measured
/// against 8.333 ms the gap would be smoothed in (2.25 ms, envelope 5 ms)
/// and the report would wait for L(3).
#[test]
fn a_gap_over_one_240_hz_period_starts_the_cadence_over() {
    let work = Duration::from_micros(200);
    let (mut s, v) = started(T240, work);
    let reserve = work + latch_reserve(LATCH_RESERVE);
    s.observe(tick(v + T240, T240));
    let e1 = v + T240 + Duration::from_nanos(3_333_333);
    s.observe(pointer(e1));
    assert_eq!(produce(s.step(e1)).info.now, e1);
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    s.observe(tick(v + T240 * 2, T240));
    // 1 ms later, in slot 2: a 1 ms cadence, well under 7/8 T, so it waits
    // for its successor at L(2).
    let e2 = e1 + Duration::from_millis(1);
    assert!(e2 > v + T240 * 2);
    s.observe(pointer(e2));
    let latch2 = v + T240 * 3 - reserve;
    assert_eq!(s.step(e2), Decision::WaitUntil(latch2));
    produce(s.step(latch2));
    s.observe(SchedulerEvent::Completed { published: Some(3) });
    s.observe(tick(v + T240 * 3, T240));
    // 6 ms later, 2.0 ms into slot 3 and before L(3) = V(3) + 2.167 ms.
    let e3 = e2 + Duration::from_millis(6);
    let latch3 = v + T240 * 4 - reserve;
    assert!(e3 > v + T240 * 3 && e3 < latch3);
    // Slot 2 held e2, so slot 3 does not follow a quiet slot.
    assert!(v + T240 * 3 - e2 <= T240);
    s.observe(pointer(e3));
    let frame = produce(s.step(e3));
    assert_eq!(frame.info.now, e3);
    assert_eq!(frame.info.target, v + T240 * 4);
}

/// Mutant: `successor_may_land` falls back to the 120 Hz period.
///
/// At 60 Hz the first pointer report lands in a slot a key frame took. Its
/// successor is due one 60 Hz period later, in slot 2 before L(2), so the
/// report waits for it there (the missed-slot successor wait, which keeps a
/// refresh-rate pointer from locking one slot behind). With an 8.333 ms
/// fallback the successor would seem due in slot 1 and the frame would
/// start with slot 2.
#[test]
fn at_60_hz_a_report_whose_slot_was_taken_waits_for_its_successor() {
    let work = Duration::from_millis(1);
    let (mut s, v) = started(T60, work);
    s.observe(tick(v + T60, T60));
    let key_at = v + T60 + Duration::from_millis(1);
    s.observe(key(key_at));
    assert_eq!(produce(s.step(key_at)).info.kind, FrameKind::Input);
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    let report = v + T60 + Duration::from_millis(2);
    s.observe(pointer(report));
    let latch2 = v + T60 * 3 - (work + latch_reserve(LATCH_RESERVE));
    assert_eq!(s.step(report), Decision::WaitUntil(latch2));
}

/// Mutant: `successor_may_land` opens its window 8.333 ms after the event.
///
/// At 240 Hz a pointer with an 8 ms cadence has a report land in a slot a
/// key frame took. The successor window opens no later than one 240 Hz
/// period after the report (the pointer may speed up to the refresh rate),
/// which is before L(4), so the report waits there. Capped at 8.333 ms the
/// window would open after L(4) and the frame would start with slot 4.
#[test]
fn at_240_hz_the_successor_window_opens_one_native_period_after_the_report() {
    let work = Duration::from_micros(200);
    let (mut s, v) = started(T240, work);
    s.observe(tick(v + T240, T240));
    let e1 = v + T240 + Duration::from_micros(500);
    s.observe(pointer(e1));
    assert_eq!(produce(s.step(e1)).info.now, e1);
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    s.observe(tick(v + T240 * 2, T240));
    s.observe(tick(v + T240 * 3, T240));
    let key_at = v + T240 * 3 + Duration::from_micros(100);
    s.observe(key(key_at));
    assert_eq!(produce(s.step(key_at)).info.kind, FrameKind::Input);
    s.observe(SchedulerEvent::Completed { published: Some(3) });
    // 8 ms after e1: 0.167 ms into slot 3, which the key frame took.
    let e2 = e1 + Duration::from_millis(8);
    assert!(e2 > key_at && e2 < v + T240 * 4);
    s.observe(pointer(e2));
    let latch4 = v + T240 * 5 - (work + latch_reserve(LATCH_RESERVE));
    assert_eq!(s.step(e2), Decision::WaitUntil(latch4));
}

/// Mutant: `waits_for_successor` reads `received > slot.begin`.
///
/// A report received on the tick's own timestamp is in that tick's slot
/// (as `Slot` maps it), so under `Bypass` it produces at once although a
/// 4 ms cadence predicts a successor before L(2). Read as an event of an
/// earlier slot, it would wait for that successor at L(2).
#[test]
fn under_bypass_a_report_received_exactly_at_the_vsync_is_in_its_own_slot() {
    let work = Duration::from_millis(1);
    let (mut s, v) = started(T120, work);
    s.set_input_rule(InputRule::Bypass);
    s.observe(tick(v + T120, T120));
    let e1 = v + T120 * 2 - Duration::from_millis(4);
    s.observe(pointer(e1));
    assert_eq!(produce(s.step(e1)).info.now, e1);
    s.observe(SchedulerEvent::Completed { published: Some(2) });
    s.observe(tick(v + T120 * 2, T120));
    let e2 = v + T120 * 2;
    s.observe(pointer(e2));
    let latch2 = v + T120 * 3 - (work + latch_reserve(LATCH_RESERVE));
    assert!(e2 + Duration::from_millis(4) < latch2);
    let frame = produce(s.step(e2));
    assert_eq!(frame.info.now, e2);
    assert_eq!(frame.info.target, v + T120 * 3);
}
