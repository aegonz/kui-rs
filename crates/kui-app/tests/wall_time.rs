//! Wall time in a window (MT-7b, MT-D4 §5.2 tests 13–21):
//! wall-second and wall-minute nodes, D9's second ask after a sub-bar step,
//! anchor-read cadence and 0 reads with no `WALL` reader, `reanchor_wall()` at
//! the call (H1) and `zone_changed()`, silent steps within A6's bound, 400 ppm
//! slew under A4's rate-aware bar, occlusion exposure reading one anchor,
//! motion-mode independence, sleep models, and harness controls.

use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness, Step};
use kui_core::anim::MotionMode;
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, PAINT, PaintCx, Rd, lane};
use kui_core::slots::At;
use kui_core::time::FrameInstant;
use kui_frame::RefreshKind;
use kui_host::event::WindowEvent;

const MS: Duration = Duration::from_millis(1);
const S: Duration = Duration::from_secs(1);
const NS_PER_SEC: i64 = 1_000_000_000;
const NS_PER_MIN: i64 = 60 * NS_PER_SEC;
const GPU: Duration = Duration::from_millis(1);
const HZ_120: Duration = Duration::from_nanos(8_333_333);
const HZ_165: Duration = Duration::from_nanos(6_057_669);
const HZ_75: Duration = Duration::from_nanos(13_333_333);

struct Root;
impl Body for Root {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WallMode {
    /// Draw `floor(wall_ns / unit_ns)` and ask for `(floor + 1) * unit_ns` (MT-D4 §2.6).
    Unit(i64),
    /// Ask every frame (`repaint_next_frame`) and record `wall_ns`.
    EveryFrame,
    /// Observe `wall_ns` and `zone_epoch` without asking for any wake of its own.
    Passive,
}

struct WallNode {
    mode: WallMode,
    active: bool,
    drawn: Vec<i64>,
    walls: Vec<Option<i64>>,
    samples: Vec<FrameInstant>,
    cached_epoch: Option<u32>,
    epoch_rebuilds: u32,
}

impl WallNode {
    const fn new(mode: WallMode, active: bool) -> Self {
        Self {
            mode,
            active,
            drawn: Vec::new(),
            walls: Vec::new(),
            samples: Vec::new(),
            cached_epoch: None,
            epoch_rebuilds: 0,
        }
    }
}

impl Body for WallNode {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let sample = cx.sample_time();
        let wall = cx.wall_ns();
        let epoch = cx.zone_epoch();
        if self.cached_epoch != Some(epoch) {
            self.cached_epoch = Some(epoch);
            self.epoch_rebuilds += 1;
        }
        self.samples.push(sample);
        self.walls.push(wall);
        let width = match (self.mode, wall) {
            (WallMode::Unit(unit), Some(w)) => {
                let floored = w.div_euclid(unit);
                self.drawn.push(floored);
                if self.active
                    && let Some(next) = cx.at_wall((floored + 1) * unit)
                {
                    cx.repaint_at(next);
                }
                #[allow(clippy::cast_precision_loss)]
                {
                    1.0 + (floored.rem_euclid(10_000) as f32) + (epoch as f32) * 0.1
                }
            }
            (WallMode::EveryFrame, _) => {
                if self.active {
                    cx.repaint_next_frame();
                }
                #[allow(clippy::cast_precision_loss)]
                {
                    1.0 + (self.samples.len() % 100) as f32
                }
            }
            (WallMode::Passive, Some(w)) => {
                self.drawn.push(w);
                #[allow(clippy::cast_precision_loss)]
                {
                    1.0 + (w.div_euclid(NS_PER_SEC).rem_euclid(10_000) as f32)
                        + (epoch as f32) * 0.1
                }
            }
            (_, None) => 0.5,
        };
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }
}

struct PlainWaker {
    every_frame: bool,
    once_after: Option<Duration>,
    paints: u32,
}

impl PlainWaker {
    const fn every_frame() -> Self {
        Self {
            every_frame: true,
            once_after: None,
            paints: 0,
        }
    }

    const fn once_after(after: Duration) -> Self {
        Self {
            every_frame: false,
            once_after: Some(after),
            paints: 0,
        }
    }
}

impl Body for PlainWaker {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        if self.every_frame {
            cx.repaint_next_frame();
        } else if let Some(after) = self.once_after.take() {
            cx.repaint_at(cx.sample_time() + after);
        }
        #[allow(clippy::cast_precision_loss)]
        let width = 1.0 + (self.paints % 100) as f32;
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }
}

