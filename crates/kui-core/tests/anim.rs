//! Integration & zero-allocation proofs for `S-anim` (`kui_core::anim` +
//! `Phases::frame_sampled`, `PropsCx::sample_time`, `MotionMode` + `set_motion_cap`,
//! `set_occluded`, perceptual-step looping, opt-in idle timeout, intrusive
//! per-node indexing, and unmount cleanup).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui_core::anim::{
    Activity, Curve, DEFAULT_AMBIENT_IDLE_TIMEOUT, LoopSpec, LoopWave, MotionMode,
    PerceptualQuantum, Spring, SpringConfig, Track,
};
use kui_core::cells::Local;
use kui_core::input::{BlurCause, Input, Pending, Point, Stamp};
use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, DemandClass, MEASURE, MeasureCx, PAINT, PLACE,
    PROPS, Phases, PlaceCx, PropsCx, Rd, StateId, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, PresentTime, RowIndex, RowKind, RowLocal};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 512,
    edits: 2048,
    ids: 2048,
};

const REST_OPACITY: f32 = 0.25;

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

fn ambient_opacity(phases: &Phases, node: NodeId) -> f32 {
    phases
        .body::<AnimRowBody>(node)
        .unwrap()
        .last_ambient_opacity
}

fn lane_counts(phases: &Phases, before: kui_core::visits::Visits) -> [u64; 5] {
    let v = phases.visits().since(before);
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

struct AnimRowBody {
    last_sample_time: Option<Instant>,
    last_opacity: f32,
    last_ambient_opacity: f32,
    last_tx: f32,
    last_vel: f32,
    last_ambient_active: bool,
    last_phase: Option<f32>,
    props_runs: Arc<AtomicUsize>,
}

impl AnimRowBody {
    fn new(props_runs: Arc<AtomicUsize>) -> Self {
        Self {
            last_sample_time: None,
            last_opacity: 0.0,
            last_ambient_opacity: 0.0,
            last_tx: 0.0,
            last_vel: 0.0,
            last_ambient_active: false,
            last_phase: None,
            props_runs,
        }
    }
}

impl Body for AnimRowBody {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.props_runs.fetch_add(1, Ordering::Relaxed);
        self.last_sample_time = cx.sample_time();
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());

        if let Some(op) = cx.anim_value(0) {
            self.last_opacity = op;
            if let Some(row0) = cx.row(0) {
                let mut row = RowLocal::new(parent, RowKind::Affine);
                row.opacity = op;
                cx.delta().write_row(row0, row);
            }
        }
        if let Some(tx) = cx.anim_value(1) {
            self.last_tx = tx;
            self.last_vel = cx.anim_velocity(1).unwrap_or(0.0);
            if let Some(row1) = cx.row(1) {
                let row = RowLocal::new(parent, RowKind::Affine).with_translation(tx, 0.0);
                cx.delta().write_row(row1, row);
            }
        }
        if let Some(val) = cx.loop_value(2) {
            self.last_ambient_active = true;
            self.last_ambient_opacity = val;
            self.last_phase = cx.ambient_phase(2, Duration::from_secs(2));
            if let Some(row0) = cx.row(0) {
                let mut row = RowLocal::new(parent, RowKind::Affine);
                row.opacity = val;
                cx.delta().write_row(row0, row);
            }
        } else if let Some(elapsed) = cx.ambient_elapsed(2) {
            self.last_ambient_active = true;
            let phase = cx
                .ambient_phase(2, Duration::from_secs(1))
                .unwrap_or_else(|| (elapsed.as_secs_f32()).fract());
            self.last_phase = Some(phase);
            let val = (phase * std::f32::consts::TAU).sin() * 0.5 + 0.5;
            self.last_ambient_opacity = val;
            if let Some(row0) = cx.row(0) {
                let mut row = RowLocal::new(parent, RowKind::Affine);
                row.opacity = val;
                cx.delta().write_row(row0, row);
            }
        } else if self.last_ambient_active || cx.motion_mode() != MotionMode::Full {
            self.last_ambient_active = false;
            self.last_ambient_opacity = REST_OPACITY;
            if let Some(row0) = cx.row(0) {
                let mut row = RowLocal::new(parent, RowKind::Affine);
                row.opacity = REST_OPACITY;
                cx.delta().write_row(row0, row);
            }
        }
    }
}

fn anim_spec(kind: u16) -> MountSpec {
    MountSpec {
        rows: 2,
        ..MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn track_and_spring_closed_form_retarget_and_settle_to_zero_idle_frames() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 2.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);

    phases.frame(true, &mut delta);
    assert_eq!(
        phases.body::<AnimRowBody>(node).unwrap().last_sample_time,
        None
    );

    let t0 = Instant::now();
    {
        let mut lease = phases.lease();
        assert!(lease.register_track(
            node,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, Duration::from_millis(200), Curve::EaseOut),
        ));
        assert!(lease.register_spring(
            node,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 100.0, t0, SpringConfig::SNAPPY),
        ));
    }
    assert!(phases.wants_frame_at(t0));
    assert_eq!(phases.pending_class_at(t0), DemandClass::Essential);

    delta.reset();
    let before = phases.visits();
    let frame = phases.frame_sampled(false, t0, &mut delta);
    assert!(frame.shown);
    assert_eq!(frame.deferred, 0);
    assert_eq!(lane_counts(&phases, before), [0, 0, 0, 0, 1]);
    let b0 = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(b0.last_sample_time, Some(t0));
    assert_eq!(b0.last_opacity, 0.0);
    assert_eq!(b0.last_tx, 0.0);

    // Mid-flight sample at t0 + 80ms, then retarget BOTH without discontinuity.
    let t_mid = t0 + Duration::from_millis(80);
    delta.reset();
    phases.frame_sampled(false, t_mid, &mut delta);
    let (op_mid, pos_mid, vel_mid) = {
        let b = phases.body::<AnimRowBody>(node).unwrap();
        (b.last_opacity, b.last_tx, b.last_vel)
    };
    assert!(op_mid > 0.2 && op_mid < 0.95, "op_mid={op_mid}");
    assert!(pos_mid > 10.0 && pos_mid < 100.0, "pos_mid={pos_mid}");
    assert!(vel_mid > 0.0, "vel_mid={vel_mid}");

    {
        let mut lease = phases.lease();
        lease.retarget_track(
            node,
            0,
            Activity::Decorative,
            0.0,
            0.2,
            Duration::from_millis(120),
            Curve::EaseInOut,
        );
        lease.retarget_spring(
            node,
            1,
            Activity::Essential,
            0.0,
            20.0,
            SpringConfig::SNAPPY,
        );
    }

    // The next frame stamps both one period back, at `t_mid`, seeded by the
    // values drawn there (C0, C1), and shows that period of the new motions.
    let t_retarget = t_mid + LEAD;
    delta.reset();
    phases.frame_sampled(false, t_retarget, &mut delta);
    let b_retarget = phases.body::<AnimRowBody>(node).unwrap();
    let track = Track::new(
        op_mid,
        0.2,
        t_mid,
        Duration::from_millis(120),
        Curve::EaseInOut,
    );
    let (tx, vel) =
        Spring::new(pos_mid, vel_mid, 20.0, t_mid, SpringConfig::SNAPPY).sample(t_retarget, 2.0);
    assert!((b_retarget.last_opacity - track.sample(t_retarget)).abs() < 1e-5);
    assert!((b_retarget.last_tx - tx).abs() < 1e-3);
    assert!((b_retarget.last_vel - vel).abs() < 1e-2);

    // Step forward on 16ms grid from its start: verify the 120ms track
    // retires on the EXACT 8th step (128ms).
    let mut t = t_mid;
    let mut track_retired_step = None;
    for step in 1..=120_u32 {
        t += Duration::from_millis(16);
        if !phases.wants_frame_at(t) {
            break;
        }
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
        if track_retired_step.is_none() && phases.active_animations() == 1 {
            track_retired_step = Some(step);
        }
    }
    assert_eq!(
        track_retired_step,
        Some(8),
        "120 ms track on 16 ms grid must retire on exact 8th step (128 ms)"
    );

    let b_end = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(
        (b_end.last_opacity, b_end.last_tx, b_end.last_vel),
        (0.2, 20.0, 0.0)
    );
    assert_idle_at(&mut phases, &mut delta, t + Duration::from_millis(16));
}

fn assert_idle_at(phases: &mut Phases, delta: &mut FrameDelta, t: Instant) {
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame_at(t));
    assert_eq!(phases.pending_class_at(t), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t), None);
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame_sampled(false, t + Duration::from_millis(16), delta);
    assert!(!frame.shown);
    assert_eq!(lane_counts(phases, before), [0, 0, 0, 0, 0]);
}

#[test]
fn incremental_equals_fresh_delayed_start_and_midflight_cancel() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 2.0);
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap()
    };
    let mut inc = FrameDelta::with_capacity(CAP);
    let mut fresh = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut inc);

    // Delayed-start track starting at t0 + 100ms, lasting 120ms.
    let t_start = t0 + Duration::from_millis(100);
    phases.lease().register_track(
        node,
        0,
        Activity::Decorative,
        Track::new(
            0.1,
            0.9,
            t_start,
            Duration::from_millis(120),
            Curve::EaseOut,
        ),
    );
    // N4: Before start, delayed track does not wake Props and reports `t_start` as deadline.
    let t_early = t0 + Duration::from_millis(50);
    assert_eq!(phases.next_anim_deadline(t_early), Some(t_start));
    assert!(!phases.wants_frame_at(t_early));
    inc.reset();
    let f_early = phases.frame_sampled(false, t_early, &mut inc);
    assert!(!f_early.shown);
    // At exact `t_start`, it wakes and writes exact `from = 0.1`.
    assert!(phases.wants_frame_at(t_start));
    inc.reset();
    phases.frame_sampled(false, t_start, &mut inc);
    assert_eq!(phases.body::<AnimRowBody>(node).unwrap().last_opacity, 0.1);

    // Mid-flight at t_start + 60ms: incremental row write MUST match `full = true` byte-for-byte!
    let t_mid = t_start + Duration::from_millis(60);
    inc.reset();
    phases.frame_sampled(false, t_mid, &mut inc);
    let inc_rows: Vec<_> = inc.rows().to_vec();
    assert_eq!(inc_rows.len(), 1);

    fresh.reset();
    phases.frame_sampled(true, t_mid, &mut fresh);
    let fresh_rows: Vec<_> = fresh
        .rows()
        .iter()
        .copied()
        .filter(|w| w.id == inc_rows[0].id)
        .collect();
    assert_eq!(inc_rows, fresh_rows, "incremental animated row == FULL row");

    // Cancel mid-flight: drops immediately and stops all wakes.
    assert!(phases.lease().cancel_animation(node, 0));
    assert!(!phases.lease().cancel_animation(node, 0));
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame_at(t_mid + Duration::from_millis(16)));
    assert_eq!(
        phases.next_anim_deadline(t_mid + Duration::from_millis(16)),
        None
    );
}

