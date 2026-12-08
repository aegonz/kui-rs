//! A present deadline (F-446, `ControlFlow::PresentAt`): a paced window's
//! animation deadline (here a run of delayed starts) wakes the first frame
//! on the glass at or after it, solved by the pacer at each decide from its
//! live grid, work and lead, so no frame is built a refresh early (and
//! shows nothing) or lands a refresh late. On the 120 Hz panel, the 165 Hz
//! DELL and the 75 Hz LG, with the GPU time stepped mid-run so the lead
//! moves. A frame the pacer moves after its build draws the overlay band
//! at its moved time. A drift-only window's frame records read as the
//! motion gallery's no-visit steps, one refresh apart (F-671).
#![cfg(feature = "metrics")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kui_app::testing::{CompositeHarness, Env, Harness, Step};
use kui_app::{FrameProbe, Viewport};
use kui_core::anim::{Activity, Curve, Track};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, PAINT, PaintCx, PropsCx, Rd, lane};
use kui_core::slots::At;
use kui_core::time::FrameInstant;
use kui_counters::alloc::Counting;
use kui_frame::timings::{
    FrameStage, FrameTimings, PresentedSource, instant_from_stamp_ns, stamp_ns,
};
use kui_frame::{FrameKind, RefreshKind};
use kui_records::{
    EmitterBlend, EmitterCurve, EmitterRec, PaletteEntry, RingSpec, RowIndex, RowKind, RowLocal,
};
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Each frame's GPU time before the step, during it, and after.
const GPU: [Duration; 3] = [
    Duration::from_millis(1),
    Duration::from_millis(3),
    Duration::from_micros(500),
];

/// The owner's displays as the pacer reads them: period, kind, floor.
const DISPLAYS: [(&str, u64, RefreshKind, u32); 3] = [
    ("panel", 8_333_333, RefreshKind::Adaptive, 2),
    ("DELL", 6_057_708, RefreshKind::Fixed, 1),
    ("LG", 13_338_291, RefreshKind::Fixed, 1),
];

/// The gaps from one delayed start to the next, in tenths of a refresh:
/// near (inside the queue of frames before) and far (after idle), from a
/// point 0.3 T into a refresh: each gap keeps every start 0.3 T or 0.7 T
/// into one.
const GAPS: [u64; 12] = [204, 26, 30, 14, 200, 16, 34, 206, 24, 36, 14, 206];

/// The channel the warm-up ease runs on; the delayed starts run on the
/// channels after it, one each.
const EASE: u16 = 0;

/// The overlay band's palette slot.
const FX_SLOT: u16 = 3;

/// A node whose Props writes the sum of its channels to its row's
/// translation, keeping each channel's first sample time with a value
/// above 0 (a delayed start's `Snap` shows only after its start).
struct Probe {
    first: [Option<u64>; 1 + GAPS.len()],
}

impl Body for Probe {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let parent = cx
            .origin_row()
            .and_then(|row| RowIndex::new(row.index()).ok());
        let sample = cx.sample_time().map(stamp_ns);
        let mut sum = 0.0;
        for (channel, first) in (0_u16..).zip(&mut self.first) {
            let Some(value) = cx.anim_value(channel) else {
                continue;
            };
            sum += value;
            if value > 0.0 && first.is_none() {
                *first = sample;
            }
        }
        if let Some(row) = cx.row(0) {
            let local = RowLocal::new(parent, RowKind::Affine).with_translation(sum, 0.0);
            cx.delta().write_row(row, local);
        }
    }
}

struct Root;

impl Body for Root {}

/// A small paced window of `display` holding one probe.
fn window((_, period, kind, depth): (&str, u64, RefreshKind, u32)) -> (Harness, NodeId) {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_period(Duration::from_nanos(period))
        .paced(kind, GPU[0], depth);
    let mut node = None;
    let harness = Harness::with_root(env, Config::default(), |cx| {
        let root = cx.root();
        let spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        };
        let probe = Probe {
            first: [None; 1 + GAPS.len()],
        };
        node = cx.mount(Some(root), At::End, spec, probe).ok();
        Root
    });
    (harness, node.expect("the probe mounts"))
}

/// Ease the probe's warm-up channel over `over`: the pacer reads its floor
/// and the glass clock slews onto it.
fn ease(harness: &mut Harness, node: NodeId, over: Duration) {
    harness.edit(|lease| {
        assert!(lease.retarget_track(
            node,
            EASE,
            Activity::Decorative,
            0.0,
            100.0,
            over,
            Curve::Linear,
        ));
    });
}

