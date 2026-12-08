//! A paced window samples each frame at the pacer's glass estimate
//! (F-449): what a frame shows is the instant it reaches the glass, on the
//! 120 Hz panel two refreshes after the latch its present call is aimed at,
//! on the 165 Hz DELL and the 75 Hz LG one. The fake surface lands each
//! frame at its display's depth ([`Env::paced`]).
#![cfg(feature = "metrics")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kui_app::testing::{Env, Harness};
use kui_app::{FrameProbe, Viewport};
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

/// The stamp the core sampled each built frame at, by frame id, from its
/// before-build hook ([`FrameProbe::before`]): what the frame's animations
/// sampled at, whatever the probe body read (room for every frame of a
/// test made up front).
#[derive(Clone)]
struct BuiltAt(Arc<Mutex<Vec<(u64, u64)>>>);

impl BuiltAt {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::with_capacity(1 << 14))))
    }

    fn probe(&self) -> FrameProbe {
        let into = self.clone();
        FrameProbe {
            before: Box::new(move |_, frame_id, _, sample_ns, _| {
                into.0
                    .lock()
                    .expect("the samples")
                    .push((frame_id, sample_ns));
            }),
            after: Box::new(|_, _, _| {}),
            presented: None,
            timings: None,
            paced: None,
        }
    }

    /// The stamp frame `frame_id` was built at.
    fn of(&self, frame_id: u64) -> Option<u64> {
        let samples = self.0.lock().expect("the samples");
        samples
            .binary_search_by_key(&frame_id, |&(id, _)| id)
            .ok()
            .map(|at| samples[at].1)
    }
}