#[test]
fn motion_mode_full_calm_off_and_os_motion_cap_precedence() {
    kui_core::state! {
        struct ModeLog {
            n: Local<u32>,
        }
    }
    fn set_via_action(cx: &mut ActionCx<'_>, _st: StateId<ModeLog>, mode: MotionMode, (): ()) {
        cx.set_motion_mode(mode);
    }

    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (node, st) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let n = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap();
        let st = lease.insert_state(|cx| ModeLog { n: cx.local(0) });
        (n, st)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    assert_eq!(phases.motion_mode(), MotionMode::Full);
    assert_eq!(phases.motion_cap(), MotionMode::Full);
    assert_eq!(phases.app_motion_mode(), MotionMode::Full);

    phases.lease().register_ambient(node, 2, t0);
    assert_eq!(phases.pending_class_at(t0), DemandClass::Ambient);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );

    // Calm mode suppresses Ambient (writes rest state ONCE, then 0 frames),
    // while Decorative one-shots still play.
    phases.set_motion_mode(MotionMode::Calm);
    assert!(phases.wants_frame_at(t0 + Duration::from_millis(40)));
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(40), &mut delta);
    let b_calm = phases.body::<AnimRowBody>(node).unwrap();
    assert!(!b_calm.last_ambient_active);
    assert_eq!(b_calm.last_ambient_opacity, REST_OPACITY);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(80)));
    assert_eq!(
        phases.pending_class_at(t0 + Duration::from_millis(80)),
        DemandClass::None
    );
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(80)),
        None
    );

    // Decorative Track plays under Calm.
    let t1 = t0 + Duration::from_millis(100);
    phases.lease().register_track(
        node,
        0,
        Activity::Decorative,
        Track::new(0.0, 1.0, t1, Duration::from_millis(200), Curve::Linear),
    );
    assert_eq!(phases.pending_class_at(t1), DemandClass::Decorative);
    delta.reset();
    phases.frame_sampled(false, t1 + Duration::from_millis(50), &mut delta);
    assert!((phases.body::<AnimRowBody>(node).unwrap().last_opacity - 0.25).abs() < 1e-4);

    // F-350 A-R4: OS cap `Off` overrides app `Full` via Phases, Lease, and ActionCx!
    phases.set_motion_cap(MotionMode::Off);
    assert_eq!(phases.motion_mode(), MotionMode::Off);
    assert_eq!(phases.motion_cap(), MotionMode::Off);

    let act_full = Action::new(st, MotionMode::Full, set_via_action);
    phases.lease().set_motion_mode(MotionMode::Full);
    assert_eq!(
        phases.motion_mode(),
        MotionMode::Off,
        "Lease cannot override OS cap"
    );
    phases.lease().fire(&act_full, ());
    assert_eq!(
        phases.motion_mode(),
        MotionMode::Off,
        "ActionCx cannot override OS cap"
    );
    assert_eq!(phases.app_motion_mode(), MotionMode::Full);

    // Snaps the live track immediately on ONE Props pass, then drops it.
    delta.reset();
    phases.frame_sampled(false, t1 + Duration::from_millis(60), &mut delta);
    assert_eq!(phases.body::<AnimRowBody>(node).unwrap().last_opacity, 1.0);
    assert!(!phases.wants_frame_at(t1 + Duration::from_millis(76)));

    // Registering new Track + Spring while OS cap is Off snaps immediately!
    let t2 = t1 + Duration::from_millis(100);
    assert_off_snaps_new_oneshots(&mut phases, &mut delta, node, t2);

    // Clearing OS cap back to Full restores app_mode (Full) and resumes ambient!
    phases.set_motion_cap(MotionMode::Full);
    assert_eq!(phases.motion_mode(), MotionMode::Full);
    let t3 = t2 + Duration::from_millis(32);
    assert!(phases.wants_frame_at(t3));
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );
}

#[test]
fn occluded_stops_all_looping_work_completely_and_resumes_cleanly() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 2.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    let spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.2, to: 1.0 },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    assert!(phases.lease().register_loop(node, 2, t0, spec));
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    let due = phases
        .next_anim_deadline(t0)
        .expect("visible loop must report next quantization-boundary deadline");
    assert!(due > t0);
    assert!(
        !phases.wants_frame_at(t0),
        "N4: wants_frame_at must be false between perceptual steps"
    );
    assert!(
        phases.wants_frame_at(due),
        "N4: wants_frame_at must become true once due arrives"
    );

    // Owner 10:01 EST hard rule: occluded => ZERO frames, ZERO wakes, ZERO Props runs!
    phases.set_occluded(true);
    assert!(phases.is_occluded());
    let t_occ = t0 + Duration::from_millis(50);
    assert!(!phases.wants_frame());
    assert!(!phases.wants_frame_at(t_occ));
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.pending_class_at(t_occ), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_occ), None);

    let runs_before_occ = runs.load(Ordering::Relaxed);
    delta.reset();
    let f_occ = phases.frame_sampled(false, t_occ, &mut delta);
    assert!(!f_occ.shown);
    assert!(delta.is_empty());
    assert_eq!(runs.load(Ordering::Relaxed), runs_before_occ);

    // Un-occlude 5 seconds later: resumes cleanly on frame 1 at t0 + 5.25s (zero catch-up).
    let t_resume = t0 + Duration::from_millis(5_250);
    phases.set_occluded(false);
    assert!(!phases.is_occluded());
    assert!(phases.wants_frame_at(t_resume));
    assert_eq!(phases.pending_class_at(t_resume), DemandClass::Ambient);
    assert_eq!(phases.next_anim_deadline(t_resume), Some(t_resume));

    delta.reset();
    let f_res = phases.frame_sampled(false, t_resume, &mut delta);
    assert!(f_res.shown);
    assert_eq!(runs.load(Ordering::Relaxed), runs_before_occ + 1);
    let body = phases.body::<AnimRowBody>(node).unwrap();
    assert!(body.last_ambient_active);
    let expected = spec.sample(Duration::from_millis(5_250));
    assert!(
        (body.last_ambient_opacity - expected).abs() < 1e-5,
        "resumed at exact closed-form value: got {}, expected {expected}",
        body.last_ambient_opacity
    );
}

#[test]
fn perceptual_step_loop_pacing_fast_native_refresh_and_other_frame_sampling() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs_slow = Arc::new(AtomicUsize::new(0));
    let runs_fast = Arc::new(AtomicUsize::new(0));
    let (node_slow, node_fast) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let a = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs_slow)),
            )
            .unwrap();
        let b = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(2),
                AnimRowBody::new(Arc::clone(&runs_fast)),
            )
            .unwrap();
        (a, b)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs_slow.store(0, Ordering::Relaxed);
    runs_fast.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    // 1. Slow ±5% opacity cosine over 2 s: wakes ONLY when quantized opacity changes (>= 1/255)!
    let slow_spec = LoopSpec::new(
        LoopWave::Cosine {
            from: 0.50,
            to: 0.60,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    );
    phases.lease().register_loop(node_slow, 2, t0, slow_spec);

    // Step across 120 slots (1 s at 120 Hz): must wake strictly fewer than 40 times (not 120!),
    // and every wake must differ by >= 1/255 from the previous drawn value.
    let slot_120hz = Duration::from_nanos(8_333_333);
    let mut last_drawn: Option<f32> = None;
    let mut wakes = 0u32;
    for k in 0..120_u32 {
        let t = t0 + slot_120hz * k;
        delta.reset();
        let f = phases.frame_sampled(false, t, &mut delta);
        if f.shown {
            wakes += 1;
            let cur = ambient_opacity(&phases, node_slow);
            if let Some(prev) = last_drawn {
                assert!(
                    (cur - prev).abs() >= (1.0 / 255.0) - 1e-5,
                    "slow loop woke without perceptual change at slot {k}: {prev} -> {cur}"
                );
            }
            last_drawn = Some(cur);
        }
    }
    assert!(
        (20..=40).contains(&wakes),
        "slow ±5% 2s loop should wake ~26 times in 1s (not 120): got {wakes}"
    );

    // 2. Review S2: a frame drawn for another reason (a fast one-shot on
    //    node_fast) does not re-run a loop that is not due. Its body reads
    //    the quantized value, which holds until its due time, so what it
    //    shows is still the full-rate reference.
    let t_other = t0 + Duration::from_secs(1) + Duration::from_millis(8);
    let slow_due = phases
        .next_anim_deadline(t_other)
        .expect("the slow loop has a due time");
    assert!(slow_due > t_other, "the slow loop is mid-plateau here");
    let runs_before = runs_slow.load(Ordering::Relaxed);
    phases.lease().register_track(
        node_fast,
        0,
        Activity::Decorative,
        Track::new(0.0, 1.0, t_other, Duration::from_millis(50), Curve::Linear),
    );
    delta.reset();
    assert!(phases.frame_sampled(false, t_other, &mut delta).shown);
    assert_eq!(
        runs_slow.load(Ordering::Relaxed),
        runs_before,
        "a loop that is not due does not run on a frame drawn for another reason"
    );
    assert_eq!(
        ambient_opacity(&phases, node_slow).to_bits(),
        slow_spec.sample_quantized(t_other - t0, 1.0).to_bits()
    );
    // Finish the one-shot.
    delta.reset();
    phases.frame_sampled(false, t_other + Duration::from_millis(60), &mut delta);

    // 3. Fast loop (0 -> 1 cosine over 0.5 s): NO 33 ms cap, runs at full 120 Hz refresh!
    phases.lease().cancel_animation(node_slow, 2);
    let t_fast0 = t_other + Duration::from_millis(100);
    let fast_spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.0, to: 1.0 },
        Duration::from_millis(500),
        PerceptualQuantum::Color8Bit,
    );
    phases
        .lease()
        .register_loop(node_fast, 2, t_fast0, fast_spec);
    runs_fast.store(0, Ordering::Relaxed);
    // Run 20 slots at 120 Hz along the steep ascending slope (50 ms..216.7 ms),
    // staying clear of the flat turnaround peaks at 0 ms and 250 ms.
    delta.reset();
    phases.frame_sampled(false, t_fast0 + Duration::from_millis(50), &mut delta);
    runs_fast.store(0, Ordering::Relaxed);
    for k in 1..=20_u32 {
        let t = t_fast0 + Duration::from_millis(50) + slot_120hz * k;
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
    }
    assert_eq!(
        runs_fast.load(Ordering::Relaxed),
        20,
        "fast loop must run at full 120 Hz refresh on steep slope with no 33 ms cap"
    );

    assert_sub_perceptual_loop_never_wakes(
        &mut phases,
        &mut delta,
        node_fast,
        t_fast0 + Duration::from_secs(1),
    );
}