fn wall_spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::WALL,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

fn waking_spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::WAKES,
        ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

fn with_wall_nodes(env: Env, specs: &[(WallMode, bool)]) -> (Harness, Vec<NodeId>) {
    let mut nodes = Vec::new();
    let harness = Harness::with_root(env, Config::default(), |cx| {
        let root = cx.root();
        for &(mode, active) in specs {
            let node = cx
                .mount(
                    Some(root),
                    At::End,
                    wall_spec(),
                    WallNode::new(mode, active),
                )
                .expect("wall node mounts");
            nodes.push(node);
        }
        Root
    });
    (harness, nodes)
}

fn activate(harness: &mut Harness, node: NodeId, active: bool) {
    harness.edit_body::<WallNode, _>(node, LaneBits::from_bits(1 << PAINT), |w| {
        w.active = active;
    });
}

fn node(harness: &Harness, id: NodeId) -> &WallNode {
    harness.body::<WallNode>(id).expect("wall node")
}

fn step_for(harness: &mut Harness, span: Duration) -> Step {
    let end = harness.now() + span;
    let mut sum = Step::default();
    while harness.now() < end {
        sum.add(harness.step());
    }
    sum
}

/// Align the scripted wall clock so that `anchor.utc_ns` maps the next
/// unpaced refresh's sample (`now + 2 * period`) to `base_sec * 1e9 + offset_ns`.
fn align_wall_at_next_sample(harness: &mut Harness, base_sec: i64, offset_ns: i64) {
    let lead_ns = i64::try_from((harness.period() * 2).as_nanos()).expect("lead fits i64");
    let target_wall_at_next_sample = base_sec * NS_PER_SEC + offset_ns;
    harness.set_wall(target_wall_at_next_sample - lead_ns);
}

/// MT-D4 §5.2 test 13 (boundaries 0.1 ms before and 0.1 ms after a refresh):
/// over 10 s of fake time, exactly 10 builds, each drawing `floor(wall_ns / 10^9)`.
#[test]
fn wall_second_node_builds_once_per_second_before_and_after_refresh() {
    for (label, offset_ns) in [
        (
            "0.1 ms before refresh (sample 0.1 ms past boundary)",
            100_000_i64,
        ),
        (
            "0.1 ms after refresh (sample 0.1 ms before boundary)",
            -100_000_i64,
        ),
    ] {
        // Exact 10 ms period (100 Hz) puts every integer-second boundary at the exact
        // same sub-refresh phase so the 0.1 ms alignment holds for all 10 seconds.
        let env = Env::PANEL.with_period(10 * MS);
        let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
        let clock = nodes[0];

        // Start cleanly at 100.5 s + offset_ns so the first active paint draws 100
        // and the next 10 boundaries land at 101..=110 with exact ±0.1 ms phase.
        align_wall_at_next_sample(&mut harness, 100, 500_000_000 + offset_ns);
        activate(&mut harness, clock, true);
        let init = harness.step();
        assert_eq!(init.builds, 1, "{label}: init build");
        assert_eq!(
            node(&harness, clock).walls.last(),
            Some(&Some(100 * NS_PER_SEC + 500_000_000 + offset_ns)),
            "{label}: exact sub-refresh alignment"
        );
        assert_eq!(node(&harness, clock).drawn.last(), Some(&100), "{label}");

        let drawn_before = node(&harness, clock).drawn.len();
        // Run exactly 10 s (1,000 refreshes at 10 ms): boundaries at +0.5s, +1.5s, ..., +9.5s.
        let run = harness.steps(1_000);
        assert_eq!(run.builds, 10, "{label}: 10 builds over 10 s: {run:?}");
        assert_eq!(run.frames, 10, "{label}: 10 presents over 10 s: {run:?}");
        let drawn = &node(&harness, clock).drawn[drawn_before..];
        let expected: Vec<i64> = (101..=110).collect();
        assert_eq!(drawn, expected, "{label}: exact seconds drawn");
        // Verify every Paint drew floor(wall_ns / 1e9) and landed >= boundary.
        let walls = &node(&harness, clock).walls[drawn_before..];
        for (&sec, &w) in drawn.iter().zip(walls) {
            let w = w.expect("wall_ns present");
            assert_eq!(w.div_euclid(NS_PER_SEC), sec, "{label}");
        }
    }
}

