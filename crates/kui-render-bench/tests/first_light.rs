//! First light's headless checks: the record and summary math (the first
//! reachable refresh, lateness, both stretch rules, the presented phase,
//! coverage, the presented-time join, the startup split), the flags, the
//! bar schedule, and the scene drawn through the renderer offscreen. The
//! scene tests need the Metal adapter; never skipped.

use std::sync::{Arc, OnceLock};

use kui_render::regions::AllocRegion;
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowRenderer};
use kui_render_bench::counters::{self, Counting, Snapshot as AllocSnapshot};
use kui_render_bench::first_light::args::{
    Args, ECHO_JITTER_SEED, ECHO_MS, EchoArm, FirstFrame, GpuEndArm, PRODUCT_FIRST_USE_WAIT_US,
    PacePlanArm, Scene,
};
use kui_render_bench::first_light::record::{
    AnsweredInput, Coverage, FrameRecord, Glass, JOIN_WINDOW, Outcome, STRETCH_MIN_FRAMES, Startup,
    Summary, first_reachable_refresh, glass_stretch_mask, join_presented, percentile,
    presented_phase, refreshes_after_target, stretch_mask,
};
use kui_render_bench::first_light::scene::{BACKGROUND, BarSchedule, CROSSHAIR, DemoScene};
use kui_render_bench::first_light::windowserver_cpu;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// A 120 Hz period, ns.
const P: u64 = 8_333_333;
/// A grid anchor, ns.
const A: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

// ---- the first reachable refresh ---------------------------------------

#[test]
fn target_is_the_first_refresh_at_or_after_the_start() {
    // A call well before the next refresh: that refresh.
    let start = A + P / 4;
    let call = Some(A + P / 2);
    assert_eq!(first_reachable_refresh(start, call, 0, A, P), Some(A + P));
    // A start on a refresh aims at it (at or after).
    assert_eq!(
        first_reachable_refresh(A + 3 * P, None, 0, A, P),
        Some(A + 3 * P)
    );
    // No present call: the start alone.
    assert_eq!(first_reachable_refresh(A + 1, None, 0, A, P), Some(A + P));
    // Several periods after the anchor.
    assert_eq!(
        first_reachable_refresh(A + 7 * P + 5, Some(A + 7 * P + 10), 0, A, P),
        Some(A + 8 * P)
    );
    // The grid runs both ways from its anchor.
    assert_eq!(
        first_reachable_refresh(A - P - P / 2, None, 0, A, P),
        Some(A - P)
    );
    assert_eq!(first_reachable_refresh(A, Some(A), 0, A, 0), None);
}

#[test]
fn target_moves_to_the_refresh_the_present_call_can_reach() {
    let start = A + P / 4;
    // The call lands after the next refresh: the one after it.
    assert_eq!(
        first_reachable_refresh(start, Some(A + P + 1), 0, A, P),
        Some(A + 2 * P)
    );
    // A call 1 ms before the refresh reaches it with no reserve ...
    let call = Some(A + P - MS);
    assert_eq!(first_reachable_refresh(start, call, 0, A, P), Some(A + P));
    // ... and with a reserve up to 1 ms (exactly R before still reaches) ...
    assert_eq!(first_reachable_refresh(start, call, MS, A, P), Some(A + P));
    // ... but not with a 2 ms reserve.
    assert_eq!(
        first_reachable_refresh(start, call, 2 * MS, A, P),
        Some(A + 2 * P)
    );
    // Never before the first refresh at or after the start, however early
    // the call (it cannot precede the start, but the rule holds anyway).
    assert_eq!(
        first_reachable_refresh(A + 2 * P + 1, Some(A), 0, A, P),
        Some(A + 3 * P)
    );
}

// ---- lateness --------------------------------------------------------

#[test]
fn lateness_rounds_half_away_from_zero() {
    let target = A + P;
    assert_eq!(refreshes_after_target(target, target, P), Some(0));
    assert_eq!(
        refreshes_after_target(target + P / 2 - 1, target, P),
        Some(0)
    );
    assert_eq!(
        refreshes_after_target(target + P - P / 2 + 1, target, P),
        Some(1)
    );
    assert_eq!(
        refreshes_after_target(target + 2 * P + 10, target, P),
        Some(2)
    );
    assert_eq!(
        refreshes_after_target(target - P / 2 - 2, target, P),
        Some(-1)
    );
    assert_eq!(
        refreshes_after_target(target - P / 2 + 2, target, P),
        Some(0)
    );
    assert_eq!(refreshes_after_target(0, target, P), None);
    assert_eq!(refreshes_after_target(target, target, 0), None);
}