fn assert_sub_perceptual_loop_never_wakes(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    node: NodeId,
    t_sub: Instant,
) {
    phases.lease().cancel_animation(node, 2);
    let sub_spec = LoopSpec::new(
        LoopWave::Cosine {
            from: 0.500,
            to: 0.501,
        },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    phases.lease().register_loop(node, 2, t_sub, sub_spec);
    delta.reset();
    phases.frame_sampled(false, t_sub, delta);
    assert!(!phases.wants_frame_at(t_sub + Duration::from_millis(50)));
    assert_eq!(
        phases.next_anim_deadline(t_sub + Duration::from_millis(50)),
        None
    );
}

fn assert_off_snaps_new_oneshots(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    node: NodeId,
    t2: Instant,
) {
    {
        let mut lease = phases.lease();
        lease.register_track(
            node,
            0,
            Activity::Decorative,
            Track::new(0.0, 0.75, t2, Duration::from_millis(300), Curve::EaseOut),
        );
        lease.register_spring(
            node,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 42.0, t2, SpringConfig::GENTLE),
        );
    }
    delta.reset();
    phases.frame_sampled(false, t2, delta);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!((b.last_opacity, b.last_tx), (0.75, 42.0));
    assert!(!phases.wants_frame_at(t2 + Duration::from_millis(16)));
}

#[test]
fn idle_timeout_is_off_by_default_and_opt_in_timeout_pauses_and_recovers() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    // Owner 10:01 EST: 30 s no-input idle timeout is OFF by default.
    assert_eq!(phases.ambient_idle_timeout(), None);

    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    phases.lease().register_ambient(node, 2, t0);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );

    // 60 seconds later with NO input: still active because timeout is None by default!
    let t_60s = t0 + Duration::from_mins(1);
    assert!(phases.wants_frame_at(t_60s));
    delta.reset();
    phases.frame_sampled(false, t_60s, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );

    // Opt in to 30 s idle timeout: first sampled frame at t_60s seeds idle clock,
    // so t_60s + 30s pauses cleanly after 1 rest write!
    phases.set_ambient_idle_timeout(Some(DEFAULT_AMBIENT_IDLE_TIMEOUT));
    assert_eq!(
        phases.ambient_idle_timeout(),
        Some(DEFAULT_AMBIENT_IDLE_TIMEOUT)
    );
    delta.reset();
    phases.frame_sampled(false, t_60s + Duration::from_millis(16), &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );

    let t_timeout = t_60s + Duration::from_millis(16) + DEFAULT_AMBIENT_IDLE_TIMEOUT;
    assert!(phases.wants_frame_at(t_timeout));
    delta.reset();
    phases.frame_sampled(false, t_timeout, &mut delta);
    assert!(
        !phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );
    assert_eq!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_opacity,
        REST_OPACITY
    );

    // Dark after rest write: 0 wakes, 0 frames.
    let t_dark = t_timeout + Duration::from_secs(5);
    assert!(!phases.wants_frame_at(t_dark));
    assert_eq!(phases.pending_class_at(t_dark), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_dark), None);

    // Synthetic Leave / Cancel / Blur do NOT wake idle-paused ambient!
    let mut pending = Pending::new();
    let t_synth = t_dark + Duration::from_secs(1);
    pending.push(Input::Leave {
        stamp: Stamp::at(t_synth),
    });
    pending.push(Input::Cancel {
        stamp: Stamp::at(t_synth),
    });
    pending.push(Input::Blur {
        stamp: Stamp::at(t_synth),
        cause: BlurCause::Elsewhere,
    });
    phases.dispatch(&mut pending, t_synth);
    assert!(!phases.wants_frame_at(t_synth));

    // Real user input wakes immediately!
    let t_wake = t_synth + Duration::from_secs(1);
    pending.push(Input::Move {
        at: Point::new(50.0, 50.0),
        stamp: Stamp::at(t_wake),
    });
    phases.dispatch(&mut pending, t_wake);
    assert_eq!(phases.last_user_input(), Some(t_wake));
    assert!(phases.wants_frame_at(t_wake));
    delta.reset();
    phases.frame_sampled(false, t_wake, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );
}

#[test]
fn pre_ambient_user_input_seeds_opt_in_timeout_but_old_origin_does_not() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    phases.set_ambient_idle_timeout(Some(DEFAULT_AMBIENT_IDLE_TIMEOUT));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    // S-anim R11: a shared phase_origin older than 30s (with NO prior user input)
    // must NOT immediately pause the loop on frame 1!
    let t_origin = Instant::now();
    let t_first = t_origin + Duration::from_mins(2);
    phases.lease().register_ambient(node, 2, t_origin);
    delta.reset();
    phases.frame_sampled(false, t_first, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active,
        "shared old phase_origin must not pre-pause ambient on first frame"
    );

    // By contrast, recorded real user input 35s earlier DOES seed the opt-in timeout.
    let mut phases2 = Phases::new(Config::default(), || {}, ());
    phases2.set_viewport(320, 240, 1.0);
    phases2.set_ambient_idle_timeout(Some(DEFAULT_AMBIENT_IDLE_TIMEOUT));
    let node2 = {
        let mut lease = phases2.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap()
    };
    delta.reset();
    phases2.frame(true, &mut delta);

    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(10.0, 10.0),
        stamp: Stamp::at(t_origin),
    });
    phases2.dispatch(&mut pending, t_origin);
    let t_later = t_origin + Duration::from_secs(35);
    phases2.lease().register_ambient(node2, 2, t_later);
    delta.reset();
    phases2.frame_sampled(false, t_later, &mut delta);
    assert!(
        !phases2
            .body::<AnimRowBody>(node2)
            .unwrap()
            .last_ambient_active
    );
    assert!(!phases2.wants_frame_at(t_later + Duration::from_millis(50)));
}

kui_core::state! {
    struct MountToggle {
        show: Local<bool>,
    }
}

struct ToggleParent {
    state: StateId<MountToggle>,
    child: Option<NodeId>,
}

impl Body for ToggleParent {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let show = *rd.local(&rd.state(self.state).show);
        match (show, self.child) {
            (true, None) => {
                let me = cx.node();
                self.child = Some(
                    cx.mount(
                        Some(me),
                        At::End,
                        anim_spec(3),
                        AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
                    )
                    .unwrap(),
                );
            }
            (false, Some(id)) => {
                cx.unmount(id, |_| {}).unwrap();
                self.child = None;
            }
            _ => {}
        }
    }
}

#[test]
fn unmount_drops_oneshot_and_ambient_registrations_including_while_occluded() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let t0 = Instant::now();
    let (parent_a, child_b, grandchild_c, toggle_st, toggle_parent) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let a = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap();
        let b = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(2),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap();
        let c = lease
            .mount(
                Some(b),
                At::End,
                anim_spec(2),
                AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
            )
            .unwrap();
        let st = lease.insert_state(|cx| MountToggle {
            show: cx.local(true),
        });
        let tp = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(4)),
                ToggleParent {
                    state: st,
                    child: None,
                },
            )
            .unwrap();
        (a, b, c, st, tp)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame_sampled(true, t0, &mut delta);

    let build_child = phases
        .body::<ToggleParent>(toggle_parent)
        .unwrap()
        .child
        .unwrap();
    {
        let mut lease = phases.lease();
        lease.register_track(
            parent_a,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, Duration::from_secs(5), Curve::Linear),
        );
        lease.register_spring(
            parent_a,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 50.0, t0, SpringConfig::GENTLE),
        );
        lease.register_ambient(child_b, 2, t0);
        lease.register_ambient(grandchild_c, 2, t0);
        lease.register_ambient(build_child, 2, t0);
    }
    assert_eq!(phases.active_animations(), 5);

    // Unmount while occluded must STILL drop entries (no zombie loops after un-occlusion!).
    phases.set_occluded(true);
    phases.lease().unmount(parent_a).unwrap();
    assert_eq!(phases.active_animations(), 3);
    phases.lease().unmount(child_b).unwrap();
    assert_eq!(phases.active_animations(), 1);
    phases.set_occluded(false);

    // BuildCx::unmount drops build_child during Build.
    phases
        .lease()
        .update(toggle_st, |m, marks| m.show.set(marks, false));
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(16), &mut delta);
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(50)));
    assert_eq!(
        phases.pending_class_at(t0 + Duration::from_millis(50)),
        DemandClass::None
    );
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(50)),
        None
    );
}