/// MT-D4 §5.2 test 13 & RD:1006 on the three paced displays (120 Hz adaptive
/// depth 2, 165.08 Hz fixed depth 1, 75 Hz fixed depth 1): builds == frames == 10
/// over 10 s, each drawing the exact floor second.
#[test]
fn wall_second_node_on_paced_displays() {
    let displays = [
        ("120 Hz adaptive depth 2", HZ_120, RefreshKind::Adaptive, 2),
        ("165 Hz fixed depth 1", HZ_165, RefreshKind::Fixed, 1),
        ("75 Hz fixed depth 1", HZ_75, RefreshKind::Fixed, 1),
    ];
    for (label, period, kind, depth) in displays {
        let env = Env::PANEL
            .with_period(period)
            .paced(kind, GPU, depth)
            .with_wall(1_700_000_000 * NS_PER_SEC + 500_000_000);
        let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
        let clock = nodes[0];
        activate(&mut harness, clock, true);
        harness.step();
        let start_sec = *node(&harness, clock).drawn.last().expect("start sec");
        let drawn_before = node(&harness, clock).drawn.len();
        let run = step_for(&mut harness, 10 * S);
        assert_eq!(
            run.builds, run.frames,
            "{label}: builds == frames at second boundaries: {run:?}"
        );
        assert_eq!(run.builds, 10, "{label}: 10 builds over 10 s: {run:?}");
        let drawn = &node(&harness, clock).drawn[drawn_before..];
        let expected: Vec<i64> = (start_sec + 1..=start_sec + 10).collect();
        assert_eq!(drawn, expected, "{label}: exact seconds");
    }
}

/// MT-D4 §5.2 test 13: a second boundary landing on a FULL resync frame
/// (`lose_content`) draws the new second in that FULL frame.
#[test]
fn wall_second_boundary_on_full_resync_draws_new_second() {
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_pixels();
    let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
    let clock = nodes[0];
    // Next sample is at 200.900 s -> boundary 201.000 s is 100 ms (10 refreshes) later.
    align_wall_at_next_sample(&mut harness, 200, 900_000_000);
    activate(&mut harness, clock, true);
    harness.step();
    assert_eq!(
        node(&harness, clock).walls.last(),
        Some(&Some(200 * NS_PER_SEC + 900_000_000))
    );
    assert_eq!(node(&harness, clock).drawn.last(), Some(&200));

    // Advance 9 refreshes (90 ms -> next refresh hits 201.000 s), then trigger content loss.
    let quiet = harness.steps(9);
    assert_eq!(quiet.builds, 0);
    harness.lose_content();
    // On the boundary refresh the FULL resync frame paints the new second (201).
    let run = harness.steps(4);
    assert!(run.frames >= 1, "FULL frame presented: {run:?}");
    assert_eq!(
        node(&harness, clock).drawn.last(),
        Some(&201),
        "new second drawn on the FULL resync frame"
    );
}

/// MT-D4 §5.2 test 13 + test 5: while occluded for 10 s, 0 builds and 0 anchor
/// reads; exposure (`Occluded { occluded: false }`) reads ONE anchor in all
/// (at dispatch) and draws the new second.
#[test]
fn occluded_wall_node_reads_one_anchor_on_exposure() {
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC);
    let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
    let clock = nodes[0];
    activate(&mut harness, clock, true);
    harness.step();
    let sec_before = *node(&harness, clock).drawn.last().expect("drawn");

    harness.send(WindowEvent::Occluded { occluded: true });
    harness.step();
    let reads_before = harness.wall_reads();
    let covered = harness.steps(1_000); // 10 s occluded
    assert_eq!(covered.builds, 0, "0 builds while occluded");
    assert_eq!(
        harness.wall_reads(),
        reads_before,
        "0 anchor reads while occluded"
    );

    harness.send(WindowEvent::Occluded { occluded: false });
    let exposed = harness.step();
    assert_eq!(exposed.builds, 1, "one exposure build: {exposed:?}");
    assert_eq!(
        harness.wall_reads(),
        reads_before + 1,
        "exposure reads exactly ONE anchor in all (at dispatch)"
    );
    let sec_after = *node(&harness, clock).drawn.last().expect("exposed sec");
    assert!(
        sec_after >= sec_before + 10,
        "exposure frame drew new second: before={sec_before} after={sec_after}"
    );

    // Sub-second cover (< WALL_REANCHOR = 1 s) with a silent +1 h jump:
    // exposure MUST still re-anchor at dispatch and draw the +1 h second.
    harness.send(WindowEvent::Occluded { occluded: true });
    harness.step();
    harness.steps(20); // 200 ms < 1 s WALL_REANCHOR
    harness.step_wall(3_600 * NS_PER_SEC);
    let reads_sub = harness.wall_reads();
    harness.send(WindowEvent::Occluded { occluded: false });
    let exposed_sub = harness.step();
    assert_eq!(exposed_sub.builds, 1);
    assert_eq!(
        harness.wall_reads(),
        reads_sub + 1,
        "exposure reads anchor at dispatch even when age < WALL_REANCHOR"
    );
    let sec_sub = *node(&harness, clock).drawn.last().expect("sub-sec exposed");
    assert!(
        sec_sub >= sec_after + 3_599,
        "exposure drew +1 h time: before={sec_after} after={sec_sub}"
    );
}

