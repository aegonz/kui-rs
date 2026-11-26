//! Integration & zero-allocation proofs for `S-anim` (`kui_core::anim` +
//! `Phases::frame_sampled`, `PropsCx::sample_time`, `MotionMode`, 30 s ambient
//! idle timeout, and unmount cleanup).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui_core::anim::{
    Activity, Curve, DEFAULT_AMBIENT_CADENCE, DEFAULT_AMBIENT_IDLE_TIMEOUT, MotionMode, Spring,
    SpringConfig, Track,
};
use kui_core::cells::Local;
use kui_core::input::{Input, Pending, Point, Stamp};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, DemandClass, MEASURE, PAINT, PLACE, PROPS, Phases, PropsCx, Rd,
    StateId, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, RowIndex, RowKind, RowLocal};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

const REST_OPACITY: f32 = 0.25;

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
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
        if let Some(elapsed) = cx.ambient_elapsed(2) {
            self.last_ambient_active = true;
            let phase = (elapsed.as_secs_f32() * std::f32::consts::TAU).sin() * 0.5 + 0.5;
            self.last_ambient_opacity = phase;
            if let Some(row0) = cx.row(0) {
                let mut row = RowLocal::new(parent, RowKind::Affine);
                row.opacity = phase;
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

    // Plain `frame()` leaves `PropsCx::sample_time() == None`.
    phases.frame(true, &mut delta);
    assert_eq!(
        phases.body::<AnimRowBody>(node).unwrap().last_sample_time,
        None
    );

    let t0 = Instant::now();
    // Register Decorative Track (0 -> 1 over 200ms) and Essential Spring (0 -> 100).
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

    // Step at t0: runs ONLY Props (0 Build/Measure/Place/Paint).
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

    // Mid-flight sample at t0 + 80ms, then retarget BOTH without discontinuity!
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
            t_mid,
            Duration::from_millis(120),
            Curve::EaseInOut,
        );
        lease.retarget_spring(
            node,
            1,
            Activity::Essential,
            0.0,
            20.0,
            t_mid,
            SpringConfig::SNAPPY,
        );
    }

    // Immediate sample at t_mid must preserve exact C0 (Track) and C1 (Spring)!
    delta.reset();
    phases.frame_sampled(false, t_mid, &mut delta);
    let b_retarget = phases.body::<AnimRowBody>(node).unwrap();
    assert!((b_retarget.last_opacity - op_mid).abs() < 1e-5);
    assert!((b_retarget.last_tx - pos_mid).abs() < 1e-4);
    assert!((b_retarget.last_vel - vel_mid).abs() < 1e-3);

    // Step forward at 60 Hz until both settle (track at +120ms, spring in <1.5s).
    let mut t = t_mid;
    for _ in 0..120 {
        t += Duration::from_millis(16);
        if !phases.wants_frame_at(t) {
            break;
        }
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
    }

    // Settled: exact end values written, 0 active animations, 0 idle frames!
    let b_end = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(b_end.last_opacity, 0.2);
    assert_eq!(b_end.last_tx, 20.0);
    assert_eq!(b_end.last_vel, 0.0);
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame_at(t + Duration::from_millis(16)));
    assert_eq!(
        phases.pending_class_at(t + Duration::from_millis(16)),
        DemandClass::None
    );
    assert_eq!(
        phases.next_anim_deadline(t + Duration::from_millis(16)),
        None
    );

    delta.reset();
    let before_idle = phases.visits();
    let idle_frame = phases.frame_sampled(false, t + Duration::from_millis(32), &mut delta);
    assert!(!idle_frame.shown);
    assert_eq!(lane_counts(&phases, before_idle), [0, 0, 0, 0, 0]);
}

#[test]
fn motion_mode_full_calm_and_off_control_oneshots_and_ambient() {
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
    // 1. Full mode: Ambient plays and demands DemandClass::Ambient.
    assert_eq!(phases.motion_mode(), MotionMode::Full);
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
    assert!(phases.wants_frame_at(t0 + Duration::from_millis(40)));

    // 2. Calm mode: suppresses Ambient (writes rest state ONCE, then 0 frames!),
    //    while Decorative one-shots still play normally.
    phases.set_motion_mode(MotionMode::Calm);
    assert!(phases.wants_frame_at(t0 + Duration::from_millis(40)));
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(40), &mut delta);
    let b_calm = phases.body::<AnimRowBody>(node).unwrap();
    assert!(!b_calm.last_ambient_active);
    assert_eq!(b_calm.last_ambient_opacity, REST_OPACITY);
    // After rest write, Calm asks for zero frames for Ambient!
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

    // 3. Off mode: snaps live one-shot immediately to exact end value on ONE
    //    Props pass, then drops it so idle draws 0 frames!
    phases.set_motion_mode(MotionMode::Off);
    delta.reset();
    phases.frame_sampled(false, t1 + Duration::from_millis(60), &mut delta);
    assert_eq!(phases.body::<AnimRowBody>(node).unwrap().last_opacity, 1.0);
    assert!(!phases.wants_frame_at(t1 + Duration::from_millis(76)));
    assert_eq!(
        phases.pending_class_at(t1 + Duration::from_millis(76)),
        DemandClass::None
    );

    // Registering a new Track + Spring under MotionMode::Off snaps immediately!
    let t2 = t1 + Duration::from_millis(100);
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
    phases.frame_sampled(false, t2, &mut delta);
    let b_off = phases.body::<AnimRowBody>(node).unwrap();
    assert_eq!(b_off.last_opacity, 0.75);
    assert_eq!(b_off.last_tx, 42.0);
    assert!(!phases.wants_frame_at(t2 + Duration::from_millis(16)));
    assert_eq!(
        phases.pending_class_at(t2 + Duration::from_millis(16)),
        DemandClass::None
    );
}