/// The bench's copy of the lateness rule is the frame crate's.
#[cfg(all(feature = "first-light", target_os = "macos"))]
#[test]
fn lateness_matches_kui_frame() {
    let target = A + 5 * P;
    let mut checked = 0;
    for step in -40_i64..=40 {
        for period in [P, 6_060_606, 13_333_333] {
            let presented = (i128::from(target) + i128::from(step) * i128::from(period) / 8) as u64;
            assert_eq!(
                refreshes_after_target(presented, target, period),
                kui_frame::refreshes_after_target(presented, target, period),
                "presented {presented}, period {period}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 81 * 3);
}

// ---- frames for the summary ------------------------------------------

/// A presented frame `index` aimed at refresh `slot`,
/// landing `late` refreshes after it (`None`: no presented time arrived),
/// answering a move made `input_ms` before its start. It starts half a
/// period before its target, draws for 1 ms, waits 0.5 ms for its drawable
/// and calls present 2 ms after its start.
fn frame(index: u64, slot: u64, late: Option<i64>, input_ms: Option<u64>) -> FrameRecord {
    let target = A + slot * P;
    let start = target - P / 2;
    let mut record = FrameRecord::started(index + 1, start - 10_000, start);
    record.tick_ns = Some(target - P);
    record.rendered_ns = Some(start + MS);
    record.acquired_ns = Some(start + MS + MS / 2);
    record.input = input_ms.map(|ms| AnsweredInput {
        count: 1,
        event_ns: start - ms * MS,
        received_ns: start - ms * MS + 200_000,
        os_time: true,
        oldest_event_ns: start - ms * MS,
    });
    record.present_called_ns = Some(start + 2 * MS);
    record.target_ns = Some(target);
    record.refresh_period_ns = Some(P);
    record.land(late.map(|late| (i128::from(target) + i128::from(late) * i128::from(P)) as u64));
    record
}

fn presented(frames: &[FrameRecord]) -> Vec<&FrameRecord> {
    frames.iter().filter(|f| f.presented()).collect()
}

#[test]
fn land_sets_glass_and_lateness() {
    let mut record = frame(0, 3, Some(2), None);
    assert_eq!(record.glass, Glass::Exact);
    assert_eq!(record.refreshes_after_target, Some(2));
    assert_eq!(record.presented_ns, Some(A + 5 * P));
    record.land(None);
    assert_eq!(
        (record.glass, record.refreshes_after_target),
        (Glass::Missing, None)
    );
}

// ---- the stretch rule ------------------------------------------------

/// `run` frames at +`late` between on-time frames.
fn with_run(run: usize, late: i64) -> Vec<FrameRecord> {
    let mut frames = Vec::new();
    let mut slot = 0;
    let mut push = |late: i64| {
        frames.push(frame(slot, slot, Some(late), None));
        slot += 1;
    };
    for _ in 0..10 {
        push(0);
    }
    for _ in 0..run {
        push(late);
    }
    for _ in 0..10 {
        push(0);
    }
    frames
}

#[test]
fn a_stretch_is_at_least_100_frames_at_plus_two() {
    assert_eq!(STRETCH_MIN_FRAMES, 100);
    let count = |frames: &[FrameRecord]| {
        let (mask, stretches) = stretch_mask(&presented(frames));
        (stretches, mask.iter().filter(|inside| **inside).count())
    };
    assert_eq!(
        count(&with_run(99, 2)),
        (0, 0),
        "99 frames are not a stretch"
    );
    assert_eq!(count(&with_run(100, 2)), (1, 100), "100 frames are one");
    assert_eq!(count(&with_run(250, 3)), (1, 250));
    assert_eq!(count(&with_run(300, 1)), (0, 0), "+1 is not late enough");
    // The mask marks exactly the run.
    let frames = with_run(120, 2);
    let (mask, _) = stretch_mask(&presented(&frames));
    assert!(!mask[9] && mask[10] && mask[129] && !mask[130]);
}

#[test]
fn a_frame_below_plus_two_or_with_no_time_breaks_a_stretch() {
    for breaker in [Some(1), None] {
        let mut frames = with_run(150, 2);
        frames[10 + 75] = frame(85, 85, breaker, None);
        let (mask, stretches) = stretch_mask(&presented(&frames));
        assert_eq!(stretches, 0, "{breaker:?} splits 150 into 75 and 74");
        assert!(mask.iter().all(|inside| !inside));
    }
    // Two runs of 100 apart are two stretches.
    let mut frames = with_run(201, 2);
    frames[10 + 100] = frame(110, 110, Some(0), None);
    assert_eq!(stretch_mask(&presented(&frames)).1, 2);
}

// ---- the summary ------------------------------------------------------

#[test]
fn summary_counts_shares_and_missed_refreshes() {
    // 4 on time, 2 at +1, 1 at +3, 1 early (-1), 1 with no presented time,
    // 1 never presented.
    let lates = [
        Some(0),
        Some(0),
        Some(1),
        Some(0),
        Some(3),
        Some(-1),
        Some(1),
        Some(0),
        None,
    ];
    let mut frames: Vec<FrameRecord> = lates
        .iter()
        .enumerate()
        .map(|(i, late)| frame(i as u64, i as u64, *late, Some(4)))
        .collect();
    let mut skipped = FrameRecord::started(10, A, A);
    skipped.outcome = Outcome::SkippedTimeout;
    skipped.glass = Glass::NotPresented;
    frames.push(skipped);
    let summary = Summary::of(&frames, 30_000_000_000);
    assert_eq!(
        (summary.frames, summary.presented, summary.not_presented),
        (10, 9, 1)
    );
    assert_eq!(
        (summary.exact, summary.missing, summary.not_arrived),
        (8, 1, 0)
    );
    assert!((summary.exact_pct.unwrap() - 800.0 / 9.0).abs() < 1e-9);
    // Missed = 1 + 3 + 1: early frames count nothing.
    assert_eq!(summary.missed_refreshes, 5);
    assert!((summary.missed_refreshes_per_min - 10.0).abs() < 1e-9);
    assert_eq!(summary.landing.get(&-1), Some(&1));
    assert_eq!(summary.landing.get(&0), Some(&4));
    assert_eq!(summary.landing.get(&1), Some(&2));
    assert_eq!(summary.landing.get(&3), Some(&1));
    assert_eq!((summary.input_frames, summary.input_os_time_frames), (9, 9));
    // Input to present call: 4 ms before the start, call 2 ms after it.
    let call = summary.input_to_present_call_ms;
    assert_eq!((call.n, call.p50), (9, Some(6.0)));
    // Input to glass: exact frames only.
    assert_eq!(summary.input_to_glass_ms.n, 8);
    assert!((summary.presented_per_s - 0.3).abs() < 1e-9);
    assert_eq!((summary.stretches, summary.stretch_frames), (0, 0));
    // The drawable wait past the opening three frames, and presented times
    // on the link's grid.
    let wait = summary.render_to_acquired_ms;
    assert_eq!((wait.n, wait.p50), (6, Some(0.5)));
    assert_eq!(summary.presented_phase_ms, Some(0.0));
    assert_eq!(summary.glass_stretches, 0);
}

#[test]
fn a_paced_runs_missed_refreshes_are_counted_beyond_the_pacers_floor() {
    // The pacer reads each frame one refresh after its target with a floor
    // of one (three drawables): on time. One lands two refreshes past the
    // floor, one is not judged (no reading).
    let mut frames: Vec<FrameRecord> = (0..4_u64).map(|i| frame(i, i, Some(1), Some(4))).collect();
    for (f, late) in frames.iter_mut().zip([Some(1), Some(3), Some(1), None]) {
        f.pace_late = late;
        f.pace_floor = late.map(|_| 1);
    }
    let summary = Summary::of(&frames, 60_000_000_000);
    assert!(summary.missed_beyond_floor);
    assert_eq!(summary.missed_refreshes, 2);
    assert!(summary.line().contains("missed beyond the pacer's floor 2"));
}

#[test]
fn stretch_free_glass_leaves_the_stretch_out() {
    let mut frames = with_run(100, 2);
    for f in &mut frames {
        f.input = Some(AnsweredInput {
            count: 1,
            event_ns: f.produce_start_ns - 4 * MS,
            received_ns: f.produce_start_ns - 4 * MS,
            os_time: false,
            oldest_event_ns: f.produce_start_ns - 4 * MS,
        });
    }
    let summary = Summary::of(&frames, 1_000_000_000);
    assert_eq!((summary.stretches, summary.stretch_frames), (1, 100));
    assert!((summary.stretch_pct.unwrap() - 100.0 * 100.0 / 120.0).abs() < 1e-9);
    assert_eq!(summary.input_to_glass_ms.n, 120);
    assert_eq!(summary.input_to_glass_stretch_free_ms.n, 20);
    // On-time frames land P/2 after their start; stretch frames 2P later.
    let on_time = (4 * MS + P / 2) as f64 / 1e6;
    assert_eq!(summary.input_to_glass_stretch_free_ms.p99, Some(on_time));
    assert!(summary.input_to_glass_ms.p99.unwrap() > on_time + 16.0);
    assert_eq!(summary.input_os_time_frames, 0);
}

/// A frame `k` started on the link's tick `k`, calling present 0.2 ms
/// later and landing `glass_ms` after the call: off the link's grid when
/// `glass_ms` is not near a whole number of periods.
fn off_grid(k: u64, glass_ms: f64) -> FrameRecord {
    let tick = A + k * P;
    let start = tick + 30_000;
    let call = start + 200_000;
    let mut record = FrameRecord::started(k + 1, start, start);
    record.tick_ns = Some(tick);
    record.refresh_period_ns = Some(P);
    record.present_called_ns = Some(call);
    record.target_ns = first_reachable_refresh(start, Some(call), 0, tick, P);
    record.land(Some(call + (glass_ms * 1e6) as u64));
    record
}

/// 20 frames at 3.3 ms call-to-glass, `slow` at `slow_ms`, 20 at 3.3 ms.
fn off_grid_run(slow: usize, slow_ms: f64) -> Vec<FrameRecord> {
    let speeds = std::iter::repeat_n(3.3, 20)
        .chain(std::iter::repeat_n(slow_ms, slow))
        .chain(std::iter::repeat_n(3.3, 20));
    speeds
        .enumerate()
        .map(|(k, ms)| off_grid(k as u64, ms))
        .collect()
}

#[test]
fn a_glass_stretch_is_found_where_lateness_misses_it() {
    // Off the grid, 19.5 ms of call-to-glass reads as +1 against the
    // link's refreshes: no stretch by lateness, one by call-to-glass
    // (normal 3.3 ms, slow from 3.3 + 1.5 periods = 15.8 ms).
    let frames = off_grid_run(120, 19.5);
    assert_eq!(frames[30].refreshes_after_target, Some(1));
    assert_eq!(frames[5].refreshes_after_target, Some(-1));
    let summary = Summary::of(&frames, 2_000_000_000);
    assert_eq!((summary.stretches, summary.stretch_frames), (0, 0));
    assert_eq!(
        (summary.glass_stretches, summary.glass_stretch_frames),
        (1, 120)
    );
    // The normal is the run's p10 call-to-glass: the fast frames' 3.3 ms.
    assert!((summary.glass_normal_ms.unwrap() - 3.3).abs() < 1e-3);
    let (mask, _) = glass_stretch_mask(&presented(&frames));
    assert!(!mask[19] && mask[20] && mask[139] && !mask[140]);
    // 99 slow frames are no stretch; 15 ms is under the 15.8 ms line and
    // 16 ms over it.
    assert_eq!(glass_stretch_mask(&presented(&off_grid_run(99, 19.5))).1, 0);
    assert_eq!(
        glass_stretch_mask(&presented(&off_grid_run(150, 15.0))).1,
        0
    );
    assert_eq!(
        glass_stretch_mask(&presented(&off_grid_run(120, 16.0))).1,
        1
    );
}

#[test]
fn the_presented_phase_is_the_offset_from_the_link_grid() {
    // 0.03 ms to the start, 0.2 ms to the call, 3.3 ms to the glass.
    let frames = off_grid_run(0, 3.3);
    let phase = presented_phase(&presented(&frames)).unwrap();
    assert!((phase - 3.53).abs() < 1e-6, "{phase}");
    // A whole number of periods after the tick is phase 0.
    let on_grid: Vec<FrameRecord> = (0..5).map(|s| frame(s, s, Some(1), None)).collect();
    assert_eq!(presented_phase(&presented(&on_grid)), Some(0.0));
    assert_eq!(presented_phase(&[]), None);
}

#[test]
fn a_presented_reading_joins_its_frame_once() {
    // Frames 1 to 100 (index i holds frame i + 1).
    let mut frames: Vec<FrameRecord> = (0..100)
        .map(|i| FrameRecord::started(i + 1, A, A))
        .collect();
    assert!(join_presented(&mut frames, 100, Some(A + 5)));
    assert_eq!(
        (frames[99].glass, frames[99].presented_ns),
        (Glass::Exact, Some(A + 5))
    );
    // Landed once: a second reading for the same frame joins nothing.
    assert!(!join_presented(&mut frames, 100, Some(A + 6)));
    assert_eq!(frames[99].presented_ns, Some(A + 5));
    // A reading with no time lands as missing.
    assert!(join_presented(&mut frames, 99, None));
    assert_eq!(frames[98].glass, Glass::Missing);
    // An unknown frame, and one older than the window, join nothing.
    assert!(!join_presented(&mut frames, 1_000, Some(A)));
    let oldest = (100 - JOIN_WINDOW) as u64 + 1;
    assert!(!join_presented(&mut frames, oldest - 1, Some(A)));
    assert!(join_presented(&mut frames, oldest, Some(A)));
    // A frame that was never presented takes no reading.
    frames[96].outcome = Outcome::SkippedOccluded;
    assert!(!join_presented(&mut frames, 97, Some(A)));
}

#[test]
fn coverage_splits_opening_streaks_and_isolated_frames() {
    // Opening: slots 0..3; a streak at 10..14; isolated at 40 (exact) and
    // 80 (missing); two frames 4 refreshes apart are still a streak.
    let mut frames: Vec<FrameRecord> = (0..3).map(|s| frame(s, s, Some(0), None)).collect();
    frames.extend((10..14).map(|s| frame(s, s, Some(0), None)));
    frames.push(frame(40, 40, Some(0), None));
    frames.push(frame(80, 80, None, None));
    frames.push(frame(120, 120, Some(1), None));
    frames.push(frame(124, 124, Some(1), None));
    let coverage = Coverage::of(&presented(&frames));
    assert_eq!(
        coverage,
        Coverage {
            opening: 3,
            opening_exact: 3,
            streak: 6,
            streak_exact: 6,
            isolated: 2,
            isolated_exact: 1,
        }
    );
    // Five refreshes apart: isolated.
    let mut frames: Vec<FrameRecord> = (0..3).map(|s| frame(s, s, Some(0), None)).collect();
    frames.push(frame(20, 20, Some(0), None));
    frames.push(frame(25, 25, Some(0), None));
    assert_eq!(Coverage::of(&presented(&frames)).isolated, 2);
}

#[test]
fn percentiles_are_nearest_rank() {
    let mut values: Vec<f64> = (1..=10).rev().map(f64::from).collect();
    assert_eq!(percentile(&mut values, 0.50), Some(6.0));
    assert_eq!(percentile(&mut values, 0.95), Some(10.0));
    assert_eq!(percentile(&mut values, 0.0), Some(1.0));
    let mut values: Vec<f64> = (1..=200).map(f64::from).collect();
    assert_eq!(percentile(&mut values, 0.99), Some(198.0));
    assert_eq!(percentile(&mut [], 0.5), None);
}

#[test]
fn startup_splits_creation_to_first_present() {
    let startup = Startup {
        process_start_ns: 10 * MS,
        device_ready_ns: 60 * MS,
        window_created_ns: 100 * MS,
        surface_ready_ns: 104 * MS,
        shown_ns: 110 * MS,
        visible_ns: 130 * MS,
        first_draw_start_ns: 131 * MS,
        first_drawn_ns: 133 * MS,
        first_start_ns: 131 * MS,
        first_acquired_ns: 134 * MS,
        first_present_called_ns: 135 * MS,
        first_presented_ns: 150 * MS,
        first_glass: Some(Glass::Exact),
        first_skipped: 0,
    };
    let spans = startup.spans();
    assert_eq!(spans.process_to_window_created, Some(90.0));
    assert_eq!(spans.created_to_shown, Some(10.0));
    assert_eq!(spans.created_to_surface_ready, Some(4.0));
    assert_eq!(spans.surface_ready_to_shown, Some(6.0));
    assert_eq!(spans.shown_to_visible, Some(20.0));
    assert_eq!(spans.shown_to_first_start, Some(21.0));
    assert_eq!(spans.visible_to_first_start, Some(1.0));
    assert_eq!(spans.first_draw, Some(2.0));
    assert_eq!(spans.first_start_to_acquired, Some(3.0));
    assert_eq!(spans.first_start_to_present_call, Some(4.0));
    assert_eq!(spans.first_present_call_to_presented, Some(15.0));
    assert_eq!(spans.created_to_first_present_call, Some(35.0));
    assert_eq!(spans.created_to_first_presented, Some(50.0));
    // A stamp never reached gives no span.
    let missing = Startup {
        visible_ns: 0,
        first_presented_ns: 0,
        ..startup
    };
    let spans = missing.spans();
    assert_eq!(
        (spans.shown_to_visible, spans.created_to_first_presented),
        (None, None)
    );
    assert_eq!(spans.created_to_first_present_call, Some(35.0));
}

#[test]
fn records_serialize_with_the_canary_field_names() {
    let record = frame(0, 2, Some(1), Some(3));
    let json = serde_json::to_value(record).unwrap();
    for field in [
        "frame_id",
        "outcome",
        "input",
        "dequeued_ns",
        "produce_start_ns",
        "present_called_ns",
        "presented_ns",
        "glass",
        "target_ns",
        "refresh_period_ns",
        "refreshes_after_target",
    ] {
        assert!(json.get(field).is_some(), "no `{field}` in {json}");
    }
    assert_eq!(json["outcome"], "presented");
    assert_eq!(json["glass"], "exact");
    assert_eq!(json["input"]["count"], 1);
    assert!(json["input"]["event_ns"].is_u64());
}

// ---- flags ------------------------------------------------------------

fn parse(flags: &[&str]) -> Result<Args, String> {
    Args::parse_from_checked(std::iter::once("kui-first-light").chain(flags.iter().copied()))
}

#[test]
fn flags_default_to_one_run_on_the_main_display() {
    let args = parse(&[]).unwrap();
    assert_eq!((args.display, args.frames_out.as_deref()), (None, None));
    assert_eq!(args.duration(), std::time::Duration::from_secs(10));
    assert_eq!(args.name, "first-light");
    assert_eq!(
        (args.bars_ms, args.idle_burst_ms, args.burst_frames),
        (50, None, 1)
    );
    assert_eq!(args.first_frame, FirstFrame::AsNow);
    assert_eq!(args.reach_ns(), 0);
    assert_eq!((args.size.width, args.size.height), (1512.0, 917.0));
    assert!(!args.allow_locked);
    assert_eq!((args.burst_ms, args.jitter_seed), (None, None));
    assert_eq!((args.drawables, args.keep_link), (None, false));
    assert_eq!(args.load_display, None);
    assert_eq!(
        (args.load_size.width, args.load_size.height),
        (2560.0, 1440.0)
    );
    assert_eq!(args.load(), None);
    assert_eq!(args.pace_plan, PacePlanArm::GpuEnd);
    assert_eq!(args.pace_fixed_lead_ns(), None);
    // F-281's defaults: no arm, so the display's rank holds.
    assert_eq!(args.pace_judge_rank, None);
    assert_eq!(args.gpu_end, GpuEndArm::FrameEnd);
}

#[test]
fn the_load_window_runs_a_bar_change_every_refresh_on_its_own_display() {
    let args = parse(&[
        "--display",
        "2",
        "--load-display",
        "3",
        "--load-size",
        "1920x1080",
        "--name",
        "pair-dell-r1",
        "--idle-burst-ms",
        "2000",
        "--burst-ms",
        "2000",
        "--jitter-seed",
        "7",
        "--drawables",
        "2",
        "--keep-link",
        "--seconds",
        "45",
        "--reach-ms",
        "2",
        "--burst-frames",
        "5",
        "--frames-out",
        "out/dir",
        "--first-frame",
        "animation-off",
        "--pace-fixed-e-us",
        "900",
        "--pace-judge-rank",
        "6",
        "--trailing-pass",
        "--gpu-end",
        "sentinel",
    ])
    .unwrap();
    let load = args.load().expect("a load window");
    assert_eq!(
        (load.display, load.place_on, load.load_display),
        (Some(3), None, None)
    );
    assert_eq!(load.name, "pair-dell-r1-load");
    assert_eq!((load.size.width, load.size.height), (1920.0, 1080.0));
    assert_eq!(
        (load.bars_ms, load.idle_burst_ms, load.burst_frames),
        (1, None, 1)
    );
    assert_eq!((load.burst_ms, load.jitter_seed), (None, None));
    assert_eq!((load.drawables, load.keep_link), (None, false));
    assert_eq!(
        load.reach_ms, 0.0,
        "the product's pacer, whatever the arm's"
    );
    // The product's plan, judge rank, GPU end and passes: the load is the
    // same work whatever the measured window's arms.
    assert_eq!(
        (load.pace_plan, load.pace_fixed_e_us, load.pace_judge_rank),
        (PacePlanArm::GpuEnd, None, None)
    );
    assert_eq!(
        (load.trailing_pass, load.gpu_end),
        (false, GpuEndArm::FrameEnd)
    );
    let call = parse(&[
        "--display",
        "2",
        "--load-display",
        "3",
        "--pace-plan",
        "call",
        "--pace-fixed-m-us",
        "1100",
    ])
    .unwrap()
    .load()
    .expect("a load window");
    assert_eq!(
        (
            call.pace_plan,
            call.pace_fixed_m_us,
            call.pace_fixed_lead_ns()
        ),
        (PacePlanArm::GpuEnd, None, None)
    );
    // The run's length and the rest are the measured run's.
    assert_eq!(load.duration(), args.duration());
    assert_eq!(load.first_frame, args.first_frame);
    assert_eq!(
        load.frames_out, args.frames_out,
        "beside the run's own files"
    );
}

#[test]
fn the_pace_plan_arms_parse_with_their_own_fixed_lead() {
    let fixed_m = parse(&["--pace-plan", "call", "--pace-fixed-m-us", "1100"]).unwrap();
    assert_eq!(fixed_m.pace_plan, PacePlanArm::Call);
    assert_eq!(fixed_m.pace_fixed_lead_ns(), Some(1_100_000));
    let one_sided = parse(&["--pace-plan", "one-sided", "--pace-fixed-m-us", "900"]).unwrap();
    assert_eq!(one_sided.pace_plan, PacePlanArm::OneSided);
    assert_eq!(one_sided.pace_fixed_lead_ns(), Some(900_000));
    let fixed_e = parse(&["--pace-fixed-e-us", "-250"]).unwrap();
    assert_eq!(fixed_e.pace_plan, PacePlanArm::GpuEnd);
    assert_eq!(fixed_e.pace_fixed_lead_ns(), Some(-250_000));
    let learned = parse(&["--pace-plan", "call"]).unwrap();
    assert_eq!(learned.pace_fixed_lead_ns(), None);
    let ranked = parse(&["--pace-judge-rank", "6"]).unwrap();
    assert_eq!(
        (ranked.pace_plan, ranked.pace_judge_rank),
        (PacePlanArm::GpuEnd, Some(6))
    );
    let most = parse(&["--pace-judge-rank", "8"]).unwrap();
    // args::PACE_JUDGE_RANK_MAX, pinned to kui-frame's JUDGE_RANK_MAX in first_light::window.
    assert_eq!(most.pace_judge_rank, Some(8));
}

#[test]
fn every_flag_parses() {
    let args = parse(&[
        "--display",
        "3",
        "--seconds",
        "60",
        "--frames-out",
        "out/dir",
        "--name",
        "lat2-r4",
        "--bars-ms",
        "0",
        "--idle-burst-ms",
        "10000",
        "--burst-frames",
        "3",
        "--first-frame",
        "animation-off",
        "--reach-ms",
        "2.25",
        "--size",
        "800x600",
        "--allow-locked",
        "--burst-ms",
        "2000",
        "--jitter-seed",
        "7",
        "--drawables",
        "2",
        "--keep-link",
        "--gpu-end",
        "sentinel",
    ])
    .unwrap();
    assert_eq!(args.gpu_end, GpuEndArm::Sentinel);
    assert_eq!((args.burst_ms, args.jitter_seed), (Some(2_000), Some(7)));
    assert_eq!((args.drawables, args.keep_link), (Some(2), true));
    assert_eq!(args.display, Some(3));
    assert_eq!(args.duration(), std::time::Duration::from_mins(1));
    assert_eq!(
        args.frames_out.as_deref(),
        Some(std::path::Path::new("out/dir"))
    );
    assert_eq!(args.name, "lat2-r4");
    assert_eq!(
        (args.bars_ms, args.idle_burst_ms, args.burst_frames),
        (0, Some(10_000), 3)
    );
    assert_eq!(args.first_frame, FirstFrame::AnimationOff);
    assert_eq!(args.reach_ns(), 2_250_000);
    assert_eq!((args.size.width, args.size.height), (800.0, 600.0));
    assert!(args.allow_locked);
}

#[test]
fn bad_flags_are_refused() {
    for bad in [
        // KUI never tears: the host presents vsync'd with two drawables,
        // and the demo has no flag to ask otherwise.
        &["--present", "immediate"][..],
        &["--present", "fifo"],
        &["--frame-latency", "2"],
        &["--first-frame", "later"],
        // The window loop presents the first frame after the window shows.
        &["--first-frame", "present-on-show"],
        &["--size", "800"],
        &["--size", "32x600"],
        &["--size", "800x0"],
        &["--seconds", "0"],
        &["--seconds", "4000"],
        &["--seconds", "nan"],
        // The window loop's scheduler times each frame.
        &["--lead-ms", "2"],
        &["--reach-ms", "-1"],
        &["--reach-ms", "50"],
        &["--idle-burst-ms", "0"],
        &["--burst-frames", "0"],
        &["--name", "a/b"],
        &["--name", ""],
        &["--display", "main"],
        &["--fullscreen"],
        // The burst's span and the idle's jitter shape idle bursts only.
        &["--burst-ms", "2000"],
        &["--jitter-seed", "1"],
        &["--idle-burst-ms", "2000", "--burst-ms", "0"],
        &["--drawables", "1"],
        &["--drawables", "4"],
        // The load window goes on another display, and not with the
        // refusal proof.
        &["--display", "2", "--load-display", "2"],
        &["--load-display", "3", "--place-on", "1"],
        &["--load-display", "main"],
        &["--load-size", "800"],
        // A fixed m is a call-lead plan's; a fixed E the GPU-end plan's.
        &["--pace-fixed-m-us", "900"],
        &["--pace-plan", "gpu-end", "--pace-fixed-m-us", "900"],
        &["--pace-plan", "call", "--pace-fixed-e-us", "100"],
        &["--pace-plan", "one-sided", "--pace-fixed-e-us", "100"],
        &["--pace-plan", "call", "--pace-fixed-m-us", "8001"],
        &["--pace-plan", "call", "--pace-fixed-m-us", "-1"],
        &["--pace-fixed-e-us", "-8001"],
        // The judge rank is the GPU-end plan's, from 1 to JUDGE_RANK_MAX.
        &["--pace-judge-rank", "0"],
        &["--pace-judge-rank", "9"],
        &["--pace-plan", "call", "--pace-judge-rank", "6"],
        // Any rank, 1 too: the call plans have no judge (F-281's defaults).
        &["--pace-plan", "call", "--pace-judge-rank", "1"],
        &["--pace-plan", "one-sided", "--pace-judge-rank", "1"],
        &["--pace-plan", "later"],
        // The window arm offers the product's frame end and the sentinel
        // only.
        &["--gpu-end", "pre-encoded-sentinel"],
        &["--gpu-end", "later"],
        // The glyph read's flags, in every build.
        &["--scene", "text"],
        &["--echo-arm", "keys"],
        &["--first-use-wait-us", "100001"],
        &["--glyph-heap-mb", "0"],
        &["--glyph-heap-mb", "4097"],
        // The echo's jitter needs no idle bursts; the scroll's does.
        &["--scene", "glyphs-scroll", "--jitter-seed", "1"],
        // The idle-burst flags shape the bars only; the input arm is the
        // echo's.
        &["--scene", "glyphs-scroll", "--idle-burst-ms", "2000"],
        &["--scene", "glyphs-echo", "--burst-frames", "3"],
        &["--echo-arm", "input"],
        &["--scene", "glyphs-scroll", "--echo-arm", "input"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?} parsed");
    }
}

#[test]
fn the_glyph_scenes_parse_in_the_glyph_build_only() {
    let bars = parse(&[]).unwrap();
    assert_eq!(
        (bars.scene, bars.echo_arm),
        (Scene::Bars, EchoArm::Scripted)
    );
    assert_eq!(bars.first_use_wait_us, PRODUCT_FIRST_USE_WAIT_US);
    assert_eq!(bars.first_use_wait(), std::time::Duration::from_micros(250));
    assert_eq!(bars.glyph_heap_mb, 128);
    assert_eq!(
        bars.echo_jitter_seed(),
        ECHO_JITTER_SEED,
        "the echo always jitters"
    );
    assert_eq!(ECHO_MS, 250);
    let echo = parse(&[
        "--scene",
        "glyphs-echo",
        "--echo-arm",
        "input",
        "--first-use-wait-us",
        "0",
        "--glyph-heap-mb",
        "64",
        "--jitter-seed",
        "7",
        "--load-display",
        "3",
    ]);
    if cfg!(feature = "first-light-glyphs") {
        let echo = echo.unwrap();
        assert_eq!(
            (echo.scene, echo.echo_arm),
            (Scene::GlyphsEcho, EchoArm::Input)
        );
        assert_eq!(echo.first_use_wait(), std::time::Duration::ZERO);
        assert_eq!((echo.glyph_heap_mb, echo.jitter_seed), (64, Some(7)));
        assert_eq!(echo.echo_jitter_seed(), 7);
        let load = echo.load().expect("a load window");
        assert_eq!(
            (load.scene, load.echo_arm),
            (Scene::Bars, EchoArm::Scripted),
            "the load always draws the bars and posts no key presses"
        );
        assert!(parse(&["--scene", "glyphs-scroll", "--first-use-wait-us", "100000"]).is_ok());
    } else {
        let error = echo.unwrap_err();
        assert!(error.contains("first-light-glyphs"), "{error}");
        assert!(parse(&["--scene", "glyphs-scroll"]).is_err());
    }
}

#[test]
fn windowserver_cpu_reads_ps() {
    let ps = "  0.0 launchd\n 12.5 WindowServer\n  3.1 WindowServerHelper\n";
    assert_eq!(windowserver_cpu(ps), Some(12.5));
    assert_eq!(windowserver_cpu("  1.0 Finder\n"), None);
}

// ---- the bar schedule -------------------------------------------------

#[test]
fn bars_change_every_period_and_skip_missed_ones() {
    let mut bars = BarSchedule::new(50, None, 1);
    assert!(!bars.due(u64::MAX), "not before it starts");
    bars.start(1_000 * MS);
    assert_eq!(bars.next_due_ns(), Some(1_050 * MS));
    assert!(!bars.due(1_049 * MS));
    assert!(bars.due(1_050 * MS));
    // A late frame takes them; the next is the period after it, not a
    // catch-up of the missed ones.
    bars.took(1_120 * MS);
    assert_eq!(bars.next_due_ns(), Some(1_150 * MS));
    assert!(!bars.due(1_149 * MS));
    // Never, with 0.
    let mut never = BarSchedule::new(0, None, 1);
    never.start(0);
    assert_eq!(never.next_due_ns(), None);
    assert!(!never.due(u64::MAX));
}

#[test]
fn idle_bursts_run_their_frames_then_idle() {
    let mut bars = BarSchedule::new(50, Some(10_000), 3);
    bars.start(0);
    assert_eq!(bars.next_due_ns(), Some(10_000 * MS));
    assert!(!bars.due(9_999 * MS));
    assert!(bars.due(10_000 * MS));
    bars.took(10_001 * MS);
    // Inside the burst the ticks drive it: due at once, no timer.
    assert_eq!(bars.next_due_ns(), None);
    assert!(bars.due(10_002 * MS));
    bars.took(10_009 * MS);
    assert!(bars.due(10_010 * MS));
    bars.took(10_017 * MS);
    // Three frames, then the idle from the last.
    assert!(!bars.due(10_018 * MS));
    assert_eq!(bars.next_due_ns(), Some(20_017 * MS));
    // One-frame bursts: isolated frames after idle.
    let mut single = BarSchedule::new(50, Some(1_000), 1);
    single.start(0);
    single.took(1_000 * MS);
    assert!(!single.due(1_001 * MS));
    assert_eq!(single.next_due_ns(), Some(2_000 * MS));
}

#[test]
fn each_change_reports_its_demand_and_its_place_in_the_burst() {
    let mut bars = BarSchedule::new(50, Some(1_000), 2);
    bars.start(0);
    // The frame after idle answers the idle's end; the next one in the
    // burst follows it, with no demand of its own.
    let first = bars.took(1_003 * MS);
    assert_eq!(
        (first.demand_ns, first.burst_frame),
        (Some(1_000 * MS), Some(0))
    );
    let second = bars.took(1_011 * MS);
    assert_eq!((second.demand_ns, second.burst_frame), (None, Some(1)));
    assert_eq!(bars.took(2_015 * MS).burst_frame, Some(0));
    // A periodic change answers its period, and has no burst.
    let mut periodic = BarSchedule::new(50, None, 1);
    periodic.start(0);
    let took = periodic.took(52 * MS);
    assert_eq!((took.demand_ns, took.burst_frame), (Some(50 * MS), None));
}

#[test]
fn a_burst_of_a_span_takes_every_frame_until_the_span_ends() {
    let mut bars = BarSchedule::new(50, Some(2_000), 1).with_burst_span(Some(2_000));
    bars.start(0);
    assert_eq!(bars.next_due_ns(), Some(2_000 * MS));
    let mut at = 2_000 * MS;
    let mut frames = 0;
    while bars.due(at) {
        assert_eq!(bars.took(at).burst_frame, Some(frames));
        frames += 1;
        at += 8 * MS;
    }
    // 2 s of 8 ms frames: the frames started before the span's end, and
    // the first at or after it.
    assert_eq!(frames, 251);
    assert_eq!(
        bars.next_due_ns(),
        Some(2_000 * MS + 250 * 8 * MS + 2_000 * MS)
    );
    // Without the span the count holds.
    let mut counted = BarSchedule::new(50, Some(2_000), 3).with_burst_span(None);
    counted.start(0);
    for _ in 0..3 {
        counted.took(2_000 * MS);
    }
    assert!(!counted.due(2_001 * MS));
}

#[test]
fn a_jittered_idle_falls_at_every_phase_of_the_period() {
    const T: u64 = 6_057_708;
    let gaps = |seed| {
        let mut bars = BarSchedule::new(50, Some(250), 1).with_jitter(seed, T);
        bars.start(0);
        let mut start = 0;
        let mut phases = Vec::new();
        for _ in 0..400 {
            let due = bars.next_due_ns().unwrap();
            phases.push((due - start - 250 * MS) * 8 / T);
            // The pacer starts each frame on the grid: whole periods.
            start = due.div_ceil(T) * T;
            bars.took(start);
        }
        phases
    };
    // Every eighth of the period is drawn, each about as often.
    let phases = gaps(Some(42));
    for eighth in 0..8 {
        let n = phases.iter().filter(|p| **p == eighth).count();
        assert!((30..=70).contains(&n), "eighth {eighth}: {n} of 400");
    }
    // The seed fixes the draw; another seed draws another.
    assert_eq!(gaps(Some(42)), phases);
    assert_ne!(gaps(Some(43)), phases);
    // Without a seed the idle is exact: the old, phase-locked scene.
    assert!(gaps(None).iter().all(|p| *p == 0));
}

// ---- the scene through the renderer -----------------------------------

fn shared() -> Arc<DeviceShared> {
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| {
        DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
    }))
}

/// The scene's window, offscreen.
struct Offscreen {
    shared: Arc<DeviceShared>,
    scene: DemoScene,
    window: WindowRenderer,
    target: RetainedTarget,
    delta: kui_records::FrameDelta,
    width: u32,
}

impl Offscreen {
    /// A 512 × 320 point scene at scale 2, its first (FULL) frame drawn
    /// with the crosshair at `pointer`.
    fn new(pointer: (f32, f32)) -> Self {
        let shared = shared();
        let scene = DemoScene::new(512.0, 320.0, 2.0);
        let (width, height) = scene.target_size();
        assert_eq!((width, height), (1024, 640));
        let mut this = Self {
            window: WindowRenderer::new(&shared, DemoScene::config()),
            target: RetainedTarget::new(&shared, width, height),
            delta: DemoScene::delta(),
            shared,
            scene,
            width,
        };
        this.scene.full(pointer, &mut this.delta);
        this.draw();
        this
    }

    fn draw(&mut self) {
        self.window.apply(&self.delta);
        self.window.render_full(&self.target);
        self.delta.reset();
    }

    fn pixels(&self) -> Vec<u8> {
        self.target.read_pixels(&self.shared)
    }

    /// The pixel at device (x, y) as sRGB r, g, b.
    fn at(&self, pixels: &[u8], x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.width + x) * 4) as usize;
        [pixels[i + 2], pixels[i + 1], pixels[i]]
    }
}