/// MT-D4 §5.2 test 13 + test 6: `MotionMode::Off`, `Calm`, Reduce Motion at
/// open and mid-run, and an ambient idle timeout never stop a wall-second node.
#[test]
fn wall_second_node_ignores_motion_modes_and_reduce_motion() {
    type Hook = fn(&mut Harness);
    let base_env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC + 500_000_000);
    let none: Hook = |_| {};
    let cases: [(&str, Env, Hook, Hook); 5] = [
        (
            "reduce motion at open",
            base_env.with_reduce_motion(true),
            none,
            none,
        ),
        ("reduce motion mid-run", base_env, none, |h| {
            h.system_preferences(true, false);
        }),
        ("motion off", base_env, none, |h| {
            h.core_mut().phases_mut().set_motion_mode(MotionMode::Off);
        }),
        ("motion calm", base_env, none, |h| {
            h.core_mut().phases_mut().set_motion_mode(MotionMode::Calm);
        }),
        (
            "ambient idle timeout",
            base_env,
            |h| {
                h.core_mut().phases_mut().set_ambient_idle_timeout(Some(MS));
            },
            none,
        ),
    ];
    for (name, env, setup, mid) in cases {
        let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
        let clock = nodes[0];
        setup(&mut harness);
        activate(&mut harness, clock, true);
        harness.step();
        let drawn_before = node(&harness, clock).drawn.len();
        let start_sec = *node(&harness, clock).drawn.last().expect("start sec");

        let first = harness.steps(500);
        mid(&mut harness);
        let second = harness.steps(500);
        assert_eq!(
            first.builds + second.builds,
            10,
            "{name}: 10 builds over 10 s"
        );
        let drawn = &node(&harness, clock).drawn[drawn_before..];
        let expected: Vec<i64> = (start_sec + 1..=start_sec + 10).collect();
        assert_eq!(drawn, expected, "{name}: exact seconds");
    }
}

/// MT-D4 §5.2 test 14 (D9's second ask): after a wall-second node asks for its
/// next second, `step_wall(-400 us)` (under A4's bar) + `reanchor_wall()`; the
/// fire frame samples 0.1 ms past the boundary under the old mapping (0.3 ms
/// before it under the new). It draws the old second (1 clean build, 0 extra
/// presents) and asks again; the next frame draws the new second (1 present).
#[test]
fn d9_second_ask_after_sub_bar_step_makes_one_clean_build_and_no_extra_present() {
    let env = Env::PANEL.with_period(10 * MS);
    let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_SEC), false)]);
    let clock = nodes[0];

    // Align next sample to 500.500_100 s so the 501.000 s boundary sits 0.1 ms
    // BEFORE a refresh (50 refreshes later, sample = 501.000_100 s under old mapping).
    align_wall_at_next_sample(&mut harness, 500, 500_100_000);
    activate(&mut harness, clock, true);
    harness.step();
    assert_eq!(
        node(&harness, clock).walls.last(),
        Some(&Some(500 * NS_PER_SEC + 500_100_000))
    );
    assert_eq!(node(&harness, clock).drawn.last(), Some(&500));

    // Sub-bar step (-400 us) + reanchor_wall(): replaces anchor, marks nothing (0 builds).
    harness.step_wall(-400_000);
    harness.core_mut().phases_mut().reanchor_wall();
    assert!(
        !harness.core().phases().wants_frame(),
        "sub-bar step marks nothing"
    );

    // Advance 49 refreshes (to 500.990_100 s old / 500.989_700 s new): 0 builds.
    let before = harness.steps(49);
    assert_eq!(before.builds, 0);

    // Refresh 50: fires the old wake! Sample is 501.000_100 s old -> 500.999_700 s new
    // (0.3 ms before boundary). Node draws 500 again (clean build, 0 presents) and asks again!
    let fire = harness.step();
    assert_eq!(fire.builds, 1, "fire frame built: {fire:?}");
    assert_eq!(fire.clean, 1, "same second drawn -> clean build: {fire:?}");
    assert_eq!(fire.frames, 0, "0 extra presents on clean build: {fire:?}");
    assert_eq!(node(&harness, clock).drawn.last(), Some(&500));

    // Refresh 51 (+10 ms): new ask fires at 501.009_700 s -> draws 501 and presents once!
    let next = harness.step();
    assert_eq!(next.builds, 1, "second ask fired next frame: {next:?}");
    assert_eq!(next.clean, 0, "new second changed records: {next:?}");
    assert_eq!(
        next.frames, 1,
        "presented once for the new second: {next:?}"
    );
    assert_eq!(node(&harness, clock).drawn.last(), Some(&501));
}