/// A small paced window of `display` holding one probe, and the core's
/// sample stamp of each frame.
fn window((_, period, kind, depth): (&str, u64, RefreshKind, u32)) -> (Harness, NodeId, BuiltAt) {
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
    let built_at = BuiltAt::new();
    let harness = Harness::with_root(env, Config::default(), |cx| {
        cx.set_frame_probe(built_at.probe());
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
    (harness, node.expect("the probe mounts"), built_at)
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
/// reaches the glass at the instant it sampled. The offset is kept across
/// a rest: an ease after it starts on the glass (the pacer's own test
/// covers a floor that changed before the rest, taken at once).
#[test]
fn a_paced_frame_samples_at_the_instant_it_reaches_the_glass() {
    for display in DISPLAYS {
        let (name, period, _, depth) = display;
        let (mut harness, node, built_at) = window(display);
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
        // The core sampled each frame at its estimate, in order.
        let samples = samples(&harness, node);
        assert!(samples.windows(2).all(|pair| pair[1] > pair[0]), "{name}");
        for record in &timed {
            assert_eq!(
                built_at.of(record.frame_id),
                Some(record.glass_ns),
                "{name}: frame {} sampled at its glass",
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
        let (mut harness, node, built_at) = window(display);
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
        run(&mut harness, 60, &mut records);
        let probe = harness.body::<Probe>(node).expect("a probe");
        let mut checked = 0;
        for record in timed(&records)
            .iter()
            .filter(|record| record.frame_id > rested)
        {
            let at = instant_from_stamp_ns(record.presented_ns).expect("a presented instant");
            let sample = built_at.of(record.frame_id).expect("a built frame");
            assert_eq!(
                sample, record.presented_ns,
                "{name}: frame {} sampled at its presented time",
                record.frame_id
            );
            // The probe's reading there (its samples rise frame by frame).
            let index = probe
                .samples
                .iter()
                .position(|&at| at == sample)
                .unwrap_or_else(|| panic!("{name}: frame {} read", record.frame_id));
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

/// A deadline on the sample clock (a track's delayed start, an explicit
/// schedule) wakes the window a lead before the frame seen at it: the lead
/// is taken to the frame's glass estimate, so the first frame after the
/// wait samples at the start to within a refresh, and reaches the glass
/// at its sample. With the target's lead it would wake the floor's
/// refreshes late. Nothing but the edit's own frame is built in the wait.
#[test]
fn a_delayed_start_wakes_the_frame_seen_at_it() {
    for display in DISPLAYS {
        let (name, period, _, _) = display;
        let (mut harness, node, built_at) = window(display);
        let mut records = BTreeMap::new();
        // The floor read and the slew done, then a rest.
        ease(&mut harness, node, Duration::from_millis(400));
        run(&mut harness, 240, &mut records);
        // Off the refresh grid, 20 refreshes out.
        let start = harness.now() + Duration::from_nanos(20 * period + period / 3);
        let track = Track::new(0.0, 100.0, start, Duration::from_millis(500), Curve::Linear);
        harness.edit(|lease| {
            assert!(lease.register_track(node, EASE, Activity::Decorative, track));
        });
        let from = samples(&harness, node).len();
        let mut builds = 0;
        let mut shown = None;
        for _ in 0..40 {
            let step = harness.step();
            if let Some(&first) = samples(&harness, node).get(from) {
                shown = Some(first);
                break;
            }
            builds += step.builds;
        }
        let shown = shown.unwrap_or_else(|| panic!("{name}: no frame at the start"));
        let start_ns = stamp_ns(start);
        assert!(
            shown >= start_ns && shown - start_ns < period,
            "{name}: sampled {} ns from the start",
            i128::from(shown) - i128::from(start_ns)
        );
        assert!(builds <= 1, "{name}: {builds} frames built in the wait");
        run(&mut harness, 10, &mut records);
        let seen = timed(&records)
            .into_iter()
            .find(|record| record.glass_ns == shown)
            .unwrap_or_else(|| panic!("{name}: the woken frame's record"));
        assert_eq!(seen.presented_ns, shown, "{name}: seen at its sample");
        assert_eq!(
            built_at.of(seen.frame_id),
            Some(shown),
            "{name}: built there"
        );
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
    let (mut harness, node, built_at) = window(display);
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
        assert_eq!(
            built_at.of(last.frame_id),
            Some(last.glass_ns),
            "sampled there at depth {depth}"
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
/// read again), onto one with no period, where the window steps the
/// scheduler's slots and samples at their targets, then back onto a paced
/// one. The samples never go back; on the slots they stand at the last
/// paced one for at most the floor's refreshes (ruling R3), then move on;
/// back on the pacer the offset slews up from the slots' 0, with no jump.
/// (The fake surface keeps its period, so each grid keeps it: another
/// period is the pacer's test `a_new_display_keeps_the_glass_clock`.)
#[test]
fn a_display_change_mid_ease_never_samples_back() {
    let display = DISPLAYS[0];
    let (name, period, _, depth) = display;
    let (mut harness, node, built_at) = window(display);
    let mut records = BTreeMap::new();
    ease(&mut harness, node, Duration::from_secs(6));
    run(&mut harness, 60, &mut records);
    let moved = |id, period_ns| WindowEvent::DisplayChanged {
        display: PaceDisplay {
            id,
            period_ns,
            kind: RefreshKind::Adaptive,
        },
        max_drawable_px: Some((64, 64)),
    };
    harness.send(moved(2, period));
    run(&mut harness, 60, &mut records);
    let before_slots = samples(&harness, node).len();
    let last_paced = records.keys().last().copied().unwrap_or(0);
    harness.send(moved(3, 0));
    run(&mut harness, 60, &mut records);
    let before_paced = samples(&harness, node).len();
    let last_slot = records.keys().last().copied().unwrap_or(0);
    harness.send(moved(4, period));
    run(&mut harness, 120, &mut records);
    let samples = samples(&harness, node);
    assert!(
        samples.windows(2).all(|pair| pair[1] >= pair[0]),
        "the samples never go back: {samples:?}"
    );
    let stood = samples[before_slots - 1..before_paced]
        .windows(2)
        .take_while(|pair| pair[1] == pair[0])
        .count();
    assert!(
        (1..=depth as usize).contains(&stood),
        "stood {stood} frames on the slots"
    );
    assert!(
        before_paced > before_slots + 50,
        "the ease plays on the slots"
    );
    // Each paced frame before the slots was sampled at its estimate, and
    // no estimate went back across the changes.
    let timed = timed(&records);
    for record in timed
        .iter()
        .filter(|record| record.frame_id <= last_paced && record.glass_ns > 0)
    {
        assert_eq!(
            built_at.of(record.frame_id),
            Some(record.glass_ns),
            "{name}: frame {} sampled at its glass",
            record.frame_id
        );
    }
    let estimates: Vec<u64> = timed
        .iter()
        .map(|record| record.glass_ns)
        .filter(|&glass| glass > 0)
        .collect();
    assert!(
        estimates.windows(2).all(|pair| pair[1] >= pair[0]),
        "the estimates never go back"
    );
    // Back on the pacer: from the slots' offset 0, slewed onto the floor.
    let back: Vec<FrameTimings> = timed
        .iter()
        .filter(|record| record.frame_id > last_slot && record.glass_ns > 0)
        .copied()
        .collect();
    assert_eq!(back[0].glass_ns, back[0].link_target, "{name}: from 0");
    assert_slewed(name, &back);
    let last = back.last().expect("paced frames");
    assert_eq!(
        (last.glass_ns - last.link_target, last.presented_ns),
        (u64::from(depth) * period, last.glass_ns),
        "{name}: converged again"
    );
}

/// A steady paced frame allocates nothing, the glass clock included.
#[test]
fn a_steady_paced_frame_allocates_nothing() {
    for display in DISPLAYS {
        let (mut harness, node, _) = window(display);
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
        let (mut harness, node, _) = window(display);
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
