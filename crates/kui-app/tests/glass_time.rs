//! A paced window samples each frame at the pacer's glass estimate
//! (F-449): what a frame shows is the instant it reaches the glass, on the
//! 120 Hz panel two refreshes after the latch its present call is aimed at,
//! on the 165 Hz DELL and the 75 Hz LG one. The fake surface lands each
//! frame at its display's depth ([`Env::paced`]).
#![cfg(feature = "metrics")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness};
use kui_core::anim::{Activity, Curve, Track};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, PropsCx, Rd, lane};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_frame::timings::{
    FrameStage, FrameTimings, PaceSample, PresentedSource, instant_from_stamp_ns, stamp_ns,
};
use kui_frame::{GLASS_SLEW_DIV, PaceDisplay, RefreshKind};
use kui_host::event::WindowEvent;
use kui_records::{RowIndex, RowKind, RowLocal};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The channel the probe's ease runs on.
const EASE: u16 = 0;

/// Each frame's GPU time.
const GPU: Duration = Duration::from_millis(1);

/// The owner's displays as the pacer reads them: period, kind, floor.
const DISPLAYS: [(&str, u64, RefreshKind, u32); 3] = [
    ("panel", 8_333_333, RefreshKind::Adaptive, 2),
    ("DELL", 6_057_708, RefreshKind::Fixed, 1),
    ("LG", 13_338_291, RefreshKind::Fixed, 1),
];

/// A node whose Props writes its ease to its row's translation, keeping
/// each sample time it ran at and the value it read there (room for every
/// frame of a test made up front, so a steady frame's count is the
/// window's own).
struct Probe {
    samples: Vec<u64>,
    values: Vec<f32>,
}

impl Probe {
    fn new() -> Self {
        Self {
            samples: Vec::with_capacity(1 << 14),
            values: Vec::with_capacity(1 << 14),
        }
    }
}

impl Body for Probe {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let parent = cx
            .origin_row()
            .and_then(|row| RowIndex::new(row.index()).ok());
        if let Some(value) = cx.anim_value(EASE) {
            if let Some(at) = cx.sample_time() {
                self.samples.push(stamp_ns(at));
                self.values.push(value);
            }
            if let Some(row) = cx.row(0) {
                let local = RowLocal::new(parent, RowKind::Affine).with_translation(value, 0.0);
                cx.delta().write_row(row, local);
            }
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
        .paced(kind, GPU, depth);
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
        node = cx.mount(Some(root), At::End, spec, Probe::new()).ok();
        Root
    });
    (harness, node.expect("the probe mounts"))
}

/// Ease the probe from 0 to 100 over `over`.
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

fn samples(harness: &Harness, node: NodeId) -> &[u64] {
    &harness.body::<Probe>(node).expect("a probe").samples
}

/// The harness's frame records, gathered into `into` by frame (a newer
/// read of a record, amended since, replaces the older).
fn gather(harness: &Harness, into: &mut BTreeMap<u64, FrameTimings>) {
    let mut records = Vec::new();
    harness.timings().ring().latest(usize::MAX, &mut records);
    for record in records {
        into.insert(record.frame_id, record);
    }
}

/// Records presented with the drawable's own time.
fn timed(records: &BTreeMap<u64, FrameTimings>) -> Vec<FrameTimings> {
    records
        .values()
        .filter(|record| record.presented_source == PresentedSource::DrawablePresentedTime)
        .copied()
        .collect()
}

/// `refreshes` steps, gathering the records every 100.
fn run(harness: &mut Harness, refreshes: u32, records: &mut BTreeMap<u64, FrameTimings>) {
    for done in 0..refreshes {
        harness.step();
        if done % 100 == 99 {
            gather(harness, records);
        }
    }
    gather(harness, records);
}

/// Rule 8's slew from record to record: each frame's glass estimate
/// advances by its target's advance within ⌈advance / 8⌉, and never goes
/// back.
fn assert_slewed(name: &str, records: &[FrameTimings]) {
    for pair in records.windows(2) {
        let advance = pair[1].link_target - pair[0].link_target;
        let step = pair[1]
            .glass_ns
            .checked_sub(pair[0].glass_ns)
            .unwrap_or_else(|| panic!("{name}: frame {}'s glass went back", pair[1].frame_id));
        assert!(
            step.abs_diff(advance) <= advance.div_ceil(GLASS_SLEW_DIV),
            "{name}: frame {}'s glass moved {step} for a target's {advance}",
            pair[1].frame_id
        );
    }
}