#[test]
fn ambient_30s_idle_timeout_cadence_cap_and_non_synthetic_input_recovery() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    assert_eq!(phases.ambient_idle_timeout(), DEFAULT_AMBIENT_IDLE_TIMEOUT);
    assert_eq!(phases.ambient_cadence(), DEFAULT_AMBIENT_CADENCE);

    let runs_a = Arc::new(AtomicUsize::new(0));
    let runs_b = Arc::new(AtomicUsize::new(0));
    let (node_a, node_b) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let a = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(1),
                AnimRowBody::new(Arc::clone(&runs_a)),
            )
            .unwrap();
        let b = lease
            .mount(
                Some(root),
                At::End,
                anim_spec(2),
                AnimRowBody::new(Arc::clone(&runs_b)),
            )
            .unwrap();
        (a, b)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    runs_a.store(0, Ordering::Relaxed);
    runs_b.store(0, Ordering::Relaxed);

    let t0 = Instant::now();
    {
        let mut lease = phases.lease();
        lease.register_ambient(node_a, 2, t0);
        lease.register_ambient(node_b, 2, t0);
    }

    // 1. High-rate 165 Hz frames over 100 ms (~16 frames at 6 ms):
    //    Ambient must stay capped to ~30 fps (<= 4 fires in 100 ms) and BOTH
    //    ambient nodes share one clock (identical fire counts).
    for step in 0..17_u64 {
        let t = t0 + Duration::from_millis(step * 6);
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
    }
    let fires_a = runs_a.load(Ordering::Relaxed);
    let fires_b = runs_b.load(Ordering::Relaxed);
    assert_eq!(fires_a, fires_b, "ambient nodes share one window clock");
    assert!(
        (3..=4).contains(&fires_a),
        "165 Hz frames must not oversample 30 fps ambient: got {fires_a} fires in 100 ms"
    );

    // 2. Just before 30 s idle timeout: still active.
    let t_before = t0 + Duration::from_secs(29) + Duration::from_millis(900);
    assert!(phases.wants_frame_at(t_before));
    assert_eq!(phases.pending_class_at(t_before), DemandClass::Ambient);
    delta.reset();
    phases.frame_sampled(false, t_before, &mut delta);
    assert!(
        phases
            .body::<AnimRowBody>(node_a)
            .unwrap()
            .last_ambient_active
    );

    // 3. At 30 s idle timeout: writes rest state ONCE, then goes completely dark!
    let t_timeout = t0 + Duration::from_secs(30);
    assert!(phases.wants_frame_at(t_timeout));
    delta.reset();
    phases.frame_sampled(false, t_timeout, &mut delta);
    assert!(
        !phases
            .body::<AnimRowBody>(node_a)
            .unwrap()
            .last_ambient_active
    );
    assert_eq!(
        phases
            .body::<AnimRowBody>(node_a)
            .unwrap()
            .last_ambient_opacity,
        REST_OPACITY
    );

    // Window is now completely dark: 0 wakes, 0 frames, 0 Props!
    let t_dark = t0 + Duration::from_secs(35);
    assert!(!phases.wants_frame_at(t_dark));
    assert_eq!(phases.pending_class_at(t_dark), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_dark), None);
    delta.reset();
    let before_dark = phases.visits();
    let dark_frame = phases.frame_sampled(false, t_dark, &mut delta);
    assert!(!dark_frame.shown);
    assert_eq!(lane_counts(&phases, before_dark), [0, 0, 0, 0, 0]);

    // 4-6. Synthetic inputs ignore timeout; real user input resumes; custom timeout pauses.
    assert_ambient_idle_recovery(&mut phases, &mut delta, node_a, t0);
}