fn near(pixel: [u8; 3], colour: [u8; 3]) -> bool {
    pixel.iter().zip(colour).all(|(a, b)| a.abs_diff(b) <= 2)
}

const CROSS: [u8; 3] = [CROSSHAIR.r, CROSSHAIR.g, CROSSHAIR.b];
const BACK: [u8; 3] = [BACKGROUND.r, BACKGROUND.g, BACKGROUND.b];

/// Whether the vertical line covers column `x` (device px) at row 10, in
/// the top margin, and the horizontal one row `y` at column 10.
fn crosshair_at(view: &Offscreen, pixels: &[u8], x: u32, y: u32) -> (bool, bool) {
    let column = (x - 2..=x + 2).any(|x| near(view.at(pixels, x, 10), CROSS));
    let row = (y - 2..=y + 2).any(|y| near(view.at(pixels, 10, y), CROSS));
    (column, row)
}

#[test]
fn the_scene_draws_bars_and_a_crosshair() {
    let view = Offscreen::new((100.0, 80.0));
    let pixels = view.pixels();
    assert!(
        near(view.at(&pixels, 3, 600), BACK),
        "{:?}",
        view.at(&pixels, 3, 600)
    );
    // The crosshair, at the pointer times the scale.
    assert_eq!(crosshair_at(&view, &pixels, 200, 160), (true, true));
    // Two device pixels wide: nothing of it 3 px out.
    assert!(near(view.at(&pixels, 196, 10), BACK));
    assert!(near(view.at(&pixels, 204, 10), BACK));
    // A bar: R 40 and B 200 at its centre.
    let [left, top, right, bottom] = view.scene.bar_rect(40);
    let (cx, cy) = ((left + right) as u32, (top + bottom) as u32);
    let bar = view.at(&pixels, cx, cy);
    assert!(
        bar[0].abs_diff(40) <= 2 && bar[2].abs_diff(200) <= 2,
        "bar 40 at {cx},{cy}: {bar:?}"
    );
}