/// The harness's frame records by frame, presented with the drawable's
/// own time.
fn timed(harness: &Harness) -> BTreeMap<u64, FrameTimings> {
    let mut records = Vec::new();
    harness.timings().ring().latest(usize::MAX, &mut records);
    records
        .into_iter()
        .filter(|record| record.presented_source == PresentedSource::DrawablePresentedTime)
        .map(|record| (record.frame_id, record))
        .collect()
}

/// On each display, a run of delayed starts, near and after idle, 0.3 T
/// and 0.7 T into a refresh, with the GPU time stepped up and back down
/// mid-run: each start is first shown by the first frame on the glass at
/// or after it (sampled at or after it, within a refresh), which reaches
/// the glass at its sample. Every frame built in the run presents, and
/// the run presents the starts' frames only. The lead the near starts are
/// called with moves with the GPU time: the solve reads the live one.
#[test]
fn each_delayed_start_wakes_the_first_frame_on_the_glass_at_or_after_it() {
    for display in DISPLAYS {
        let (name, period, _, _) = display;
        let t = period;
        let (mut harness, node) = window(display);
        ease(&mut harness, node, Duration::from_millis(400));
        let _ = harness.steps(240);
        let newest = timed(&harness)
            .values()
            .last()
            .map(|record| record.presented_ns)
            .expect("a presented frame");
        let now = stamp_ns(harness.now());
        let mut start = newest + (now.saturating_sub(newest) / t + 2) * t + 3 * t / 10;
        let mut starts = Vec::with_capacity(GAPS.len());
        for gap in GAPS {
            start += gap * t / 10;
            starts.push(start);
        }
        harness.edit(|lease| {
            for (channel, &at) in (1_u16..).zip(&starts) {
                let track = Track::new(
                    0.0,
                    100.0,
                    instant_from_stamp_ns(at).expect("an instant"),
                    Duration::from_micros(1),
                    Curve::Snap,
                );
                assert!(lease.register_track(node, channel, Activity::Decorative, track));
            }
        });
        // The edit's own frame.
        let _ = harness.step();
        // Stepped until every start shows, the GPU time 3 ms from the
        // fifth start's frame and 0.5 ms from the ninth's.
        let mut run = Step::default();
        let mut gpu = 0;
        loop {
            let shown = harness.body::<Probe>(node).expect("a probe").first;
            let done = shown[1..].iter().filter(|first| first.is_some()).count();
            if done == GAPS.len() {
                break;
            }
            let phase = done / 4;
            if phase != gpu {
                gpu = phase;
                harness.set_gpu_time(GPU[gpu]);
            }
            run.add(harness.step());
            assert!(
                stamp_ns(harness.now()) < start + 40 * t,
                "{name}: {done} starts shown"
            );
        }
        let _ = harness.steps(8);
        let first = harness.body::<Probe>(node).expect("a probe").first;
        let records = timed(&harness);
        let mut leads = Vec::with_capacity(GAPS.len());
        for (i, (&at, shown)) in starts.iter().zip(&first[1..]).enumerate() {
            let shown = shown.unwrap_or_else(|| panic!("{name}: start {i} shown"));
            assert!(
                shown >= at && shown - at < t,
                "{name}: start {i} shown {} ns from it",
                i128::from(shown) - i128::from(at)
            );
            let record = records
                .values()
                .find(|record| record.glass_ns == shown)
                .unwrap_or_else(|| panic!("{name}: start {i}'s frame"));
            assert_eq!(record.presented_ns, shown, "{name}: start {i} on its glass");
            let call = record.stamp(FrameStage::PresentCalled).expect("called");
            leads.push(record.link_target - call);
        }
        assert_eq!(
            run.builds, run.frames,
            "{name}: every build presents: {run:?}"
        );
        assert_eq!(
            run.frames,
            GAPS.len() as u64,
            "{name}: the starts' frames only: {run:?}"
        );
        // The lead follows the GPU time, once its prediction has the 3 ms
        // samples.
        let (before, after) = (leads[..4].iter().max(), leads[4..].iter().max());
        assert!(
            after
                .zip(before)
                .is_some_and(|(after, before)| *after >= before + 1_000_000),
            "{name}: the lead follows the GPU time: {leads:?}"
        );
    }
}