/// MT-D4 §5.2 test 16: 0 anchor reads over 10 s of every-frame wakes with no
/// `WALL` node; mounting a `WALL` node reads on the mount frame (its first
/// Paint has `wall_ns`), then at most once a second while frames are built,
/// plus once per `reanchor_wall`, and 0 again after unmount.
#[test]
fn anchor_reads_follow_wall_readers_and_reanchor_cadence() {
    let env = Env::PANEL.with_period(10 * MS);
    let mut harness = Harness::new(env, Root);
    assert_eq!(harness.wall_reads(), 0);
    // Mount an active every-frame WAKES-only node (no WALL flag) and run 10 s (1,000 frames).
    let plain_every = harness.edit(|lease| {
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                waking_spec(),
                PlainWaker::every_frame(),
            )
            .expect("mounts")
    });
    let no_wall_run = harness.steps(1_000);
    assert_eq!(no_wall_run.builds, 1_000);
    assert_eq!(
        harness.wall_reads(),
        0,
        "0 anchor reads over 10 s with no WALL node"
    );

    // Mount a WALL node: reads on the mount frame, and its first Paint sees Some(wall_ns).
    let wall_node = harness.edit(|lease| {
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                wall_spec(),
                WallNode::new(WallMode::EveryFrame, true),
            )
            .expect("wall mounts")
    });
    harness.step();
    assert_eq!(harness.wall_reads(), 1, "1 read on mount frame");
    assert!(
        node(&harness, wall_node).walls[0].is_some(),
        "first Paint already has wall_ns"
    );

    // Over 10 s of every-frame builds (1,000 frames), at most 1 read per second (<= 11).
    let before_10s = harness.wall_reads();
    let run_10s = harness.steps(1_000);
    assert_eq!(run_10s.builds, 1_000);
    let reads_10s = harness.wall_reads() - before_10s;
    assert!(
        (9..=11).contains(&reads_10s),
        "expected ~10 anchor reads over 10 s (1/s cadence), got {reads_10s}"
    );

    // Each explicit reanchor_wall adds +1 read.
    let before_re = harness.wall_reads();
    harness.core_mut().phases_mut().reanchor_wall();
    harness.core_mut().phases_mut().reanchor_wall();
    assert_eq!(harness.wall_reads(), before_re + 2);

    // Unmount the WALL node (plain every-frame waker still running): 0 further reads over 10 s.
    harness.edit(|lease| lease.unmount(wall_node).expect("unmounts"));
    harness.step();
    assert_eq!(harness.core().phases().wall_readers(), 0);
    assert_eq!(harness.core().phases().wall_anchor(), None);
    let after_unmount = harness.wall_reads();
    let post = harness.steps(1_000);
    assert_eq!(post.builds, 1_000);
    assert_eq!(
        harness.wall_reads(),
        after_unmount,
        "0 reads after last WALL node unmounts"
    );
    let _ = plain_every;
}