/// On each display a paced frame's sample time is its glass estimate,
/// which is its target until the pacer reads a floor (the frames planned
/// before its grid had an anchor are unread, sampled at the target), then
/// slews to the target plus the floor's refreshes, where every frame
/// reaches the glass at the instant it sampled. An ease after a rest
/// starts there at once.
#[test]
fn a_paced_frame_samples_at_the_instant_it_reaches_the_glass() {
    for display in DISPLAYS {
        let (name, period, _, depth) = display;
        let (mut harness, node) = window(display);
        let mut records = BTreeMap::new();
        ease(&mut harness, node, Duration::from_millis(600));
        run(&mut harness, 120, &mut records);
        // A rest past the floor's span, then a second ease.
        run(&mut harness, 240, &mut records);
        let rested = records.keys().last().copied().unwrap_or(0);
        ease(&mut harness, node, Duration::from_millis(500));
        run(&mut harness, 30, &mut records);
        let timed = timed(&records);
        let unread = timed
            .iter()
            .take_while(|record| record.pace == PaceSample::Unread)
            .count();
        assert!(unread >= 1, "{name}: the first frame is unread");
        assert!(
            timed[..unread]
                .iter()
                .all(|record| record.glass_ns == record.link_target),
            "{name}: sampled at the target before a floor"
        );
        assert_slewed(name, &timed);
        // Converged within the slew: 8 frames a refresh of floor, and the
        // pacer's startup probes.
        let from = unread + 8 * depth as usize + 8;
        for record in &timed[from..] {
            assert_eq!(
                record.pace,
                PaceSample::Read {
                    late: depth as i8,
                    floor: depth as i8
                },
                "{name}: frame {}",
                record.frame_id
            );
            assert_eq!(
                record.glass_ns, record.presented_ns,
                "{name}: frame {} sampled at its glass",
                record.frame_id
            );
            assert_eq!(
                record.glass_ns - record.link_target,
                u64::from(depth) * period
            );
        }
        let first_after_rest = timed
            .iter()
            .find(|record| record.frame_id > rested)
            .expect("the second ease's frames");
        assert_eq!(
            first_after_rest.glass_ns, first_after_rest.presented_ns,
            "{name}: after a rest at once"
        );
        // The core sampled at each frame's estimate, in order.
        let samples = samples(&harness, node);
        assert!(samples.windows(2).all(|pair| pair[1] > pair[0]), "{name}");
        for record in &timed[from..] {
            assert!(
                samples.contains(&record.glass_ns),
                "{name}: frame {} not sampled at its glass",
                record.frame_id
            );
        }
    }
}

/// An ease whose start is an outside instant (the clock's reading, as an
/// input event's time would be) shows on each paced frame the curve at the
/// instant that frame reaches the glass: the track sampled at its
/// presented time, `presented − start` into it. The first frame after the
/// rest before it is one of them.
#[test]
fn an_outside_start_shows_the_curve_at_the_presented_time() {
    for display in DISPLAYS {
        let name = display.0;
        let (mut harness, node) = window(display);
        let mut records = BTreeMap::new();
        // The floor read and the slew done, then a rest.
        ease(&mut harness, node, Duration::from_millis(400));
        run(&mut harness, 240, &mut records);
        let rested = records.keys().last().copied().unwrap_or(0);
        let track = Track::new(
            0.0,
            100.0,
            harness.now(),
            Duration::from_secs(1),
            Curve::Linear,
        );
        harness.edit(|lease| {
            assert!(lease.register_track(node, EASE, Activity::Decorative, track));
        });
        // Each built frame's probe entry: the newest record after the
        // step that built it.
        let mut built = BTreeMap::new();
        let mut newest = Vec::with_capacity(1);
        for _ in 0..60 {
            let before = samples(&harness, node).len();
            harness.step();
            if samples(&harness, node).len() > before {
                newest.clear();
                harness.timings().ring().latest(1, &mut newest);
                built.insert(newest[0].frame_id, before);
            }
        }
        gather(&harness, &mut records);
        let probe = harness.body::<Probe>(node).expect("a probe");
        let mut checked = 0;
        for record in timed(&records)
            .iter()
            .filter(|record| record.frame_id > rested)
        {
            let at = instant_from_stamp_ns(record.presented_ns).expect("a presented instant");
            let index = *built
                .get(&record.frame_id)
                .unwrap_or_else(|| panic!("{name}: frame {} built", record.frame_id));
            assert_eq!(
                probe.samples[index], record.presented_ns,
                "{name}: frame {} sampled at its presented time",
                record.frame_id
            );
            let (shown, curve) = (probe.values[index], track.sample(at));
            assert!(
                (shown - curve).abs() < 1e-3,
                "{name}: frame {} shows {shown}, the curve at its presented time {curve}",
                record.frame_id
            );
            checked += 1;
        }
        assert!(checked >= 40, "{name}: {checked} frames checked");
    }
}