/// A steady paced frame reads the window loop's clock as often as it did
/// before the present deadline (the count on PR B's tip, 0de32dc45, with
/// only this counter added): a frame for `Continue` solves nothing.
#[test]
fn a_steady_paced_frame_reads_the_clock_as_before() {
    let mut lines = String::new();
    let mut counts = Vec::with_capacity(DISPLAYS.len());
    for display in DISPLAYS {
        let name = display.0;
        let (mut harness, node) = window(display);
        ease(&mut harness, node, Duration::from_secs(10));
        let _ = harness.steps(90);
        let reads = harness.clock_reads();
        let steady = harness.steps(120);
        assert_eq!(steady.frames, 120, "{name}");
        let reads = harness.clock_reads() - reads;
        writeln!(lines, "{name} {reads}").expect("a line written");
        counts.push((name, reads));
    }
    if let Some(out) = std::env::var_os("KUI_F446_READS_OUT") {
        std::fs::write(out, &lines).expect("the reads written");
    }
    for (name, reads) in counts {
        assert_eq!(
            reads,
            BASE_CLOCK_READS * 120,
            "{name}: the window loop's clock reads over 120 steady frames"
        );
    }
}

/// A node at `x` that asks to paint again at `at` until a frame samples
/// it.
struct Waker {
    at: Option<FrameInstant>,
    x: f32,
}

impl Body for Waker {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        if let Some(at) = self.at {
            cx.repaint_at(at);
        }
        cx.fill_rect([self.x, 0.0, 8.0, 8.0], kui_records::Paint::slot(1));
    }
}

/// A paced window parked on a present deadline works on nothing until it
/// comes: each stray tick of its stopped link runs one whole iteration of
/// its loop, which reads its clock once (its own `now`: the solve of the
/// frame's start, the park's, reads none; one solve in release, F-721, and
/// debug builds check it with a second), allocates nothing, presents and
/// builds nothing, makes no call on its link (no start, stop, arm or
/// disarm: on a window each takes the link thread's lock) and keeps it
/// stopped. Just after a burst's last frame, parked on the same deadline
/// while the link runs for that frame's reading, an iteration does the
/// same, though the start's solve then walks every target up to the
/// after-idle edge before the closed form. On every display. (The
/// perfcheck row `app/parked_iteration_paced` gates the same on the
/// built-in panel in the bench profile.)
#[test]
fn a_window_parked_on_a_present_deadline_works_on_nothing() {
    for (name, period, kind, depth) in DISPLAYS {
        let env = Env::PANEL
            .with_viewport(Viewport {
                width: 64,
                height: 64,
                scale: 1.0,
            })
            .with_max_drawable_px(Some((64, 64)))
            .with_period(Duration::from_nanos(period))
            .paced(kind, GPU[0], depth);
        let mut nodes = Vec::new();
        let mut harness = Harness::with_root(env, Config::default(), |cx| {
            let root = cx.root();
            let spec = MountSpec {
                flags: NodeFlags::WAKES,
                ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
            };
            for _ in 0..2 {
                let waker = Waker { at: None, x: 0.0 };
                nodes.extend(cx.mount(Some(root), At::End, spec, waker).ok());
            }
            Root
        });
        let [node, mover] = nodes[..] else {
            panic!("the wakers mount");
        };
        // A minute out, half a refresh off the grid.
        let wake = harness.now() + Duration::from_mins(1) + Duration::from_nanos(period / 2);
        harness.edit_body::<Waker, _>(node, LaneBits::from_bits(1 << PAINT), |waker| {
            waker.at = Some(FrameInstant::from_input(wake));
        });
        harness.steps(12);
        let armed = harness.armed();
        assert!(
            !harness.link_running() && armed.is_some_and(|at| at > harness.now() && at < wake),
            "{name}: parked on the start of the wake's frame: link {}, armed {armed:?}, wake {wake:?}",
            harness.link_running()
        );
        let (calls, reads) = (harness.link_calls(), harness.clock_reads());
        let parked = harness.steps(60);
        assert_eq!(
            harness.clock_reads() - reads,
            60,
            "{name}: one clock read an iteration"
        );
        assert_eq!(parked.allocs.region(0).allocs, 0, "{name}: no allocation");
        assert_eq!(
            (parked.frames, parked.builds),
            (0, 0),
            "{name}: no frame, no build"
        );
        assert_eq!(harness.link_calls(), calls, "{name}: no call on the link");
        assert!(
            !harness.link_running() && harness.armed() == armed,
            "{name}: still parked on its deadline: armed {:?}",
            harness.armed()
        );
        // Bursts of three frames, the second waker a pixel on each; then
        // one refresh just after the burst's last frame, the link running
        // for that frame's reading.
        let mut after = Step::default();
        for _ in 0..12 {
            for _ in 0..3 {
                harness.edit_body::<Waker, _>(mover, LaneBits::from_bits(1 << PAINT), |waker| {
                    waker.x = (waker.x + 1.0) % 32.0;
                });
                harness.step();
            }
            // The burst's last frame, a refresh late when the pacer held it.
            let mut late = 0;
            while harness.core().phases().wants_frame() {
                late += 1;
                assert!(late <= 4, "{name}: the burst's last frame is made");
                harness.step();
            }
            let armed = harness.armed();
            let (calls, reads) = (harness.link_calls(), harness.clock_reads());
            let step = harness.step();
            assert_eq!(
                harness.clock_reads() - reads,
                1,
                "{name}: just after a burst, one clock read an iteration"
            );
            assert_eq!(
                (step.frames, step.builds),
                (0, 0),
                "{name}: just after a burst, no frame, no build"
            );
            assert_eq!(
                harness.link_calls(),
                calls,
                "{name}: just after a burst, no call on the link"
            );
            assert!(
                harness.link_running() && harness.armed() == armed,
                "{name}: just after a burst, the link runs for the reading and the deadline \
                 stays: armed {:?}",
                harness.armed()
            );
            after.add(step);
            harness.steps(8);
            let armed = harness.armed();
            assert!(
                !harness.link_running() && armed.is_some_and(|at| at > harness.now() && at < wake),
                "{name}: after the burst, parked on the start of the wake's frame: armed {armed:?}"
            );
        }
        assert_eq!(
            after.allocs.region(0).allocs,
            0,
            "{name}: just after a burst, no allocation"
        );
    }
}