/// MT-D4 §5.2 test 17 (H1): in an idle window with only a minute node:
/// - `step_wall(-1 h)` + `reanchor_wall()` -> 1 build drawing new time (also via `set_wall`);
/// - no step -> 0 builds;
/// - no `WALL` reader -> 0 builds, 0 reads;
/// - occluded -> 0 builds until exposure, which draws the new time;
/// - `zone_changed()` -> 1 build and cache keyed on `zone_epoch()` rebuilds once.
#[test]
fn reanchor_wall_at_call_and_zone_changed() {
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC);
    let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_MIN), false)]);
    let clock = nodes[0];
    activate(&mut harness, clock, true);
    harness.step();
    let min0 = *node(&harness, clock).drawn.last().expect("min0");

    // 1. No step: reanchor_wall() reads 1 pair, causes 0 builds.
    let reads = harness.wall_reads();
    harness.core_mut().phases_mut().reanchor_wall();
    assert_eq!(harness.wall_reads(), reads + 1);
    assert_eq!(harness.steps(16).builds, 0, "no step -> 0 builds");

    // 2. step_wall(-1 h) + reanchor_wall() on idle window -> 1 build drawing -60 min.
    harness.step_wall(-3_600 * NS_PER_SEC);
    harness.core_mut().phases_mut().reanchor_wall();
    let jumped = harness.steps(16);
    assert_eq!(jumped.builds, 1, "jump -> exactly 1 build: {jumped:?}");
    assert_eq!(
        node(&harness, clock).drawn.last(),
        Some(&(min0 - 60)),
        "drew new -1 h minute"
    );

    // 3. set_wall(+2 h) as a host fact -> wakes and builds 1 frame via wake_once.
    let target_utc = (min0 + 60) * NS_PER_MIN + 15 * NS_PER_SEC;
    harness.set_wall(target_utc);
    let woke = harness.wake_once(harness.now() + 10 * S);
    assert!(woke.is_some(), "set_wall woke idle loop");
    let after_set = harness.steps(16);
    assert!(after_set.builds <= 1);
    assert_eq!(node(&harness, clock).drawn.last(), Some(&(min0 + 60)));

    // 4. Occluded: step_wall(-1 h) + reanchor_wall() -> 0 builds until exposure.
    harness.send(WindowEvent::Occluded { occluded: true });
    harness.step();
    harness.step_wall(-3_600 * NS_PER_SEC);
    harness.core_mut().phases_mut().reanchor_wall();
    assert_eq!(harness.steps(50).builds, 0, "occluded -> 0 builds");
    harness.send(WindowEvent::Occluded { occluded: false });
    let exposed = harness.step();
    assert_eq!(exposed.builds, 1, "exposure builds once");
    assert_eq!(node(&harness, clock).drawn.last(), Some(&min0));

    // 5. zone_changed(): 1 build and epoch cache rebuilds once.
    let rebuilds_before = node(&harness, clock).epoch_rebuilds;
    harness.core_mut().phases_mut().zone_changed();
    let zoned = harness.steps(16);
    assert_eq!(zoned.builds, 1, "zone_changed -> 1 build: {zoned:?}");
    assert_eq!(
        node(&harness, clock).epoch_rebuilds,
        rebuilds_before + 1,
        "epoch-cached node rebuilt once"
    );

    // 6. No WALL reader: reanchor_wall() -> 0 builds, 0 reads.
    harness.edit(|lease| lease.unmount(clock).expect("unmounts"));
    harness.step();
    let reads_none = harness.wall_reads();
    harness.core_mut().phases_mut().reanchor_wall();
    assert_eq!(
        harness.wall_reads(),
        reads_none,
        "0 reads with no WALL reader"
    );
    assert_eq!(harness.steps(16).builds, 0, "0 builds with no WALL reader");
}