#[test]
fn dense_intrusive_index_stress_1000_nodes_and_zero_alloc_steady() {
    // S-anim R4 & R11: 1,000 nodes x 2 channels = 2,000 live entries (far above
    // initial 64 cap), exercising intrusive doubly-linked swap_remove back-pointer
    // updates across cancel, settle, retarget, and unmount.
    let config = Config {
        nodes: 1_200,
        rows: 4_096,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    phases.set_viewport(800, 600, 2.0);
    let mut nodes = Vec::with_capacity(1_000);
    {
        let mut lease = phases.lease();
        let root = lease.root();
        for _ in 0..1_000 {
            let n = lease
                .mount(
                    Some(root),
                    At::End,
                    anim_spec(1),
                    AnimRowBody::new(Arc::new(AtomicUsize::new(0))),
                )
                .unwrap();
            nodes.push(n);
        }
    }
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 2 << 20,
        segments: 2_048,
        runs: 2_048,
        edits: 4_096,
        ids: 4_096,
    });
    let mut t = Instant::now();
    phases.frame_sampled(true, t, &mut delta);

    // Register 2,000 entries (track ch 0 + spring ch 1 on each of 1,000 nodes).
    {
        let mut lease = phases.lease();
        for (i, &n) in nodes.iter().enumerate() {
            let target = (i as f32 + 1.0) / 1_000.0;
            lease.register_track(
                n,
                0,
                Activity::Decorative,
                Track::new(0.0, target, t, Duration::from_millis(200), Curve::Linear),
            );
            lease.register_spring(
                n,
                1,
                Activity::Essential,
                Spring::new(0.0, 0.0, i as f32, t, SpringConfig::SNAPPY),
            );
        }
    }
    assert_eq!(phases.active_animations(), 2_000);

    // Cancel every 3rd node's ch 0 and every 5th node's ch 1 (exercises swap_remove mid-table).
    {
        let mut lease = phases.lease();
        for (i, &n) in nodes.iter().enumerate() {
            if i % 3 == 0 {
                assert!(lease.cancel_animation(n, 0));
            }
            if i % 5 == 0 {
                assert!(lease.cancel_animation(n, 1));
            }
        }
    }

    // Unmount 250 nodes (indices 500..750) and verify surviving nodes sample exact values!
    for &n in &nodes[500..750] {
        phases.lease().unmount(n).unwrap();
    }
    t += Duration::from_millis(100);
    delta.reset();
    phases.frame_sampled(false, t, &mut delta);

    for (i, &n) in nodes.iter().enumerate() {
        if (500..750).contains(&i) {
            continue;
        }
        let body = phases.body::<AnimRowBody>(n).unwrap();
        if i % 3 != 0 {
            let expected = 0.5 * ((i as f32 + 1.0) / 1_000.0);
            assert!(
                (body.last_opacity - expected).abs() < 1e-4,
                "node {i} track corrupted after swap_remove: got {}, expected {expected}",
                body.last_opacity
            );
        }
    }

    // Warm up remaining entries to settle, then verify steady 0-alloc retarget loop on 100 nodes!
    t += Duration::from_secs(5);
    delta.reset();
    phases.frame_sampled(false, t, &mut delta);
    assert_eq!(phases.active_animations(), 0);

    let (allocs, ()) = allocations(|| {
        for step in 0..40_u32 {
            t += Duration::from_millis(16);
            if step % 10 == 0 {
                let mut lease = phases.lease();
                for (i, &n) in nodes[..100].iter().enumerate() {
                    lease.retarget_track(
                        n,
                        0,
                        Activity::Decorative,
                        0.0,
                        (i as f32) * 0.01,
                        Duration::from_millis(150),
                        Curve::EaseOut,
                    );
                }
            }
            delta.reset();
            phases.frame_sampled(false, t, &mut delta);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady 100-node animation loop must allocate 0 heap blocks"
    );
}

#[test]
fn unsampled_frame_snaps_and_retires_oneshots_without_wedging() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let props_runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(props_runs.clone()),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    delta.reset();
    assert!(!phases.wants_frame());

    let t0 = Instant::now();
    {
        let mut lease = phases.lease();
        assert_eq!(lease.motion_mode(), MotionMode::Full);
        assert!(lease.register_track(
            node,
            0,
            Activity::Decorative,
            Track::new(0.0, 0.85, t0, Duration::from_millis(300), Curve::EaseOut),
        ));
        assert!(lease.register_spring(
            node,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 42.0, t0, SpringConfig::SNAPPY),
        ));
    }
    assert!(phases.wants_frame());
    assert_eq!(phases.active_animations(), 2);
    assert_eq!(phases.pending_class(), DemandClass::Essential);

    let runs_before = props_runs.load(Ordering::Relaxed);
    phases.frame(false, &mut delta);
    assert_eq!(props_runs.load(Ordering::Relaxed), runs_before + 1);
    let body = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(body.last_sample_time, None);
    assert_eq!(body.last_opacity, 0.85);
    assert_eq!(body.last_tx, 42.0);
    assert_eq!(body.last_vel, 0.0);
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t0), None);

    // Subsequent unsampled frame does zero work.
    delta.reset();
    let v = phases.visits();
    let f2 = phases.frame(false, &mut delta);
    assert!(!f2.shown);
    assert!(delta.is_empty());
    assert_eq!(lane_counts(&phases, v), [0, 0, 0, 0, 0]);
}

#[test]
fn unsampled_frame_hides_loops_without_wedging_and_resumes_on_sampled() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    let spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.4, to: 0.9 },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    assert!(phases.lease().register_loop(node, 2, t0, spec));
    assert!(phases.wants_frame());

    // Sample active first so body holds a non-rest loop value before unsampled hide.
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );

    // N2b: unsampled `frame()` hides loops, writes rest once, and clears `needs_initial`.
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        !phases.wants_frame(),
        "unsampled host must not spin on loops"
    );
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t0), None);
    let body = phases.body::<AnimRowBody>(node).unwrap();
    assert!(!body.last_ambient_active);
    assert_eq!(body.last_ambient_opacity, REST_OPACITY);

    // Subsequent unsampled frame does zero work.
    delta.reset();
    let v = phases.visits();
    let f_idle = phases.frame(false, &mut delta);
    assert!(!f_idle.shown);
    assert_eq!(lane_counts(&phases, v), [0, 0, 0, 0, 0]);

    // Switching to `frame_sampled` resumes cleanly on frame 1!
    let t1 = t0 + Duration::from_millis(250);
    delta.reset();
    let f_res = phases.frame_sampled(false, t1, &mut delta);
    assert!(f_res.shown);
    assert_eq!(
        delta.target.host_ns, 0,
        "N2a: only a frame with a band derives host_ns (review P1)"
    );
    let body = phases.body::<AnimRowBody>(node).unwrap();
    assert!(body.last_ambient_active);
    assert_eq!(
        body.last_ambient_opacity,
        spec.sample_quantized(Duration::from_millis(250), 1.0)
    );
}

#[test]
fn wants_frame_false_between_steps_and_delayed_oneshot_returns_start() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs.store(0, Ordering::Relaxed);

    // Part A: Blink loop 1s period -> between edges, wants_frame_at is false while next_anim_deadline holds edge.
    let t0 = Instant::now();
    let blink = LoopSpec::new(
        LoopWave::Blink {
            from: 0.0,
            to: 1.0,
            duty: 0.5,
        },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    phases.lease().register_loop(node, 2, t0, blink);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert_eq!(runs.load(Ordering::Relaxed), 1);

    let t_mid = t0 + Duration::from_millis(200);
    assert!(!phases.wants_frame());
    assert!(!phases.wants_frame_at(t_mid));
    assert_eq!(phases.pending_class_at(t_mid), DemandClass::None);
    assert_eq!(
        phases.next_anim_deadline(t_mid),
        Some(t0 + Duration::from_millis(500))
    );
    assert!(phases.wants_frame_at(t0 + Duration::from_millis(500)));
    assert_eq!(
        phases.pending_class_at(t0 + Duration::from_millis(500)),
        DemandClass::Ambient
    );
    phases.lease().cancel_animation(node, 2);

    // Part B: Delayed one-shot (start = t0 + 100ms) returns start as deadline and skips Props before start.
    let t_start = t0 + Duration::from_millis(100);
    phases.lease().register_track(
        node,
        0,
        Activity::Decorative,
        Track::new(0.0, 1.0, t_start, Duration::from_millis(200), Curve::Linear),
    );
    assert_eq!(phases.next_anim_deadline(t0), Some(t_start));
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(50)));
    assert_eq!(
        phases.pending_class_at(t0 + Duration::from_millis(50)),
        DemandClass::None
    );

    let runs_before = runs.load(Ordering::Relaxed);
    delta.reset();
    let f_early = phases.frame_sampled(false, t0 + Duration::from_millis(50), &mut delta);
    assert!(!f_early.shown);
    assert_eq!(runs.load(Ordering::Relaxed), runs_before);

    // At t_start, it wakes and runs cleanly.
    assert!(phases.wants_frame_at(t_start));
    assert_eq!(phases.pending_class_at(t_start), DemandClass::Decorative);
    delta.reset();
    phases.frame_sampled(false, t_start + Duration::from_millis(100), &mut delta);
    assert_eq!(runs.load(Ordering::Relaxed), runs_before + 1);
    assert!((phases.body::<AnimRowBody>(node).unwrap().last_opacity - 0.5).abs() < 1e-4);
}

/// Runs the oracle twice: once waking only on the loop's deadlines, and once
/// with every vsync drawn because another node's Props is dirty (review S2).
/// Both must match the full-rate reference bit for bit, wake on the same
/// slots, and run the loop node's Props only on its own wakes (plus the one
/// FULL frame at slot 17): a drawn frame does not re-run a loop that is not
/// due.
fn verify_full_rate_oracle(spec: LoopSpec, start_offset: Duration, max_wakes: u32) -> u32 {
    let quiet = run_full_rate_oracle(spec, start_offset, max_wakes, false);
    let busy = run_full_rate_oracle(spec, start_offset, max_wakes, true);
    assert_eq!(
        quiet, busy,
        "a busy window wakes the loop on other slots than a quiet one ({spec:?})"
    );
    quiet
}

fn run_full_rate_oracle(spec: LoopSpec, start_offset: Duration, max_wakes: u32, busy: bool) -> u32 {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let other_runs = Arc::new(AtomicUsize::new(0));
    let (node, other) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let node = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap();
        let other = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&other_runs)),
            )
            .unwrap();
        (node, other)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    phases.lease().register_loop(node, 2, t0, spec);
    runs.store(0, Ordering::Relaxed);
    other_runs.store(0, Ordering::Relaxed);
    let slot_120hz = Duration::from_nanos(8_333_333);
    let mut drawn_val = f32::NAN;
    let mut wakes = 0u32;
    let mut busy_frames = 0usize;

    for k in 0..240_u32 {
        let t = t0 + start_offset + slot_120hz * k;
        let expected = spec.sample_quantized(start_offset + slot_120hz * k, 1.0);
        let due = k == 0 || phases.next_anim_deadline(t).is_some_and(|dl| dl <= t);
        if due {
            assert!(k == 0 || phases.wants_frame_at(t));
            wakes += 1;
        } else {
            assert!(!phases.wants_frame_at(t));
        }
        if busy {
            phases.lease().dirty(other, LaneBits::from_bits(1 << PROPS));
            busy_frames += 1;
        }
        if due || busy {
            delta.reset();
            let f = phases.frame_sampled(false, t, &mut delta);
            assert!(f.shown || k == 0 || !due);
            drawn_val = phases
                .body::<AnimRowBody>(node)
                .unwrap()
                .last_ambient_opacity;
        }
        assert_eq!(
            drawn_val.to_bits(),
            expected.to_bits(),
            "N7 oracle mismatch at slot {k} (spec={spec:?}, busy={busy}): drawn={drawn_val}, ref={expected}"
        );
        // Spot-check FULL mid-plateau parity (incremental == fresh).
        if k == 17 {
            let mut full_delta = FrameDelta::with_capacity(CAP);
            phases.frame_sampled(true, t, &mut full_delta);
            let full_val = phases
                .body::<AnimRowBody>(node)
                .unwrap()
                .last_ambient_opacity;
            assert_eq!(full_val.to_bits(), expected.to_bits());
        }
    }
    assert!(
        wakes <= max_wakes,
        "too many wakes for {spec:?}: got {wakes} > {max_wakes}"
    );
    // Review S2: the loop node's Props runs on its own wakes and the FULL
    // frame only, however many frames the window draws.
    assert_eq!(
        runs.load(Ordering::Relaxed),
        wakes as usize + 1,
        "loop Props ran off its wakes ({spec:?}, busy={busy})"
    );
    if busy {
        assert_eq!(other_runs.load(Ordering::Relaxed), busy_frames + 1);
    }
    wakes
}