#[test]
fn a_pointer_move_is_two_row_writes_that_move_the_crosshair() {
    let mut view = Offscreen::new((100.0, 80.0));
    let before = view.pixels();
    // Positive control: the crosshair is where the pointer was.
    assert_eq!(crosshair_at(&view, &before, 200, 160), (true, true));
    assert_eq!(crosshair_at(&view, &before, 600, 400), (false, false));
    view.scene.move_pointer((300.0, 200.0), &mut view.delta);
    assert!(view.delta.segments().is_empty(), "no record writes");
    assert_eq!(view.delta.rows().len(), 2);
    let report = view.window.apply(&view.delta);
    assert_eq!(report.record_bytes, 0, "{report:?}");
    view.window.render_full(&view.target);
    view.delta.reset();
    let after = view.pixels();
    assert_eq!(crosshair_at(&view, &after, 600, 400), (true, true));
    assert_eq!(crosshair_at(&view, &after, 200, 160), (false, false));
}

#[test]
fn a_bar_tick_changes_the_bars() {
    let mut view = Offscreen::new((100.0, 80.0));
    let eleven = view.scene.bar_rect(11);
    view.scene.tick_bars(&mut view.delta);
    // Bar 10 now has bar 11's old height; every bar's segment is written.
    assert_eq!(view.scene.bar_rect(10)[1], eleven[1]);
    assert_eq!(
        view.delta.segments().len(),
        kui_render_bench::first_light::scene::BARS
    );
    view.draw();
}

#[test]
fn steady_frames_allocate_nothing_on_the_app_side_or_in_the_renderer() {
    let mut view = Offscreen::new((100.0, 80.0));
    // Warm up: the first frames of each kind may size things.
    for step in 0..8 {
        view.scene
            .move_pointer((100.0 + step as f32, 80.0), &mut view.delta);
        view.scene.tick_bars(&mut view.delta);
        view.draw();
    }
    let mut app = AllocSnapshot::default();
    let mut renderer = AllocSnapshot::default();
    for step in 0..120 {
        let before = AllocSnapshot::now();
        view.scene
            .move_pointer((120.0 + step as f32, 90.0), &mut view.delta);
        if step % 6 == 0 {
            view.scene.tick_bars(&mut view.delta);
        }
        let built = AllocSnapshot::now();
        app.add(built.since(before));
        view.window.apply(&view.delta);
        view.window.render_full(&view.target);
        view.delta.reset();
        renderer.add(AllocSnapshot::now().since(built));
    }
    assert_eq!(app.allocs(), 0, "building the deltas allocated: {app:?}");
    assert_eq!(
        renderer.region(AllocRegion::Own).allocs,
        0,
        "the renderer's own work allocated: {renderer:?}"
    );
}