/// MT-D4 §5.2 test 18: silent `step_wall(+30 s)` and `step_wall(-1 h)` with NO
/// `reanchor_wall()` call: every `WALL` node repaints once on the first frame
/// built >= `WALL_REANCHOR` after the last anchor (seconds node within 1 s,
/// idle minute node within 60 s; A6).
#[test]
fn silent_step_repaints_within_reanchor_or_next_wake() {
    // Part A: seconds node + passive WALL node; silent +30 s repaints BOTH on
    // the first frame built >= WALL_REANCHOR (1 s) after the last anchor.
    // Start 20 ms before a whole second so anchor.at sits before the boundary and
    // the very next second wake is >= 1.00 s after anchor.at.
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC - 20_000_000);
    let (mut harness, nodes) = with_wall_nodes(
        env,
        &[
            (WallMode::Unit(NS_PER_SEC), false),
            (WallMode::Passive, false),
        ],
    );
    let (sec_node, passive) = (nodes[0], nodes[1]);
    activate(&mut harness, sec_node, true);
    harness.step();
    let sec0 = *node(&harness, sec_node).drawn.last().expect("sec0");
    let passive_before = node(&harness, passive).drawn.len();
    let last_anchor_at = harness.core().phases().wall_anchor().expect("anchor").at;

    harness.step_wall(30 * NS_PER_SEC);
    // Run up to 1.05 s (105 refreshes): at the 1 s wake (sample - last_anchor_at >= 1 s),
    // wall_at_boundary refreshes, detects the +30 s jump, and marks BOTH WALL nodes!
    let run = harness.steps(105);
    assert_eq!(run.builds, 1, "one build at the 1 s wake: {run:?}");
    let fire_sample = *node(&harness, sec_node)
        .samples
        .last()
        .expect("fire sample");
    assert!(
        fire_sample - last_anchor_at >= S,
        "frame was >= WALL_REANCHOR after last anchor"
    );
    assert_eq!(
        node(&harness, sec_node).drawn.last(),
        Some(&(sec0 + 31)),
        "seconds node shows +30 s within 1 s"
    );
    assert_eq!(
        node(&harness, passive).drawn.len(),
        passive_before + 1,
        "passive WALL node also repainted once on A4 jump"
    );

    // Part B: idle window with ONLY a minute node; silent -1 h shows within 60 s (A6).
    let (mut idle_h, idle_nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_MIN), false)]);
    let min_node = idle_nodes[0];
    activate(&mut idle_h, min_node, true);
    idle_h.step();
    let min0 = *node(&idle_h, min_node).drawn.last().expect("min0");

    idle_h.step_wall(-3_600 * NS_PER_SEC);
    // Advance via wake_once up to 61 s (fast: no 6,000-step loop needed!).
    let wakes = idle_h.run_until(idle_h.now() + 61 * S);
    assert!(wakes >= 1, "minute wake fired within 60 s");
    let min_after = *node(&idle_h, min_node).drawn.last().expect("min after");
    assert_eq!(
        min_after,
        min0 - 59,
        "idle minute node picked up silent -1 h step at its 60 s wake"
    );
}

/// MT-D4 §5.2 test 19 (M4): `slew_wall(400)` for 120 s on BOTH named rows
/// (an every-second node; only a minute node in an idle window) produces
/// 0 jump repaints and every Paint's drawn unit equals `floor(wall_ns / unit)`.
/// Also verifies `-400` ppm and catches an absolute-only `WALL_JUMP` broken copy.
#[test]
fn slew_wall_400_ppm_causes_zero_jump_repaints() {
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC + 500_000_000);

    // Row 1: every-second node + passive WALL watcher under +400 ppm for 120 s.
    {
        let (mut harness, nodes) = with_wall_nodes(
            env,
            &[
                (WallMode::Unit(NS_PER_SEC), false),
                (WallMode::Passive, false),
            ],
        );
        let (sec_node, watcher) = (nodes[0], nodes[1]);
        activate(&mut harness, sec_node, true);
        harness.step();
        let watcher_paints_before = node(&harness, watcher).drawn.len();
        let sec_start_idx = node(&harness, sec_node).drawn.len();

        harness.slew_wall(400);
        let wakes = harness.run_until(harness.now() + 120 * S);
        assert!(wakes >= 119, "seconds node woke ~120 times: {wakes}");
        assert_eq!(
            node(&harness, watcher).drawn.len(),
            watcher_paints_before,
            "0 jump repaints over 120 s of +400 ppm slew (seconds row)"
        );
        let sec_body = node(&harness, sec_node);
        for (&drawn, &w) in sec_body.drawn[sec_start_idx..]
            .iter()
            .zip(&sec_body.walls[sec_start_idx..])
        {
            assert_eq!(drawn, w.expect("wall_ns").div_euclid(NS_PER_SEC));
        }
    }

    // Row 2: idle minute node + passive WALL watcher under +400 ppm (and -400 ppm) for 120 s.
    // Over 60 s, 400 ppm accumulates 24 ms drift: exceeds flat 1 ms WALL_JUMP, stays under
    // A4's rate-aware bar (1 ms + 60 s / 2000 = 31 ms).
    for ppm in [400_i32, -400_i32] {
        let (mut harness, nodes) = with_wall_nodes(
            env,
            &[
                (WallMode::Unit(NS_PER_MIN), false),
                (WallMode::Passive, false),
            ],
        );
        let (min_node, watcher) = (nodes[0], nodes[1]);
        activate(&mut harness, min_node, true);
        harness.step();
        let watcher_paints_before = node(&harness, watcher).drawn.len();
        let min_start_idx = node(&harness, min_node).drawn.len();

        harness.slew_wall(ppm);
        let wakes = harness.run_until(harness.now() + 121 * S);
        assert!(
            wakes >= 2,
            "ppm={ppm}: minute node woke over 120 s: {wakes}"
        );
        assert_eq!(
            node(&harness, watcher).drawn.len(),
            watcher_paints_before,
            "ppm={ppm}: 0 jump repaints over 120 s of slew (minute row)"
        );
        let min_body = node(&harness, min_node);
        assert!(
            min_body.drawn.len() - min_start_idx >= 2,
            "ppm={ppm}: painted at least 2 minute boundaries"
        );
        for (&drawn, &w) in min_body.drawn[min_start_idx..]
            .iter()
            .zip(&min_body.walls[min_start_idx..])
        {
            assert_eq!(drawn, w.expect("wall_ns").div_euclid(NS_PER_MIN));
        }

        // Also check an explicit reanchor_wall() after 50 s of slew (20 ms drift < 26 ms bar):
        // must cause 0 builds.
        harness.advance_clock(50 * S);
        harness.core_mut().phases_mut().reanchor_wall();
        assert!(
            !harness.core().phases().wants_frame(),
            "ppm={ppm}: reanchor_wall after 50 s slew must not trigger a jump"
        );
    }
}