#[test]
fn perceptual_step_matches_full_rate_reference_oracle_every_vsync() {
    // Slow ±5% opacity cosine over 2 s (quantization-boundary exact at 120 Hz).
    let slow_cos = LoopSpec::new(
        LoopWave::Cosine {
            from: 0.50,
            to: 0.60,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    );
    let w_cos = verify_full_rate_oracle(slow_cos, Duration::ZERO, 60);
    assert!(w_cos >= 45, "expected ~52 wakes over 2s, got {w_cos}");

    // N7.2 edge case: 1 < q/amp < 2 swing crossing exactly one boundary (128.5/255),
    // started both at peak and at mid-phase so it can never get stuck!
    let narrow_cos = LoopSpec::new(
        LoopWave::Cosine {
            from: 127.8 / 255.0,
            to: 129.2 / 255.0,
        },
        Duration::from_millis(800),
        PerceptualQuantum::Color8Bit,
    );
    let w_narrow_0 = verify_full_rate_oracle(narrow_cos, Duration::ZERO, 12);
    let w_narrow_mid = verify_full_rate_oracle(narrow_cos, Duration::from_millis(200), 12);
    assert!(w_narrow_0 >= 4 && w_narrow_mid >= 4);

    // Triangle, Sawtooth, and Blink against full-rate 120 Hz oracle.
    let tri = LoopSpec::new(
        LoopWave::Triangle {
            from: 0.20,
            to: 0.30,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    );
    verify_full_rate_oracle(tri, Duration::ZERO, 60);

    let saw = LoopSpec::new(
        LoopWave::Sawtooth {
            from: 0.0,
            to: 0.08,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    );
    verify_full_rate_oracle(saw, Duration::ZERO, 30);

    let blink = LoopSpec::new(
        LoopWave::Blink {
            from: 0.0,
            to: 1.0,
            duty: 0.5,
        },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    let w_blink = verify_full_rate_oracle(blink, Duration::ZERO, 6);
    assert!(
        w_blink <= 5,
        "1s blink over 2s wakes at most 5 times: {w_blink}"
    );

    // N10: 1 ns Blink period must return None and never panic.
    let tiny_blink = LoopSpec::new(
        LoopWave::Blink {
            from: 0.0,
            to: 1.0,
            duty: 0.5,
        },
        Duration::from_nanos(1),
        PerceptualQuantum::Color8Bit,
    );
    assert_eq!(tiny_blink.next_change_after(Duration::ZERO, 1.0), None);
}

struct ClipPortBody {
    offset_y: StateId<ScrollOffsetState>,
    child_y: f32,
}

kui_core::state! {
    struct ScrollOffsetState {
        y: Local<f32>,
    }
}

impl Body for ClipPortBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 10.0, self.child_y);
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let y = *rd.local(&rd.state(self.offset_y).y);
        cx.set_child_offset(0.0, -y);
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -y);
            row.params = [0.0, 0.0, 200.0, 100.0];
            cx.delta().write_row(row0, row);
        }
    }
}

struct FixedBoxBody {
    inner: AnimRowBody,
    size: Size,
}

impl Body for FixedBoxBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.size
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.inner.props(rd, cx);
    }
}

#[test]
fn out_of_view_and_scrolled_loop_requests_zero_frames_until_visible() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (offset_st, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let offset_st = lease.insert_state(|cx| ScrollOffsetState { y: cx.local(0.0) });
        let port_spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(77))
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        };
        let port = lease
            .mount(
                Some(root),
                At::End,
                port_spec,
                ClipPortBody {
                    offset_y: offset_st,
                    child_y: 220.0,
                },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(port),
                At::End,
                anim_spec(1),
                FixedBoxBody {
                    inner: AnimRowBody::new(Arc::clone(&runs)),
                    size: Size::new(80.0, 32.0),
                },
            )
            .unwrap();
        (offset_st, child)
    };

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    let spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.2, to: 1.0 },
        Duration::from_millis(500),
        PerceptualQuantum::Color8Bit,
    );
    phases.lease().register_loop(child, 2, t0, spec);

    // Child is at y=220..252 inside a 200x100 scroll port -> culled, 0 frames, 0 wakes!
    delta.reset();
    let f0 = phases.frame_sampled(false, t0, &mut delta);
    assert!(!f0.shown);
    assert_eq!(runs.load(Ordering::Relaxed), 0);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(50)));
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(50)),
        None
    );

    // Scroll down 160 pt -> child moves to y=60..92 inside 0..100 -> visible & resumes!
    phases
        .lease()
        .update(offset_st, |st, marks| st.y.set(marks, 160.0));
    let t1 = t0 + Duration::from_millis(100);
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);
    assert!(phases.wants_frame_at(t1) || phases.next_anim_deadline(t1).is_some());
    let t2 = t1 + Duration::from_millis(16);
    delta.reset();
    let f2 = phases.frame_sampled(false, t2, &mut delta);
    assert!(f2.shown);
    assert!(runs.load(Ordering::Relaxed) >= 1);
    assert!(phases.next_anim_deadline(t2).is_some());

    // Scroll back out -> culled again, 0 wakes!
    phases
        .lease()
        .update(offset_st, |st, marks| st.y.set(marks, 0.0));
    let t3 = t2 + Duration::from_millis(20);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    assert_eq!(
        phases.next_anim_deadline(t3 + Duration::from_millis(50)),
        None
    );
    assert!(!phases.wants_frame_at(t3 + Duration::from_millis(50)));
}

/// A parent that measures its first child only while `show` is set: how
/// KUI hides a child (unmeasured, size 0, its offset kept).
struct GateBody {
    show: bool,
}

impl Body for GateBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show
            && let Some(child) = cx.first_child()
        {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }
}

fn show_gate(phases: &mut Phases, gate: NodeId, show: bool) {
    let mut lease = phases.lease();
    lease.body_mut::<GateBody>(gate).expect("a gate").show = show;
    lease.dirty(gate, LaneBits::from_bits(1 << MEASURE));
}

/// A loop on a node its parent stops measuring (hidden: its kept origin
/// still inside its scroll port and the viewport) is culled as one
/// scrolled out is: zero frames, no deadline and no Props, through a
/// scroll in Props too, until it is measured again.
#[test]
fn a_loop_hidden_by_its_parents_measure_requests_zero_frames_until_shown() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (offset_st, gate, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let offset_st = lease.insert_state(|cx| ScrollOffsetState { y: cx.local(0.0) });
        let port_spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(77))
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        };
        let port = lease
            .mount(
                Some(root),
                At::End,
                port_spec,
                ClipPortBody {
                    offset_y: offset_st,
                    child_y: 30.0,
                },
            )
            .unwrap();
        let gate = lease
            .mount(
                Some(port),
                At::End,
                MountSpec::new(NodeKind::new(78)),
                GateBody { show: true },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(gate),
                At::End,
                anim_spec(1),
                FixedBoxBody {
                    inner: AnimRowBody::new(Arc::clone(&runs)),
                    size: Size::new(80.0, 32.0),
                },
            )
            .unwrap();
        (offset_st, gate, child)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.2, to: 1.0 },
        Duration::from_millis(500),
        PerceptualQuantum::Color8Bit,
    );
    phases.lease().register_loop(child, 2, t0, spec);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    let t1 = t0 + Duration::from_millis(16);
    assert!(
        phases.wants_frame_at(t1) || phases.next_anim_deadline(t1).is_some(),
        "shown: the loop runs"
    );

    show_gate(&mut phases, gate, false);
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);
    runs.store(0, Ordering::Relaxed);
    let t2 = t1 + Duration::from_millis(50);
    assert!(!phases.wants_frame_at(t2), "hidden: no frame");
    assert_eq!(phases.next_anim_deadline(t2), None, "hidden: no deadline");
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    assert_eq!(runs.load(Ordering::Relaxed), 0, "hidden: no Props");

    // A scroll in Props: the hidden child's kept origin, (10, 20) in the
    // port, stays inside it, so only the hidden check keeps the loop culled
    // (F-620: at a child_y of 0 the scroll moved it out, and the step
    // passed without the check).
    phases
        .lease()
        .update(offset_st, |st, marks| st.y.set(marks, 10.0));
    let t3 = t2 + Duration::from_millis(50);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    let t4 = t3 + Duration::from_millis(50);
    assert!(!phases.wants_frame_at(t4), "hidden, scrolled: no frame");
    assert_eq!(phases.next_anim_deadline(t4), None, "hidden, scrolled");
    assert_eq!(
        runs.load(Ordering::Relaxed),
        0,
        "hidden, scrolled: no Props"
    );

    show_gate(&mut phases, gate, true);
    delta.reset();
    phases.frame_sampled(false, t4, &mut delta);
    assert!(
        phases.wants_frame_at(t4) || phases.next_anim_deadline(t4).is_some(),
        "shown again: the loop resumes"
    );
}

/// A gate with one animated leaf under it, laid out (F-622).
fn gated_leaf(phases: &mut Phases, runs: &Arc<AtomicUsize>) -> (NodeId, NodeId) {
    let mut lease = phases.lease();
    let root = lease.root();
    let gate = lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(78)),
            GateBody { show: true },
        )
        .unwrap();
    let child = lease
        .mount(
            Some(gate),
            At::End,
            anim_spec(1),
            FixedBoxBody {
                inner: AnimRowBody::new(Arc::clone(runs)),
                size: Size::new(80.0, 32.0),
            },
        )
        .unwrap();
    (gate, child)
}

fn opacity_of(phases: &mut Phases, child: NodeId) -> f32 {
    phases
        .lease()
        .body_mut::<FixedBoxBody>(child)
        .expect("a leaf")
        .inner
        .last_opacity
}

/// F-622: a one-shot in flight on a node its parent stops measuring asks
/// for no frame and has no deadline (idle renders nothing). Shown again in
/// flight, it goes on at its time, never from its start; shown after its
/// end, it lands on its end value and retires.
#[test]
fn a_oneshot_hidden_by_its_parents_measure_asks_no_frame_and_goes_on_at_its_time() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (gate, child) = gated_leaf(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let ms = |n: u64| Duration::from_millis(n);
    let t0 = Instant::now();
    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(400),
        Curve::Linear,
    ));
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    let t1 = t0 + ms(50);
    assert!(phases.wants_frame_at(t1), "shown: the one-shot runs");
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);

    show_gate(&mut phases, gate, false);
    let t2 = t1 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    let later = t2 + ms(50);
    assert!(!phases.wants_frame_at(later), "hidden: no frame");
    assert_eq!(
        phases.next_anim_deadline(later),
        None,
        "hidden: no deadline"
    );
    assert_eq!(phases.active_animations(), 1, "hidden: kept, not retired");

    // Shown in flight: its value at that time, not its start's.
    show_gate(&mut phases, gate, true);
    let t3 = t0 + ms(200);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    let shown = opacity_of(&mut phases, child);
    assert!(
        (0.45..0.6).contains(&shown),
        "shown again at 200 of 400 ms: {shown}, not replayed from 0"
    );
    assert!(phases.wants_frame_at(t3 + ms(16)), "shown again: it runs");

    // Hidden past its end: no frame; shown, it lands on its end and retires.
    show_gate(&mut phases, gate, false);
    let t4 = t3 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t4, &mut delta);
    assert!(!phases.wants_frame_at(t0 + ms(1_000)), "hidden: no frame");
    assert_eq!(phases.next_anim_deadline(t0 + ms(1_000)), None);
    show_gate(&mut phases, gate, true);
    let t5 = t0 + ms(2_000);
    delta.reset();
    phases.frame_sampled(false, t5, &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 1.0).abs() < f32::EPSILON,
        "ended: its end value"
    );
    assert_eq!(phases.active_animations(), 0, "ended: retired");
    assert!(!phases.wants_frame_at(t5 + ms(16)), "ended: idle");
}