fn assert_ambient_idle_recovery(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    node_a: NodeId,
    t0: Instant,
) {
    // 4. Passive/synthetic inputs (Leave, Cancel, Blur) do NOT wake ambient!
    let mut pending = Pending::new();
    let t_synth = t0 + Duration::from_secs(36);
    pending.push(Input::Leave {
        stamp: Stamp::at(t_synth),
    });
    pending.push(Input::Cancel {
        stamp: Stamp::at(t_synth),
    });
    pending.push(Input::Blur {
        stamp: Stamp::at(t_synth),
    });
    phases.dispatch(&mut pending, t_synth);
    assert!(
        !phases.wants_frame_at(t_synth),
        "synthetic Leave/Cancel/Blur must not reset ambient idle timeout"
    );
    assert_eq!(phases.pending_class_at(t_synth), DemandClass::None);

    // 5. Real user input resets idle timer and resumes ambient immediately!
    let t_wake = t0 + Duration::from_secs(40);
    pending.push(Input::Move {
        at: Point::new(50.0, 50.0),
        stamp: Stamp::at(t_wake),
    });
    phases.dispatch(&mut pending, t_wake);
    assert_eq!(phases.last_user_input(), Some(t_wake));
    assert!(phases.wants_frame_at(t_wake));
    assert_eq!(phases.pending_class_at(t_wake), DemandClass::Ambient);
    delta.reset();
    phases.frame_sampled(false, t_wake, delta);
    assert!(
        phases
            .body::<AnimRowBody>(node_a)
            .unwrap()
            .last_ambient_active
    );

    // 6. Custom idle timeout (5 s) pauses cleanly after 5 s from t_wake.
    phases.set_ambient_idle_timeout(Duration::from_secs(5));
    let t_custom = t_wake + Duration::from_secs(5);
    delta.reset();
    phases.frame_sampled(false, t_custom, delta);
    assert!(
        !phases
            .body::<AnimRowBody>(node_a)
            .unwrap()
            .last_ambient_active
    );
    assert!(!phases.wants_frame_at(t_custom + Duration::from_secs(1)));
}

#[test]
fn pre_ambient_user_input_seeds_idle_timeout_and_last_user_input() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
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

    let t0 = Instant::now();
    // User input arrives while zero ambient animations are registered.
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(10.0, 10.0),
        stamp: Stamp::at(t0),
    });
    phases.dispatch(&mut pending, t0);
    assert_eq!(phases.last_user_input(), Some(t0));

    // Register ambient 35 s later with no intervening user activity: idle
    // timeout (30 s) must seed from t0 and pause immediately after 1 rest write.
    let t_later = t0 + Duration::from_secs(35);
    phases.lease().register_ambient(node, 2, t_later);
    assert!(phases.wants_frame_at(t_later));
    delta.reset();
    phases.frame_sampled(false, t_later, &mut delta);
    assert!(
        !phases
            .body::<AnimRowBody>(node)
            .unwrap()
            .last_ambient_active
    );
    assert!(!phases.wants_frame_at(t_later + Duration::from_millis(50)));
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
fn unmount_drops_oneshot_and_ambient_registrations_with_zero_zombie_wakes() {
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

    // 1. Lease::unmount(parent_a) drops both its Track and Spring immediately.
    phases.lease().unmount(parent_a).unwrap();
    assert_eq!(phases.active_animations(), 3);

    // 2. Lease::unmount(child_b) drops BOTH child_b AND subtree grandchild_c!
    phases.lease().unmount(child_b).unwrap();
    assert_eq!(phases.active_animations(), 1);

    // 3. BuildCx::unmount via state edit drops build_child during Build!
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

    // Subsequent frames produce 0 visits, 0 shows (no zombie wakes!).
    delta.reset();
    let before = phases.visits();
    let f = phases.frame_sampled(false, t0 + Duration::from_millis(100), &mut delta);
    assert!(!f.shown);
    assert_eq!(lane_counts(&phases, before), [0, 0, 0, 0, 0]);
}

#[test]
fn steady_animating_frames_allocate_nothing() {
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
    let mut pending = Pending::new();
    let mut t = Instant::now();
    phases.frame_sampled(true, t, &mut delta);

    // Warm up tracks, springs, retargeting, ambient sampling, and input dispatch.
    {
        let mut lease = phases.lease();
        lease.register_ambient(node, 2, t);
        lease.register_track(
            node,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t, Duration::from_millis(400), Curve::EaseOut),
        );
        lease.register_spring(
            node,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 100.0, t, SpringConfig::SNAPPY),
        );
    }
    for _ in 0..10 {
        t += Duration::from_millis(16);
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
    }

    // Measure 200 steady animating frames including mid-flight retargets & user input.
    let (allocs, ()) = allocations(|| {
        for step in 0..200_u32 {
            t += Duration::from_millis(16);
            if step % 25 == 0 {
                let mut lease = phases.lease();
                let target = if (step / 25) % 2 == 0 { 0.0 } else { 1.0 };
                lease.retarget_track(
                    node,
                    0,
                    Activity::Decorative,
                    0.0,
                    target,
                    t,
                    Duration::from_millis(300),
                    Curve::EaseInOut,
                );
                lease.retarget_spring(
                    node,
                    1,
                    Activity::Essential,
                    0.0,
                    target * 120.0,
                    t,
                    SpringConfig::GENTLE,
                );
            }
            if step % 40 == 0 {
                pending.push(Input::Move {
                    at: Point::new(20.0, 20.0),
                    stamp: Stamp::at(t),
                });
                phases.dispatch(&mut pending, t);
            }
            delta.reset();
            let _ = phases.frame_sampled(false, t, &mut delta);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady closed-form animating frames must allocate 0 heap blocks"
    );
}