/// MT-D4 §5.2 test 20 (sleep rows, harness-only in MT-7b):
/// - macOS/Linux sleep: `step_wall(+1 h)` with manual clock unchanged + `reanchor_wall()`
///   -> 1 build drawing the new +1 h time;
/// - Windows sleep: manual clock +1 h (`advance_clock`) -> every pending wake fires once
///   on the first frame.
#[test]
fn sleep_rows_macos_and_windows_models() {
    let env = Env::PANEL
        .with_period(10 * MS)
        .with_wall(1_700_000_000 * NS_PER_SEC);

    // macOS/Linux model: frame clock stopped during sleep, wall clock jumped +1 h.
    {
        let (mut harness, nodes) = with_wall_nodes(env, &[(WallMode::Unit(NS_PER_MIN), false)]);
        let clock = nodes[0];
        activate(&mut harness, clock, true);
        harness.step();
        let min0 = *node(&harness, clock).drawn.last().expect("min0");

        let now_before = harness.now();
        harness.step_wall(3_600 * NS_PER_SEC);
        assert_eq!(harness.now(), now_before, "manual clock unchanged");
        harness.core_mut().phases_mut().reanchor_wall();
        let after = harness.steps(16);
        assert_eq!(after.builds, 1, "one build after wake reanchor: {after:?}");
        assert_eq!(node(&harness, clock).drawn.last(), Some(&(min0 + 60)));
    }

    // Windows model: monotonic clock jumped +1 h across sleep; all pending wakes fire once
    // on the first frame.
    {
        let mut harness = Harness::new(env, Root);
        let wake_nodes = harness.edit(|lease| {
            let root = lease.root();
            [S, 10 * S, 60 * S]
                .into_iter()
                .map(|after| {
                    lease
                        .mount(
                            Some(root),
                            At::End,
                            waking_spec(),
                            PlainWaker::once_after(after),
                        )
                        .expect("mounts")
                })
                .collect::<Vec<_>>()
        });
        harness.step();
        for &n in &wake_nodes {
            assert_eq!(harness.body::<PlainWaker>(n).unwrap().paints, 1);
        }
        let now_before = harness.now();
        harness.advance_clock(Duration::from_hours(1));
        assert!(harness.now() >= now_before + Duration::from_hours(1));
        let first = harness.step();
        assert_eq!(
            first.builds, 1,
            "first frame after +1 h clock jump: {first:?}"
        );
        for &n in &wake_nodes {
            assert_eq!(
                harness.body::<PlainWaker>(n).unwrap().paints,
                2,
                "every pending wake fired once on the first frame"
            );
        }
        assert_eq!(harness.steps(16).builds, 0, "settled with no second fire");
    }
}

/// Exercise `Harness::{every_frame_wakers, lose_content, lose_device}` (MT-D4 §2.1).
#[test]
fn harness_every_frame_wakers_lose_content_and_lose_device() {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_pixels();
    let mut harness = Harness::new(env, Root);
    assert!(harness.every_frame_wakers().is_empty());

    let w = harness.edit(|lease| {
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                waking_spec(),
                PlainWaker::every_frame(),
            )
            .expect("mounts")
    });
    harness.step();
    assert_eq!(harness.every_frame_wakers(), [w]);

    // lose_content triggers a FULL resync without breaking wake scheduling.
    let before = harness.presents();
    harness.lose_content();
    harness.steps(4);
    assert!(harness.presents() > before);

    // lose_device suppresses wake-only frames.
    harness.lose_device();
    let lost = harness.steps(20);
    assert_eq!((lost.builds, lost.frames), (0, 0));
}