/// F-622: a one-shot staged on a node already hidden asks for no frame,
/// and shown later it lands on its end value: it never plays late (as one
/// staged under a cover, review S3).
#[test]
fn a_oneshot_staged_on_a_hidden_node_asks_no_frame_and_never_plays_late() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (gate, child) = gated_leaf(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let ms = |n: u64| Duration::from_millis(n);
    let t0 = Instant::now();
    show_gate(&mut phases, gate, false);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);

    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(400),
        Curve::Linear,
    ));
    let t1 = t0 + ms(16);
    assert!(!phases.wants_frame_at(t1), "staged while hidden: no frame");
    assert_eq!(phases.next_anim_deadline(t1), None, "staged while hidden");

    show_gate(&mut phases, gate, true);
    let t2 = t0 + ms(100);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 1.0).abs() < f32::EPSILON,
        "shown: its end value, not a late play"
    );
    assert_eq!(phases.active_animations(), 0, "shown: retired");
}

/// F-622 (review findings 1, 2, 6): the registration rules. A shot staged
/// on a pane never laid out, with no frame owed, asks for nothing and
/// never plays late; staged right after the show in one turn, it plays;
/// staged while shown and hidden before its frame, it snaps in that frame;
/// all four lease paths start hidden.
#[test]
fn oneshot_registration_on_an_unlaid_node_follows_the_frame_owed() {
    let ms = |n: u64| Duration::from_millis(n);
    let stage = |phases: &mut Phases, child: NodeId| {
        assert!(phases.lease().retarget_track(
            child,
            0,
            Activity::Decorative,
            0.0,
            1.0,
            ms(400),
            Curve::Linear,
        ));
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let runs = Arc::new(AtomicUsize::new(0));

    // A pane never shown: its leaf has never had a layout.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let (gate, child) = gated_leaf(&mut phases, &runs);
    show_gate(&mut phases, gate, false);
    phases
        .lease()
        .body_mut::<GateBody>(gate)
        .expect("a gate")
        .show = false;
    phases.frame(true, &mut delta);
    let t0 = Instant::now();
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    stage(&mut phases, child);
    assert!(
        !phases.wants_frame_at(t0 + ms(16)),
        "never laid out: no frame"
    );
    assert_eq!(phases.next_anim_deadline(t0 + ms(16)), None);
    show_gate(&mut phases, gate, true);
    delta.reset();
    phases.frame_sampled(false, t0 + ms(10_000), &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 1.0).abs() < f32::EPSILON,
        "first shown 10 s later: its end value, not a late play"
    );
    assert_eq!(phases.active_animations(), 0);

    // Show, then stage, in one turn: the frame that shows it plays it.
    show_gate(&mut phases, gate, false);
    let t1 = t0 + ms(10_100);
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);
    show_gate(&mut phases, gate, true);
    stage(&mut phases, child);
    let t2 = t1 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    let first = opacity_of(&mut phases, child);
    assert!(
        first < 0.1,
        "shown and staged in one turn: it plays ({first})"
    );
    assert!(phases.wants_frame_at(t2 + ms(16)), "it runs");

    // Staged while shown, hidden before its frame: 0 Props runs while hidden
    // (F-627) and idle; shown again, it lands directly on its end value and
    // retires (F-622, never a late play).
    let runs_before = runs.load(Ordering::Relaxed);
    stage(&mut phases, child);
    show_gate(&mut phases, gate, false);
    let t3 = t2 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    assert_eq!(
        runs.load(Ordering::Relaxed),
        runs_before,
        "hidden before its frame: 0 Props runs while hidden"
    );
    assert!(!phases.wants_frame_at(t3 + ms(16)), "hidden: idle");
    assert_eq!(phases.next_anim_deadline(t3 + ms(16)), None);
    show_gate(&mut phases, gate, true);
    let t3_show = t3 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t3_show, &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 1.0).abs() < f32::EPSILON,
        "shown after hide-snap: its end value, never a late play"
    );
    assert_eq!(phases.active_animations(), 0, "snapped and retired on show");
    show_gate(&mut phases, gate, false);
    let t3_hide = t3_show + ms(16);
    delta.reset();
    phases.frame_sampled(false, t3_hide, &mut delta);

    // The four lease paths on the hidden leaf: none asks for a frame.
    let t4 = t3_hide + ms(16);
    {
        let mut lease = phases.lease();
        assert!(lease.register_track(
            child,
            3,
            Activity::Essential,
            Track::new(0.0, 1.0, t4, ms(200), Curve::Linear),
        ));
        assert!(lease.register_spring(
            child,
            4,
            Activity::Essential,
            Spring::new(0.0, 0.0, 100.0, t4, SpringConfig::SNAPPY),
        ));
        assert!(lease.retarget_spring(
            child,
            5,
            Activity::Essential,
            0.0,
            100.0,
            SpringConfig::SNAPPY
        ));
    }
    stage(&mut phases, child);
    assert_eq!(phases.active_animations(), 4);
    assert!(
        !phases.wants_frame_at(t4 + ms(16)),
        "four hidden shots: no frame"
    );
    assert_eq!(phases.next_anim_deadline(t4 + ms(16)), None);
    assert_eq!(phases.pending_class_at(t4 + ms(16)), DemandClass::None);
}

/// F-622 (re-review finding 1) + F-627: a shot staged on a hidden node while a
/// frame is owed for another reason (the gate's Measure, still hiding it) waits
/// for that frame's hidden check, which marks it hidden and snapped with zero
/// Props runs while hidden; the window then idles, and showing it later lands
/// directly on its end value and retires.
#[test]
fn a_oneshot_staged_hidden_with_a_frame_owed_snaps_in_that_frame() {
    let ms = |n: u64| Duration::from_millis(n);
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (gate, child) = gated_leaf(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let t0 = Instant::now();
    show_gate(&mut phases, gate, false);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);

    let runs_before = runs.load(Ordering::Relaxed);
    show_gate(&mut phases, gate, false);
    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(400),
        Curve::Linear,
    ));
    let t1 = t0 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);
    assert_eq!(
        runs.load(Ordering::Relaxed),
        runs_before,
        "still hidden after the owed frame: 0 Props runs while hidden"
    );
    assert!(!phases.wants_frame_at(t1 + ms(16)), "then idle");
    assert_eq!(phases.next_anim_deadline(t1 + ms(16)), None);

    show_gate(&mut phases, gate, true);
    let t2 = t1 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    assert_eq!(
        runs.load(Ordering::Relaxed),
        runs_before + 1,
        "shown: one Props pass delivers its end value"
    );
    assert!(
        (opacity_of(&mut phases, child) - 1.0).abs() < f32::EPSILON,
        "shown: its end value, not a late play"
    );
    assert_eq!(phases.active_animations(), 0, "snapped and retired on show");
    assert!(!phases.wants_frame_at(t2 + ms(16)), "still idle");
}

/// Body for F-627 settle-on-show tests: tracks `Props` visits, samples track
/// channel 0 + spring channel 1, and triggers `request_paint()` once channel 0
/// settles so the post-Props resting `Paint` pass is observable.
struct SettlePaintBody {
    props_runs: Arc<AtomicUsize>,
    paints_after_settle: Arc<AtomicUsize>,
    settled_seen: bool,
    last_opacity: f32,
    last_tx: f32,
}

impl Body for SettlePaintBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(80.0, 32.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut kui_core::phase::PaintCx<'_>) {
        if self.settled_seen {
            self.paints_after_settle.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.props_runs.fetch_add(1, Ordering::Relaxed);
        if let Some(op) = cx.anim_value(0) {
            self.last_opacity = op;
            if cx.anim_settled(0) {
                self.settled_seen = true;
                cx.request_paint();
            }
        }
        if let Some(tx) = cx.anim_value(1) {
            self.last_tx = tx;
        }
    }
}

fn gated_settle_with_sibling(
    phases: &mut Phases,
    hidden_runs: &Arc<AtomicUsize>,
    settled_paints: &Arc<AtomicUsize>,
    sibling_runs: &Arc<AtomicUsize>,
) -> (NodeId, NodeId, NodeId) {
    let mut lease = phases.lease();
    let root = lease.root();
    let gate = lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(78)),
            GateBody { show: true },
        )
        .unwrap();
    let hidden = lease
        .mount(
            Some(gate),
            At::End,
            anim_spec(1),
            SettlePaintBody {
                props_runs: Arc::clone(hidden_runs),
                paints_after_settle: Arc::clone(settled_paints),
                settled_seen: false,
                last_opacity: 0.0,
                last_tx: 0.0,
            },
        )
        .unwrap();
    let sibling = lease
        .mount(
            Some(root),
            At::End,
            anim_spec(2),
            FixedBoxBody {
                inner: AnimRowBody::new(Arc::clone(sibling_runs)),
                size: Size::new(80.0, 32.0),
            },
        )
        .unwrap();
    (gate, hidden, sibling)
}