/// The window loop's clock reads a steady paced frame on PR B's tip
/// (0de32dc45 with the counter alone), on every display: 600 over 120
/// frames on each (the base's reads).
const BASE_CLOCK_READS: u64 = 5;

/// A paced composite window with a slow overlay-band loop, and the stamp
/// its last build sampled at.
fn band_window() -> (CompositeHarness, Arc<AtomicU64>) {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_background(Color::rgb(16, 20, 28))
        .paced(RefreshKind::Adaptive, GPU[0], 2);
    let sampled = Arc::new(AtomicU64::new(0));
    let into = Arc::clone(&sampled);
    let harness = CompositeHarness::with_root(env, Config::default(), |cx| {
        cx.set_palette(
            FX_SLOT,
            &[PaletteEntry::from_color(Color::rgb(255, 190, 40))],
        )
        .expect("the slot is in range");
        cx.set_frame_probe(FrameProbe {
            before: Box::new(move |_, _, _, sample_ns, _| {
                into.store(sample_ns, Ordering::Relaxed);
            }),
            after: Box::new(|_, _, _| {}),
            presented: None,
            timings: None,
            paced: None,
        });
        Root
    });
    (harness, sampled)
}

/// A band loop that moves half a pixel and 8 alpha steps a cycle: about 2
/// perceptible steps a second.
fn slow_ring() -> EmitterRec {
    EmitterRec::ring(RingSpec {
        anchor: [32.0, 32.0],
        from_r: 4.0,
        to_r: 4.5,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: FX_SLOT,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .with_alpha(8)
    .looping()
    .with_ambient_period_s(4.0)
}

/// A paced frame the pacer moves after its build (its drawable held past
/// its present call, pacing rule 7) draws the band's live emitters at its
/// moved glass estimate, in the renderer's order (render, replan,
/// composite): the renderer's next emitter wake is the loop's step after
/// the moved time, as after every other frame it is the step after the
/// frame's own, and the window's sample clock is raised to it. No
/// composite goes unnoted.
#[test]
fn a_moved_frame_draws_the_band_at_its_moved_glass() {
    let (mut harness, sampled) = band_window();
    let period = harness.period();
    let root = harness.root();
    harness.edit(|lease| assert!(lease.band().play(root, 0, slow_ring())));
    let _ = harness.steps(120);
    let after_planned = |harness: &CompositeHarness| {
        let renderer = harness
            .core()
            .drawing()
            .expect("the window draws")
            .renderer();
        let wake = renderer
            .emitter_wake_ns(true)
            .expect("the loop's next step");
        wake - stamp_ns(harness.core().planned_target())
    };
    let step = after_planned(&harness);
    assert!(step > 0);
    let counts = harness.core().counts();
    let replans = counts.replans();
    harness.hold_next_acquire(period * 3 / 2);
    let mut steps = 0;
    while counts.replans() == replans {
        let _ = harness.step();
        steps += 1;
        assert!(steps < 240, "a frame is moved");
    }
    assert_eq!(counts.replans(), replans + 1);
    // The moved frame was the step's last: its build sampled a refresh or
    // more before the glass it was moved to.
    let built = sampled.load(Ordering::Relaxed);
    let moved = stamp_ns(harness.core().planned_target());
    let period_ns = u64::try_from(period.as_nanos()).expect("a period");
    assert!(
        moved >= built + period_ns,
        "the sample clock raised to the move: built at {built}, now {moved}"
    );
    assert_eq!(after_planned(&harness), step, "the band drawn at the move");
    let run = harness.steps(120);
    assert_eq!(run.builds, run.frames, "{run:?}");
    let upload = harness
        .core()
        .drawing()
        .expect("the window draws")
        .renderer()
        .counters()
        .upload;
    assert_eq!(upload.unnoted_band_waits, 0, "every composite was noted");
}

/// A paced window of `display` whose only motion is a looping overlay-band
/// item (the motion gallery's drift: `Run ambients`), and the nodes each
/// build visited, by frame. It draws, so the band's steps present.
fn drift_window(
    (_, period, kind, depth): (&str, u64, RefreshKind, u32),
) -> (Harness, Arc<std::sync::Mutex<BTreeMap<u64, u64>>>) {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_period(Duration::from_nanos(period))
        .with_background(Color::rgb(16, 20, 28))
        .with_pixels()
        .paced(kind, GPU[0], depth);
    let visited = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let before = Arc::new(AtomicU64::new(0));
    let (into, from) = (Arc::clone(&visited), Arc::clone(&before));
    let harness = Harness::with_root(env, Config::default(), |cx| {
        cx.set_palette(
            FX_SLOT,
            &[PaletteEntry::from_color(Color::rgb(255, 190, 40))],
        )
        .expect("the slot is in range");
        cx.set_frame_probe(FrameProbe {
            before: Box::new(move |_, _, _, _, visits| {
                before.store(visits.nodes_visited(), Ordering::Relaxed);
            }),
            after: Box::new(move |frame_id, visits, _| {
                let ran = visits.nodes_visited() - from.load(Ordering::Relaxed);
                into.lock().expect("the map").insert(frame_id, ran);
            }),
            presented: None,
            timings: None,
            paced: None,
        });
        Root
    });
    (harness, visited)
}

/// A ring loop that changes perceptibly well inside the fastest display's
/// refresh, so it steps every refresh, as the gallery's drift does.
fn drift() -> EmitterRec {
    EmitterRec::ring(RingSpec {
        anchor: [32.0, 32.0],
        from_r: 4.0,
        to_r: 26.0,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: FX_SLOT,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .looping()
    .with_ambient_period_s(0.5)
}

/// The motion gallery's F-446 readout (`kui-proofs`, `motion_gallery`)
/// tells an ambient's steps by their frame records: built for `Animation`
/// (the scheduler's kind, which kui-host writes into each record, F-671),
/// with no input, by a build that visited no node. On each display a
/// drift-only paced window reads that way on every frame, and its steps
/// reach the glass one refresh apart: every gap the readout counts is 1.
/// Before F-671 no record carried a kind, so the readout counted none.
///
/// In this harness a step that lands a refresh late is a refresh with no
/// frame, so a pacer that leaves a refresh between steps fails the frame
/// count before the gaps are read; the gap check reads the steps as the
/// readout does, and the F-446 tests own the late step itself.
#[test]
fn a_drift_only_window_reads_as_no_visit_steps_one_refresh_apart() {
    for display in DISPLAYS {
        let (name, period, _, _) = display;
        let step = drift().loop_step_ns(1.0);
        assert!(step < period / 2, "{name}: the drift steps every refresh");
        let (mut harness, visited) = drift_window(display);
        let root = harness.root();
        harness.edit(|lease| assert!(lease.band().play(root, 0, drift())));
        // The floor read and the glass estimate settled.
        let _ = harness.steps(60);
        let settled = timed(&harness)
            .keys()
            .last()
            .copied()
            .expect("a presented frame");
        let run = harness.steps(120);
        assert_eq!(
            (run.builds, run.frames),
            (120, 120),
            "{name}: a step every refresh"
        );
        let visited = visited.lock().expect("the map");
        let mut steps = 0;
        let mut last: Option<u64> = None;
        for record in timed(&harness).into_values() {
            if record.frame_id <= settled {
                continue;
            }
            let id = record.frame_id;
            assert_eq!(record.kind, Some(FrameKind::Animation), "{name}: {id}");
            assert_eq!(record.input_count, 0, "{name}: {id}");
            assert_eq!(visited.get(&id), Some(&0), "{name}: {id} visits nothing");
            if let Some(last) = last {
                let gap = (record.presented_ns - last + period / 2) / period;
                assert_eq!(gap, 1, "{name}: {id} a refresh after the step before");
            }
            last = Some(record.presented_ns);
            steps += 1;
        }
        assert!(steps >= 110, "{name}: {steps} steps read");
    }
}