/// The display's depth steps mid-ease, 1 → 2 → 1 → 3 on a 120 Hz fixed
/// display: each floor change is followed within the slew (no sample step
/// past 9/8 or under 7/8 of its target's), and the estimate converges on
/// the glass again at each depth.
#[test]
fn a_depth_change_mid_ease_is_slewed_onto_the_new_glass() {
    let display = ("fixed 120 Hz", 8_333_333, RefreshKind::Fixed, 1);
    let period = display.1;
    let (mut harness, node) = window(display);
    let mut records = BTreeMap::new();
    ease(&mut harness, node, Duration::from_secs(20));
    let mut phase = |harness: &mut Harness, depth: u32, refreshes| {
        harness.set_glass_depth(depth);
        run(harness, refreshes, &mut records);
        let last = timed(&records).last().copied().expect("frames");
        assert_eq!(
            (last.glass_ns - last.link_target, last.presented_ns),
            (u64::from(depth) * period, last.glass_ns),
            "converged at depth {depth}"
        );
    };
    phase(&mut harness, 1, 100);
    phase(&mut harness, 2, 100);
    // Back down: the queue drains on the pacer's probe of the raised floor.
    phase(&mut harness, 1, 200);
    phase(&mut harness, 3, 150);
    let timed = timed(&records);
    assert_slewed(display.0, &timed);
    let offsets: Vec<u64> = timed
        .iter()
        .map(|record| (record.glass_ns - record.link_target) / (period / 8))
        .collect();
    assert!(
        offsets.windows(2).any(|pair| pair[0] > 8 && pair[0] < 16),
        "slewed between T and 2T: {offsets:?}"
    );
    let samples = samples(&harness, node);
    assert!(samples.windows(2).all(|pair| pair[1] > pair[0]));
}

/// A display change mid-ease: onto another display (a new grid, its floor
/// read again) and then onto one with no period, where the window steps
/// the scheduler's slots and samples at their targets. The samples never
/// go back; on the slots they stand at the last paced one for at most the
/// floor's refreshes (ruling R3), then move on.
#[test]
fn a_display_change_mid_ease_never_samples_back() {
    let display = DISPLAYS[0];
    let (mut harness, node) = window(display);
    let mut records = BTreeMap::new();
    ease(&mut harness, node, Duration::from_secs(4));
    run(&mut harness, 60, &mut records);
    let moved = |id, period_ns| WindowEvent::DisplayChanged {
        display: PaceDisplay {
            id,
            period_ns,
            kind: RefreshKind::Adaptive,
        },
        max_drawable_px: Some((64, 64)),
    };
    harness.send(moved(2, display.1));
    run(&mut harness, 60, &mut records);
    let before_slots = samples(&harness, node).len();
    harness.send(moved(3, 0));
    run(&mut harness, 60, &mut records);
    let samples = samples(&harness, node);
    assert!(
        samples.windows(2).all(|pair| pair[1] >= pair[0]),
        "the samples never go back: {samples:?}"
    );
    let stood = samples[before_slots - 1..]
        .windows(2)
        .take_while(|pair| pair[1] == pair[0])
        .count();
    assert!(
        stood <= display.3 as usize,
        "stood {stood} frames on the slots"
    );
    assert!(
        samples.len() > before_slots + 50,
        "the ease plays on the slots"
    );
    // The paced frames before the change were sampled at their glass.
    let timed = timed(&records);
    assert!(
        timed
            .iter()
            .filter(|record| record.glass_ns > 0)
            .any(|record| record.glass_ns == record.presented_ns)
    );
}

/// A steady paced frame allocates nothing, the glass clock included.
#[test]
fn a_steady_paced_frame_allocates_nothing() {
    for display in DISPLAYS {
        let (mut harness, node) = window(display);
        ease(&mut harness, node, Duration::from_secs(10));
        // Past the startup probes and the confirming one: every refresh
        // then builds a frame.
        let _ = harness.steps(90);
        harness.assert_no_allocs(120, |_| {});
    }
}

/// The present calls of a paced ease after warm-up, as offsets from the
/// first counted frame's target: `(target, call)` frame by frame. The
/// control run of F-449 (the core sampling at the target, the pacer
/// unchanged) prints the same lines.
#[test]
fn the_present_calls_are_the_pacers() {
    let mut lines = String::new();
    for display in DISPLAYS {
        let (mut harness, node) = window(display);
        let mut records = BTreeMap::new();
        ease(&mut harness, node, Duration::from_secs(4));
        run(&mut harness, 200, &mut records);
        let timed = timed(&records);
        let from = i128::from(timed[40].link_target);
        for record in &timed[40..] {
            let call = record.stamp(FrameStage::PresentCalled).expect("called");
            writeln!(
                lines,
                "{} {} {} {}",
                display.0,
                record.frame_id,
                i128::from(record.link_target) - from,
                i128::from(call) - from
            )
            .expect("a line written");
        }
    }
    if let Some(out) = std::env::var_os("KUI_F449_CALLS_OUT") {
        std::fs::write(out, &lines).expect("the calls written");
    }
    assert!(lines.lines().count() > 400);
}