/// F-627: hidden one-shots (`Track` and `Spring`) do zero `Props` work on
/// frames driven by another visible node — both when all one-shots are hidden
/// and when a visible sibling one-shot is running alongside them — and on show
/// sample once at that frame's time (mid-flight resume or exact end-value
/// settle + post-Props resting `request_paint` cleanup).
#[test]
fn hidden_oneshot_skips_props_while_other_frames_run_and_resumes_or_settles_on_show() {
    let ms = |n: u64| Duration::from_millis(n);
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let hidden_runs = Arc::new(AtomicUsize::new(0));
    let settled_paints = Arc::new(AtomicUsize::new(0));
    let sibling_runs = Arc::new(AtomicUsize::new(0));
    let (gate, hidden, sibling) =
        gated_settle_with_sibling(&mut phases, &hidden_runs, &settled_paints, &sibling_runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let mut step = |phases: &mut Phases, at: Instant| {
        delta.reset();
        phases.frame_sampled(false, at, &mut delta);
    };

    let t0 = Instant::now();
    {
        let mut lease = phases.lease();
        assert!(lease.retarget_track(
            hidden,
            0,
            Activity::Decorative,
            0.0,
            1.0,
            ms(400),
            Curve::Linear,
        ));
        assert!(lease.retarget_spring(
            hidden,
            1,
            Activity::Essential,
            0.0,
            80.0,
            SpringConfig::SNAPPY,
        ));
    }
    step(&mut phases, t0);
    let t1 = t0 + ms(40);
    step(&mut phases, t1);

    // Hide `hidden` while both track and spring are mid-flight.
    show_gate(&mut phases, gate, false);
    let runs_at_hide = hidden_runs.load(Ordering::Relaxed);
    let t_hide = t1 + ms(16);
    step(&mut phases, t_hide);
    assert_eq!(hidden_runs.load(Ordering::Relaxed), runs_at_hide);

    // 1. All-hidden path: drive 5 frames via visible `sibling`'s Props with no
    // visible one-shot active.
    let mut t = t_hide;
    for _ in 0..5 {
        t += ms(16);
        phases
            .lease()
            .dirty(sibling, LaneBits::from_bits(1 << PROPS));
        step(&mut phases, t);
    }
    assert_eq!(
        hidden_runs.load(Ordering::Relaxed),
        runs_at_hide,
        "all-hidden: 0 hidden Props runs across sibling-driven frames"
    );

    // 2. Mixed path: visible sibling one-shot drives `lanes_with_anim`; hidden
    // node must STILL run 0 Props.
    assert!(phases.lease().retarget_track(
        sibling,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(60),
        Curve::Linear,
    ));
    let sib_before = sibling_runs.load(Ordering::Relaxed);
    for _ in 0..6 {
        t += ms(16);
        step(&mut phases, t);
    }
    assert!(sibling_runs.load(Ordering::Relaxed) >= sib_before + 4);
    assert_eq!(
        hidden_runs.load(Ordering::Relaxed),
        runs_at_hide,
        "mixed hidden+shown: 0 hidden Props runs while lanes_with_anim ran"
    );

    // 3. Show mid-flight: samples once at `t_show`, never replayed from 0.
    show_gate(&mut phases, gate, true);
    let t_show = t0 + ms(240);
    step(&mut phases, t_show);
    assert_eq!(hidden_runs.load(Ordering::Relaxed), runs_at_hide + 1);
    let mid_op = phases.body::<SettlePaintBody>(hidden).unwrap().last_opacity;
    assert!((0.55..0.68).contains(&mid_op), "got {mid_op}");
    assert!(phases.wants_frame_at(t_show + ms(16)));

    // 4. Hide again and drive sibling frames past BOTH settle times.
    show_gate(&mut phases, gate, false);
    let runs_at_hide2 = hidden_runs.load(Ordering::Relaxed);
    let t_hide2 = t_show + ms(16);
    step(&mut phases, t_hide2);
    assert!(phases.lease().retarget_track(
        sibling,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(50),
        Curve::Linear,
    ));
    let mut t_past = t0 + ms(2_000);
    for _ in 0..5 {
        t_past += ms(16);
        step(&mut phases, t_past);
    }
    assert_eq!(hidden_runs.load(Ordering::Relaxed), runs_at_hide2);
    assert_eq!(
        phases.active_animations(),
        2,
        "hidden shots not prematurely retired before show delivers end value"
    );
    assert_eq!(settled_paints.load(Ordering::Relaxed), 0);

    // 5. Show past settle: 1 Props run delivers exact end values, triggers
    // post-Props resting `request_paint`, and retires both shots.
    show_gate(&mut phases, gate, true);
    let t_final = t_past + ms(16);
    step(&mut phases, t_final);
    assert_eq!(hidden_runs.load(Ordering::Relaxed), runs_at_hide2 + 1);
    let body = phases.body::<SettlePaintBody>(hidden).unwrap();
    assert!((body.last_opacity - 1.0).abs() < f32::EPSILON);
    assert!((body.last_tx - 80.0).abs() < f32::EPSILON);
    assert_eq!(settled_paints.load(Ordering::Relaxed), 1);
    assert_eq!(phases.active_animations(), 0, "retired on show");
    assert!(!phases.wants_frame_at(t_final + ms(16)));
}

/// F-627 edge cases: FULL frame / cell-triggered `Props` on a hidden node with
/// a snapped staged shot reads its exact target; `MotionMode::Off` while hidden
/// snaps on show with 0 hidden Props; `cancel_animation` and `unmount` while
/// hidden clean up cleanly; F-622's same-turn show + stage still plays.
#[test]
fn hidden_oneshot_full_frame_motion_off_cancel_unmount_and_entrance_rule() {
    let ms = |n: u64| Duration::from_millis(n);
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (gate, child) = gated_leaf(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    show_gate(&mut phases, gate, false);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);

    // 1. Staged while hidden, then a FULL frame runs while still hidden:
    // `sample`/`is_settled` on the snapped `Pending` entry returns target 0.75.
    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        0.75,
        ms(400),
        Curve::Linear,
    ));
    delta.reset();
    phases.frame_sampled(true, t0 + ms(16), &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 0.75).abs() < f32::EPSILON,
        "FULL frame on hidden snapped Pending reads exact target"
    );
    assert!(!phases.wants_frame_at(t0 + ms(32)));

    // 2. Cancel while hidden drops the entry with 0 frames.
    assert!(phases.lease().cancel_animation(child, 0));
    assert_eq!(phases.active_animations(), 0);

    // 3. MotionMode::Off toggled while an in-flight shot is hidden: 0 Props
    // while hidden, snapped end value on show (even after returning to Full).
    show_gate(&mut phases, gate, true);
    let t1 = t0 + ms(48);
    delta.reset();
    phases.frame_sampled(false, t1, &mut delta);
    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        0.4,
        ms(400),
        Curve::Linear,
    ));
    let t2 = t1 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    show_gate(&mut phases, gate, false);
    let runs_before_off = runs.load(Ordering::Relaxed);
    let t3 = t2 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    phases.set_motion_mode(MotionMode::Off);
    phases.set_motion_mode(MotionMode::Full);
    assert!(!phases.wants_frame_at(t3 + ms(16)));
    assert_eq!(runs.load(Ordering::Relaxed), runs_before_off);
    show_gate(&mut phases, gate, true);
    let t4 = t3 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t4, &mut delta);
    assert!(
        (opacity_of(&mut phases, child) - 0.4).abs() < f32::EPSILON,
        "snapped by MotionMode::Off while hidden -> lands on 0.4 on show"
    );
    assert_eq!(phases.active_animations(), 0);

    // 4. Entrance one-shot (F-622 ruling): show + stage in one turn plays.
    show_gate(&mut phases, gate, false);
    let t5 = t4 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t5, &mut delta);
    show_gate(&mut phases, gate, true);
    assert!(phases.lease().retarget_track(
        child,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        ms(400),
        Curve::Linear,
    ));
    let t6 = t5 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t6, &mut delta);
    let entrance = opacity_of(&mut phases, child);
    assert!(
        entrance > 0.0 && entrance < 0.1,
        "same-turn show + stage plays from lead ({entrance})"
    );
    assert!(phases.wants_frame_at(t6 + ms(16)));

    // 5. Hide and unmount while hidden: 0 leaked animations.
    show_gate(&mut phases, gate, false);
    let t7 = t6 + ms(16);
    delta.reset();
    phases.frame_sampled(false, t7, &mut delta);
    assert_eq!(phases.active_animations(), 1);
    phases.lease().unmount(gate).unwrap();
    assert_eq!(phases.active_animations(), 0);
}

/// F-622 (review finding 6): a hidden Essential shot beside a shown delayed
/// Decorative one: the deadline and the class are the shown one's alone.
/// Then cancel, unmount, a motion mode and a cover churn the hidden ones
/// under the tables' debug invariants.
#[test]
fn hidden_and_shown_oneshots_mix_in_the_demand_reads() {
    let ms = |n: u64| Duration::from_millis(n);
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let (gate, hidden) = gated_leaf(&mut phases, &runs);
    let shown = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(2),
                FixedBoxBody {
                    inner: AnimRowBody::new(Arc::clone(&runs)),
                    size: Size::new(80.0, 32.0),
                },
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let t0 = Instant::now();
    show_gate(&mut phases, gate, false);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    {
        let mut lease = phases.lease();
        assert!(lease.register_track(
            hidden,
            0,
            Activity::Essential,
            Track::new(0.0, 1.0, t0, ms(400), Curve::Linear),
        ));
        assert!(lease.register_track(
            shown,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0 + ms(100), ms(400), Curve::Linear),
        ));
    }
    assert_eq!(
        phases.next_anim_deadline(t0 + ms(10)),
        Some(t0 + ms(100)),
        "the shown delayed shot's start, not the hidden one's"
    );
    assert!(
        !phases.wants_frame_at(t0 + ms(10)),
        "only the hidden one is due"
    );
    assert_eq!(phases.pending_class_at(t0 + ms(10)), DemandClass::None);
    assert_eq!(
        phases.pending_class_at(t0 + ms(150)),
        DemandClass::Decorative,
        "the hidden Essential shot adds no class"
    );

    // Churn the hidden one: replace it in flight, cancel it, register again,
    // then a motion mode, a cover and an unmount (debug asserts hold the
    // counts).
    assert!(phases.lease().retarget_track(
        hidden,
        0,
        Activity::Essential,
        0.0,
        1.0,
        ms(400),
        Curve::Linear,
    ));
    assert!(phases.lease().cancel_animation(hidden, 0));
    assert!(phases.lease().register_track(
        hidden,
        1,
        Activity::Essential,
        Track::new(0.0, 1.0, t0, ms(400), Curve::Linear),
    ));
    phases.set_motion_mode(MotionMode::Off);
    phases.set_motion_mode(MotionMode::Full);
    phases.set_occluded(true);
    phases.set_occluded(false);
    assert!(
        !phases.wants_frame_at(t0 + ms(10)),
        "still only the hidden one is due"
    );
    phases.lease().unmount(gate).unwrap();
    assert_eq!(phases.active_animations(), 1, "the shown one stays");
}

#[test]
fn idle_timeout_deadline_surfaced_for_slow_or_static_loop() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs)),
            )
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    // Sub-perceptual static loop (next_change_after == None) with opt-in 5s timeout.
    let static_spec = LoopSpec::new(
        LoopWave::Cosine {
            from: 0.500,
            to: 0.5001,
        },
        Duration::from_secs(1),
        PerceptualQuantum::Color8Bit,
    );
    phases.set_ambient_idle_timeout(Some(Duration::from_secs(5)));
    phases.lease().register_loop(node, 2, t0, static_spec);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);

    // N11: even with no perceptual step, next_anim_deadline surfaces the hide deadline t0 + 5s!
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_secs(1)),
        Some(t0 + Duration::from_secs(5))
    );
    assert!(!phases.wants_frame_at(t0 + Duration::from_secs(1)));
    assert!(phases.wants_frame_at(t0 + Duration::from_secs(5)));
}

fn mount_anim_row(phases: &mut Phases, runs: &Arc<AtomicUsize>) -> NodeId {
    let mut lease = phases.lease();
    let root = lease.root();
    lease
        .mount(
            Some(root),
            At::End,
            anim_spec(1),
            AnimRowBody::new(Arc::clone(runs)),
        )
        .unwrap()
}

/// kui-core's `FIRST_FRAME_LEAD`: a stamped shot starts one 120 Hz period
/// before the frame that stamps it (`w-design` ruling 9).
const LEAD: Duration = Duration::from_nanos(8_333_333);

#[test]
fn staged_retarget_starts_at_the_frame_not_at_the_caller_time() {
    // Review N3: a retarget from an event carries no time; the next sampled
    // frame stamps it one period back, so that frame shows the first
    // period's step (council item 2), however late after the event it is.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = mount_anim_row(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t_event = Instant::now();
    assert!(phases.lease().retarget_track(
        node,
        0,
        Activity::Decorative,
        0.0,
        1.0,
        Duration::from_millis(100),
        Curve::Linear,
    ));
    assert!(phases.lease().retarget_spring(
        node,
        1,
        Activity::Essential,
        5.0,
        40.0,
        SpringConfig::SNAPPY,
    ));
    // Staged: demand is "now", for whatever time the host asks.
    assert_eq!(phases.active_animations(), 2);
    assert!(phases.wants_frame_at(t_event));
    assert_eq!(phases.pending_class_at(t_event), DemandClass::Essential);
    assert_eq!(phases.next_anim_deadline(t_event), Some(t_event));

    // The planned frame is two 120 Hz periods after the event.
    let t_frame = t_event + Duration::from_nanos(16_666_666);
    delta.reset();
    assert!(phases.frame_sampled(false, t_frame, &mut delta).shown);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(b.last_sample_time, Some(t_frame));
    let first = LEAD.as_secs_f32() / 0.1;
    assert!(
        (b.last_opacity - first).abs() < 1e-5,
        "the first frame shows one period of the track, not the old value \
         nor 16.7 ms of it: {}",
        b.last_opacity
    );
    let spring = Spring::new(5.0, 0.0, 40.0, t_frame - LEAD, SpringConfig::SNAPPY);
    assert_eq!((b.last_tx, b.last_vel), spring.sample(t_frame, 1.0));
    assert!(b.last_tx > 5.0, "the spring moved on the first frame too");

    // Half way through the track, measured from its start.
    let t_midway = t_frame - LEAD + Duration::from_millis(50);
    delta.reset();
    phases.frame_sampled(false, t_midway, &mut delta);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert!(
        (b.last_opacity - 0.5).abs() < 1e-5,
        "half way at frame + 50 ms: {}",
        b.last_opacity
    );
    let (op_half, tx_half, vel_half) = (b.last_opacity, b.last_tx, b.last_vel);
    assert!(tx_half > 5.0 && vel_half > 0.0);

    // A retarget of a running motion is seeded by it at the new start (C0
    // for the track, C1 for the spring): the frame one period later starts
    // from the values drawn at `t_midway` and shows one period of the new
    // motions.
    phases.lease().retarget_track(
        node,
        0,
        Activity::Decorative,
        0.0,
        0.0,
        Duration::from_millis(100),
        Curve::Linear,
    );
    phases
        .lease()
        .retarget_spring(node, 1, Activity::Essential, 0.0, 0.0, SpringConfig::SNAPPY);
    let t_retarget = t_midway + LEAD;
    delta.reset();
    phases.frame_sampled(false, t_retarget, &mut delta);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert!((b.last_opacity - op_half * (1.0 - first)).abs() < 1e-5);
    let back = Spring::new(tx_half, vel_half, 0.0, t_midway, SpringConfig::SNAPPY);
    let (tx, vel) = back.sample(t_retarget, 1.0);
    assert!((b.last_tx - tx).abs() < 1e-3 && (b.last_vel - vel).abs() < 1e-2);

    // Re-staging before any frame keeps one record and the latest target.
    for to in [0.3_f32, 0.6] {
        phases.lease().retarget_track(
            node,
            0,
            Activity::Decorative,
            0.0,
            to,
            Duration::from_millis(100),
            Curve::Linear,
        );
    }
    assert_eq!(phases.active_animations(), 2);
    let mut t = t_retarget + Duration::from_millis(16);
    for _ in 0..200 {
        if !phases.wants_frame_at(t) {
            break;
        }
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
        t += Duration::from_millis(16);
    }
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!((b.last_opacity, b.last_tx), (0.6, 0.0));
    assert_idle_at(&mut phases, &mut delta, t);
}

/// Review N2 (council item 5): a host supplies `delta.target.host_ns` on
/// every sampled frame or on none. A debug build stops at the first frame
/// that changes the mode: here supplied, then left 0, the order whose band
/// one-shots would never end.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "on every sampled frame or on none")
)]
fn sampled_frames_never_mix_a_supplied_and_a_derived_host_ns() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    for (k, host_ns) in [(0, 5_000_000_000_000), (1, 5_000_008_333_333), (2, 0)] {
        delta.reset();
        delta.target = PresentTime { host_ns };
        phases.frame_sampled(k == 0, t0 + LEAD * k, &mut delta);
    }
}

#[test]
fn covered_window_asks_no_frame_for_oneshots_and_settles_in_one_frame_back() {
    // Review S3: while occluded no one-shot asks for a frame or reports a
    // deadline; the first frame back settles what ended meanwhile.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = mount_anim_row(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    phases.lease().register_track(
        node,
        0,
        Activity::Essential,
        Track::new(0.0, 1.0, t0, Duration::from_millis(200), Curve::Linear),
    );
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    assert!(phases.wants_frame_at(t0 + Duration::from_millis(8)));

    phases.set_occluded(true);
    // A retarget from an event while covered: staged, lands on its end.
    assert!(phases.lease().retarget_track(
        node,
        1,
        Activity::Essential,
        0.0,
        20.0,
        Duration::from_millis(300),
        Curve::Linear,
    ));
    for ms in [8_u64, 100, 500, 9_000] {
        let t = t0 + Duration::from_millis(ms);
        assert!(
            !phases.wants_frame_at(t),
            "covered window asked at +{ms} ms"
        );
        assert_eq!(phases.pending_class_at(t), DemandClass::None);
        assert_eq!(phases.next_anim_deadline(t), None);
    }
    assert!(!phases.wants_frame());
    assert_eq!(phases.active_animations(), 2);

    // Uncover 10 s later: one frame, every one-shot at its end, then idle.
    let t_back = t0 + Duration::from_secs(10);
    let runs_before = runs.load(Ordering::Relaxed);
    phases.set_occluded(false);
    assert!(phases.wants_frame_at(t_back));
    assert_eq!(phases.next_anim_deadline(t_back), Some(t_back));
    delta.reset();
    assert!(phases.frame_sampled(false, t_back, &mut delta).shown);
    assert_eq!(runs.load(Ordering::Relaxed), runs_before + 1);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!((b.last_opacity, b.last_tx), (1.0, 20.0));
    assert_idle_at(&mut phases, &mut delta, t_back + Duration::from_millis(16));
}

#[test]
fn an_unsampled_frame_lands_staged_retargets_at_their_end() {
    // Review N3 on an untimed host: `Phases::frame` carries no sample time,
    // so `prepare_props` lands every staged retarget snapped at its end; that
    // frame's `Props` writes the end values and the shots retire in it.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = mount_anim_row(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    assert!(phases.lease().retarget_track(
        node,
        0,
        Activity::Decorative,
        0.0,
        0.75,
        Duration::from_millis(200),
        Curve::Linear,
    ));
    assert!(phases.lease().retarget_spring(
        node,
        1,
        Activity::Essential,
        0.0,
        12.0,
        SpringConfig::SNAPPY,
    ));
    assert_eq!(phases.active_animations(), 2);
    assert!(phases.wants_frame());

    let runs_before = runs.load(Ordering::Relaxed);
    delta.reset();
    assert!(phases.frame(false, &mut delta).shown);
    assert_eq!(runs.load(Ordering::Relaxed), runs_before + 1);
    let b = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!((b.last_opacity, b.last_tx, b.last_vel), (0.75, 12.0, 0.0));
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
}

#[test]
fn scale_change_resolves_every_loop_step() {
    // Review S2: a loop not due is skipped, so a scale change (the quantum
    // depends on it) re-solves every running loop on the next frame.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let runs = Arc::new(AtomicUsize::new(0));
    let node = mount_anim_row(&mut phases, &runs);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let t0 = Instant::now();
    let spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.0, to: 1.0 },
        Duration::from_secs(2),
        PerceptualQuantum::QuarterDevicePx,
    );
    phases.lease().register_loop(node, 2, t0, spec);
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    let due_1x = phases.next_anim_deadline(t0).unwrap();
    let t = t0 + (due_1x - t0) / 4;
    assert!(!phases.wants_frame_at(t));

    phases.set_viewport(640, 480, 2.0);
    assert!(phases.wants_frame_at(t));
    let before = runs.load(Ordering::Relaxed);
    delta.reset();
    phases.frame_sampled(false, t, &mut delta);
    assert_eq!(runs.load(Ordering::Relaxed), before + 1);
    let due_2x = phases.next_anim_deadline(t).unwrap();
    assert_eq!(
        due_2x - t0,
        spec.next_change_after(t - t0, 2.0).unwrap() + (t - t0),
        "re-solved at the new scale from the frame's time"
    );
    assert!(due_2x < due_1x, "a finer quantum steps sooner");
}

/// `Unrooted::set_motion_cap` (F-414b): an OS cap set before setup holds for
/// the setup's lease, so no app call made in setup lifts it, and lifting the
/// cap later restores the app's request.
#[test]
fn a_motion_cap_set_before_setup_holds_through_the_setup_lease() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_motion_cap(MotionMode::Off);
    let mut lease = unrooted.lease();
    assert_eq!(lease.motion_mode(), MotionMode::Off, "setup reads the cap");
    lease.set_motion_mode(MotionMode::Full);
    assert_eq!(
        lease.motion_mode(),
        MotionMode::Off,
        "a setup call cannot lift the OS cap"
    );
    let mut phases = unrooted.root(());
    assert_eq!(phases.motion_mode(), MotionMode::Off);
    assert_eq!(phases.motion_cap(), MotionMode::Off);
    assert_eq!(phases.app_motion_mode(), MotionMode::Full);
    phases.set_motion_cap(MotionMode::Full);
    assert_eq!(
        phases.motion_mode(),
        MotionMode::Full,
        "lifting the cap restores the app's request"
    );
}
