//! Integration & zero-allocation proofs for `WFX1a` (`kui_core::band`
//! overlay-band emitter table, single-clock core-stamped starts from
//! `FrameDelta::target.host_ns`, unsampled `Phases::frame()` retire, `O(band)`
//! unmount, `Lease`/`ActionCx`/`PropsCx` open looping, no 64-slot loop cap,
//! 64 finite one-shot eviction, 4,096-particle budget, occlusion stop/resume,
//! perceptual-step loop wakes, `MotionMode` + `set_motion_cap`, and zero
//! steady-frame allocations).

#[allow(
    dead_code,
    reason = "a feature set that compiles out a size bound leaves its constant unread"
)]
#[path = "support/phases_size.rs"]
mod phases_size;

use std::time::{Duration, Instant};

use kui_core::anim::{
    Activity, Curve, DEFAULT_AMBIENT_IDLE_TIMEOUT, MotionMode, Spring, SpringConfig, Track,
};
use kui_core::band::{MAX_ONESHOT_LIFE_MS, MAX_WINDOW_EMITTERS, MAX_WINDOW_PARTICLES};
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
use kui_records::{
    BurstSpec, DeltaCapacity, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape, FrameDelta,
    KindId, Layer, PresentTime, RingSpec, RowIndex, RowKind, RowLocal, SegmentId,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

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

/// A burst; `life_ms == 0` makes it a loop (`EmitterRec::looping`, the
/// only way to loop since R4-4 M2).
fn burst_rec(life_ms: u16, count: u16, seed: u32) -> EmitterRec {
    // Deliberately pass a sentinel caller `start_ns` to prove core ignores it
    // and stamps `start_time_ns` from `delta.target.host_ns` at publish!
    let rec = EmitterRec::burst(BurstSpec {
        anchor: [24.0, 32.0],
        count,
        speed: [40.0, 120.0],
        cone: [0.0, std::f32::consts::TAU],
        gravity: 180.0,
        drag: 2.0,
        size: [5.0, 1.0],
        fade: EmitterCurve::EaseOut,
        seed,
        palette_slot: 7,
        blend: EmitterBlend::Add,
        shape: EmitterShape::Spark,
        start_ns: 0xDEAD_BEEF_CAFE_BABE,
        life_ms,
        row: RowIndex::ZERO,
    });
    if life_ms == 0 { rec.looping() } else { rec }
}

/// A ring; `life_ms == 0` makes it a loop, as [`burst_rec`].
fn ring_rec(life_ms: u16, palette_slot: u16) -> EmitterRec {
    let rec = EmitterRec::ring(RingSpec {
        anchor: [60.0, 48.0],
        from_r: 4.0,
        to_r: 32.0,
        width: [3.0, 0.5],
        ease: EmitterCurve::EaseOut,
        fade: EmitterCurve::Linear,
        palette_slot,
        blend: EmitterBlend::Over,
        start_ns: 0x1234_5678_9ABC_DEF0,
        life_ms,
        row: RowIndex::ZERO,
    });
    if life_ms == 0 { rec.looping() } else { rec }
}

fn stamped(mut rec: EmitterRec, host_ns: u64) -> EmitterRec {
    rec.set_start_time_ns(host_ns);
    rec
}

fn step_frame(
    phases: &mut Phases,
    full: bool,
    at: Instant,
    host_ns: u64,
    delta: &mut FrameDelta,
) -> kui_core::phase::Frame {
    delta.reset();
    delta.target = PresentTime { host_ns };
    phases.frame_sampled(full, at, delta)
}

fn band_records_in(delta: &FrameDelta, seg_id: SegmentId) -> Option<Vec<EmitterRec>> {
    let seg = delta.segments().iter().find(|s| s.id == seg_id)?;
    assert_eq!(seg.layer, Layer::Overlay);
    assert_eq!(seg.order_key, u64::MAX);
    let mut out = Vec::new();
    for run in delta.runs_of(seg) {
        assert_eq!(run.kind, KindId::Emitter);
        let recs = delta
            .run_records::<EmitterRec>(run)
            .expect("emitter run records");
        out.extend_from_slice(recs);
    }
    Some(out)
}

#[test]
fn oneshot_core_stamped_start_zero_intermediate_writes_and_clean_expiry() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let child = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    delta.reset();
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.band_segment_id(), None);

    let t0 = Instant::now();
    let ns0 = 10_000_000_000_u64;
    let rec = burst_rec(200, 16, 42);
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        assert!(band.play(child, 0, rec));
        let st = band.stats();
        assert_eq!((st.live_emitters, st.live_particles), (1, 16));
        assert_eq!((st.evicted_oneshots, st.skipped_over_budget), (0, 0));
    }
    let seg_id = phases
        .band_segment_id()
        .expect("segment allocated lazily on first play");
    assert_eq!(phases.nodes().len(), 2);
    assert_ne!(seg_id.index(), child.index());
    assert_ne!(seg_id.index(), phases.root().index());

    // First sampled frame arrives late (+500 ms): core stamps start_time_ns = ns_first
    // on publish (never expiring prematurely before first draw!).
    let t_first = t0 + Duration::from_millis(500);
    let ns_first = ns0 + 500_000_000;
    let v_before = phases.visits();
    let f1 = step_frame(&mut phases, false, t_first, ns_first, &mut delta);
    assert!(f1.shown);
    assert_eq!(lane_counts(&phases, v_before), [0, 0, 0, 0, 0]);
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(rec, ns_first)][..])
    );

    // Intermediate frames 1..=12 (16ms..192ms): ZERO FrameDelta writes, O(1) earliest_end_ns!
    for step in 1..=12_u64 {
        let t = t_first + Duration::from_millis(step * 16);
        let ns = ns_first + step * 16_000_000;
        assert!(phases.wants_frame_at(t), "alive at step {step}");
        assert_eq!(phases.pending_class_at(t), DemandClass::Decorative);
        assert_eq!(phases.next_anim_deadline(t), Some(t));

        let v = phases.visits();
        let f = step_frame(&mut phases, false, t, ns, &mut delta);
        assert!(!f.shown, "intermediate frame {step} writes no delta");
        assert!(delta.is_empty());
        assert_eq!(lane_counts(&phases, v), [0, 0, 0, 0, 0]);
        assert_eq!(phases.band_stats().live_emitters, 1);
    }

    // Expiry frame at +200ms: prunes one-shot and removes segment once.
    let t_end = t_first + Duration::from_millis(200);
    let ns_end = ns_first + 200_000_000;
    let f_end = step_frame(&mut phases, false, t_end, ns_end, &mut delta);
    assert!(f_end.shown);
    assert!(delta.segments().is_empty());
    assert_eq!(delta.removed(), &[seg_id]);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(phases.band_stats().live_particles, 0);

    // Post-expiry: completely dark.
    let t_after = t_end + Duration::from_millis(16);
    assert!(!phases.wants_frame_at(t_after));
    assert_eq!(phases.pending_class_at(t_after), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_after), None);
}

#[test]
fn unsampled_frame_retires_band_and_anim_oneshots_without_wedging() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let child = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    delta.reset();

    let t0 = Instant::now();
    // Case A: live AnimTable Track + Spring AND live Band one-shot, then unsampled frame()!
    {
        let mut lease = phases.lease();
        assert!(lease.register_track(
            child,
            0,
            Activity::Decorative,
            Track::new(0.0, 1.0, t0, Duration::from_millis(300), Curve::EaseOut),
        ));
        assert!(lease.register_spring(
            child,
            1,
            Activity::Essential,
            Spring::new(0.0, 0.0, 50.0, t0, SpringConfig::SNAPPY),
        ));
        assert!(lease.band().play(child, 0, burst_rec(400, 16, 7)));
    }
    assert!(phases.wants_frame());
    assert_eq!(phases.active_animations(), 2);
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Unsampled frame() with delta.target.host_ns == 0 retires BOTH tables cleanly!
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(phases.band_stats().live_particles, 0);
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t0), None);

    // Case B: publish band one-shot on a timed frame, then call unsampled frame() ->
    // MUST remove the published GPU segment and clear wants_frame()!
    assert!(phases.lease().band().play(child, 0, burst_rec(500, 12, 8)));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, 5_000_000_000, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);

    delta.reset();
    let f_untimed = phases.frame(false, &mut delta);
    assert!(f_untimed.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
}

#[test]
fn restart_retire_stale_reused_generation_and_policy_refusals() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (a, b) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let a = lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap();
        let b = lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(2)), ())
            .unwrap();
        (a, b)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    delta.reset();

    let t0 = Instant::now();
    let ns0 = 5_000_000_000_u64;
    let r1 = burst_rec(200, 12, 101);
    assert!(phases.lease().band().play(a, 0, r1));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(r1, ns0)][..])
    );

    // Re-trigger same (a, 0) at +50ms: replaces in place and gets fresh start_time_ns!
    let t50 = t0 + Duration::from_millis(50);
    let ns_restart = ns0 + 50_000_000;
    let r2 = burst_rec(200, 24, 202);
    assert!(phases.lease().band().play(a, 0, r2));
    assert_eq!(phases.band_stats().live_emitters, 1);
    assert_eq!(phases.band_stats().live_particles, 24);
    step_frame(&mut phases, false, t50, ns_restart, &mut delta);
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(r2, ns_restart)][..])
    );

    // Alive at +200ms (expires at +250ms under r2).
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(200),
        ns0 + 200_000_000,
        &mut delta,
    );
    assert!(delta.is_empty());
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Retire single slot & retire_owner.
    let r3 = ring_rec(500, 3);
    let rb = ring_rec(MAX_ONESHOT_LIFE_MS, 4);
    assert!(phases.lease().band().play(a, 1, r3));
    assert!(phases.lease().band().play(b, 0, rb));
    assert!(phases.lease().band().retire(a, 1));
    assert!(!phases.lease().band().retire(a, 1));
    assert_eq!(phases.lease().band().retire_owner(a), 1);

    // Policy refusals (NONE increment skipped_over_budget):
    // 1. Invalid EmitterKind
    let bad_kind = EmitterRec {
        flags: 0b11 << 8,
        ..EmitterRec::default()
    };
    assert!(!phases.lease().band().play(b, 2, bad_kind));
    // 2. Zero particle count (`count: 0 -> 0` instances)
    let mut zero_count = burst_rec(200, 8, 99);
    zero_count.timing &= !(0xFF << 16);
    assert_eq!(zero_count.draw_instances(), 0);
    assert!(!phases.lease().band().play(b, 2, zero_count));
    // 3. Finite life_ms > MAX_ONESHOT_LIFE_MS (1,200 ms)
    assert!(
        !phases
            .lease()
            .band()
            .play(b, 2, burst_rec(MAX_ONESHOT_LIFE_MS + 1, 8, 99))
    );
    // 4. Stale / unmounted owner AND recycled slot index with bumped generation!
    let idx_a = a.index();
    phases.lease().unmount(a).unwrap();
    assert!(!phases.lease().band().play(a, 0, r1));
    let c = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(3)), ())
            .unwrap()
    };
    assert_eq!(c.index(), idx_a, "slot index recycled");
    assert_ne!(c, a, "generation bumped");
    assert!(
        !phases.lease().band().play(a, 0, r1),
        "stale id still refused"
    );
    assert!(
        phases.lease().band().play(c, 0, r1),
        "new occupant accepted"
    );
    assert_eq!(phases.band_stats().skipped_over_budget, 0);
}

kui_core::state! {
    struct PropsBandState {
        mode: Local<u8>,
    }
}

struct PropsBandBody {
    st: StateId<PropsBandState>,
}

impl Body for PropsBandBody {
    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        match *rd.local(&rd.state(self.st).mode) {
            1 => {
                assert!(cx.play_band(0, ring_rec(0, 11)));
            }
            2 => {
                assert!(cx.play_band(1, burst_rec(200, 8, 55)));
            }
            3 => {
                assert!(cx.retire_band(0));
            }
            4 => {
                assert!(cx.retire_own_band() >= 1);
            }
            _ => {}
        }
    }
}

#[test]
fn action_cx_and_props_cx_play_and_retire_oneshots_and_loops() {
    fn play_act(
        cx: &mut ActionCx<'_>,
        _st: StateId<PropsBandState>,
        (owner, slot, rec): (NodeId, u8, EmitterRec),
        (): (),
    ) {
        assert!(cx.band().play(owner, slot, rec));
    }
    fn retire_act(cx: &mut ActionCx<'_>, _st: StateId<PropsBandState>, owner: NodeId, slot: u8) {
        assert!(cx.band().retire(owner, slot));
    }

    let mut phases = Phases::new(Config::default(), || {}, ());
    let (owner, st) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| PropsBandState { mode: cx.local(0) });
        let owner = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                PropsBandBody { st },
            )
            .unwrap();
        (owner, st)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    // 1. Play looping ring from Body::props (PropsCx::play_band) on an initially
    //    empty band table -> publishes in the VERY SAME frame!
    let t0 = Instant::now();
    let ns0 = 2_000_000_000_u64;
    phases.lease().update(st, |s, m| s.mode.set(m, 1));
    let f1 = step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert!(f1.shown);
    let seg_id = phases.band_segment_id().unwrap();
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(ring_rec(0, 11), ns0)][..])
    );

    // 2. Play finite burst from PropsCx::play_band + retire loop from PropsCx::retire_band.
    phases.lease().update(st, |s, m| s.mode.set(m, 2));
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(16),
        ns0 + 16_000_000,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 2);

    phases.lease().update(st, |s, m| s.mode.set(m, 3));
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(32),
        ns0 + 32_000_000,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 1);

    phases.lease().update(st, |s, m| s.mode.set(m, 4));
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(48),
        ns0 + 48_000_000,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(delta.removed(), &[seg_id]);

    // 3. Play & retire via ActionCx::band().
    let rec = burst_rec(300, 8, 77);
    let fire_play = Action::new(st, (owner, 3u8, rec), play_act);
    let fire_retire = Action::new(st, owner, retire_act);
    phases.lease().fire(&fire_play, ());
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(64),
        ns0 + 64_000_000,
        &mut delta,
    );
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(rec, ns0 + 64_000_000)][..])
    );
    phases.lease().fire(&fire_retire, 3u8);
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(80),
        ns0 + 80_000_000,
        &mut delta,
    );
    assert_eq!(delta.removed(), &[seg_id]);
}

/// Review P1 (WFX1a council item 7): with no band yet, a host that leaves
/// `host_ns` 0 gets none derived at the frame's start, so a burst first
/// played in that frame's Props derives it when the band publishes: it is
/// stamped and lives on, never retired as if the frame were unsampled.
#[test]
fn a_burst_first_played_in_props_on_a_derived_clock_is_stamped_and_lives() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| PropsBandState { mode: cx.local(0) });
        let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        lease
            .mount(Some(root), At::End, spec, PropsBandBody { st })
            .unwrap();
        st
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    phases.lease().update(st, |s, m| s.mode.set(m, 2));
    delta.reset();
    assert!(
        phases
            .frame_sampled(false, Instant::now(), &mut delta)
            .shown
    );
    assert_ne!(delta.target.host_ns, 0, "the band's publish derived it");
    assert_eq!(phases.band_stats().live_emitters, 1, "the burst lives");
}

#[test]
fn oneshot_64_slot_eviction_unlimited_looping_slots_and_4096_particle_budget() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;

    // 1. Fill all 64 finite one-shot slots (64 x 64 = 4,096 particles).
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        for i in 0..MAX_WINDOW_EMITTERS {
            assert!(band.play(owner, i as u8, burst_rec(400, 64, (i + 1) as u32)));
        }
        assert_eq!(band.stats().live_emitters, MAX_WINDOW_EMITTERS);
        assert_eq!(band.stats().live_particles, MAX_WINDOW_PARTICLES);
        // 65th and 66th evict oldest one-shots (seeds 1 and 2).
        assert!(band.play(owner, 64, burst_rec(400, 64, 65)));
        assert!(band.play(owner, 65, burst_rec(400, 64, 66)));
        assert_eq!(band.stats().evicted_oneshots, 2);
        assert_eq!(band.stats().skipped_over_budget, 0);
    }
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(recs.len(), MAX_WINDOW_EMITTERS);
    let seeds: Vec<u32> = recs.iter().map(|r| r.seed).collect();
    assert!(!seeds.contains(&1) && !seeds.contains(&2));
    assert_eq!((seeds[0], seeds[62], seeds[63]), (3, 65, 66));

    // 2. Owner 10:01 EST: NO 64-slot policy cap on looping emitters — register 80
    //    looping rings (80 > 64, 80 particles <= 4,096), verify publish & replay!
    assert_eq!(phases.lease().band().retire_owner(owner), 64);
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        for i in 0..80_u8 {
            assert!(band.play(owner, i, ring_rec(0, u16::from(i) + 1)));
        }
        assert_eq!(band.stats().live_emitters, 80);
        assert_eq!(band.stats().live_particles, 80);
        assert_eq!(band.stats().skipped_over_budget, 0);
    }
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(16),
        ns0 + 16_000_000,
        &mut delta,
    );
    let published_80 = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(published_80.len(), 80);

    let mut replay_delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_delta);
    assert_eq!(band_records_in(&replay_delta, seg_id), Some(published_80));

    // 3. Real 4,096-particle GPU budget check (including in-place replace).
    assert_eq!(phases.lease().band().retire_owner(owner), 80);
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        for i in 0..63_u8 {
            assert!(band.play(owner, i, burst_rec(0, 64, u32::from(i) + 1)));
        }
        assert!(band.play(owner, 63, burst_rec(0, 48, 64)));
        assert_eq!(band.stats().live_particles, 4_080);
        // 32 particles -> 4,112 > 4,096: skipped!
        assert!(!band.play(owner, 64, burst_rec(0, 32, 65)));
        assert_eq!(band.stats().skipped_over_budget, 1);
        // In-place replace slot 63 (48 -> 64 => 4,096 <= 4,096): succeeds!
        assert!(band.play(owner, 63, burst_rec(0, 64, 66)));
        assert_eq!(band.stats().live_particles, MAX_WINDOW_PARTICLES);
        // Even 1 more looping ring (4,097 > 4,096): skipped!
        assert!(!band.play(owner, 64, ring_rec(0, 1)));
        assert_eq!(band.stats().skipped_over_budget, 2);
    }
}

kui_core::state! {
    struct ToggleSubtree {
        show: Local<bool>,
    }
}

struct ToggleHost {
    st: StateId<ToggleSubtree>,
    child: Option<NodeId>,
}

impl Body for ToggleHost {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let show = *rd.local(&rd.state(self.st).show);
        match (show, self.child) {
            (true, None) => {
                let me = cx.node();
                self.child = Some(
                    cx.mount(Some(me), At::End, MountSpec::new(NodeKind::new(9)), ())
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
fn unmount_subtree_o_band_retires_emitters_via_lease_and_build() {
    let mut phases = Phases::new(
        Config {
            nodes: 600,
            ..Config::default()
        },
        || {},
        (),
    );
    let (parent, child, grandchild, toggle_st, toggle_host) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let parent = lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap();
        let child = lease
            .mount(Some(parent), At::End, MountSpec::new(NodeKind::new(2)), ())
            .unwrap();
        let grandchild = lease
            .mount(Some(child), At::End, MountSpec::new(NodeKind::new(3)), ())
            .unwrap();
        // Mount 400 extra sibling descendants under `parent` to exercise O(band) unmount.
        for _ in 0..400 {
            lease
                .mount(Some(parent), At::End, MountSpec::new(NodeKind::new(5)), ())
                .unwrap();
        }
        let toggle_st = lease.insert_state(|cx| ToggleSubtree {
            show: cx.local(true),
        });
        let toggle_host = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(4)),
                ToggleHost {
                    st: toggle_st,
                    child: None,
                },
            )
            .unwrap();
        (parent, child, grandchild, toggle_st, toggle_host)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let built_child = phases
        .body::<ToggleHost>(toggle_host)
        .unwrap()
        .child
        .unwrap();

    let t0 = Instant::now();
    let ns0 = 3_000_000_000_u64;
    let r_built = burst_rec(400, 6, 3);
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        assert!(band.play(child, 0, burst_rec(400, 10, 1)));
        assert!(band.play(grandchild, 0, ring_rec(0, 2)));
        assert!(band.play(built_child, 0, r_built));
    }
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 3);

    // 1. Unmount 403-node subtree under `parent` via Lease::unmount: O(band) single pass!
    phases.lease().unmount(parent).unwrap();
    assert_eq!(phases.band_stats().live_emitters, 1);
    assert_eq!(phases.band_stats().live_particles, 6);
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(16),
        ns0 + 16_000_000,
        &mut delta,
    );
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(r_built, ns0)][..])
    );

    // 2. Unmount `built_child` inside BuildCx::unmount: removes band segment same frame!
    phases
        .lease()
        .update(toggle_st, |st, m| st.show.set(m, false));
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(32),
        ns0 + 32_000_000,
        &mut delta,
    );
    assert_eq!(delta.removed(), &[seg_id]);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(48)));
}

#[test]
fn motion_mode_cap_off_hides_loops_occlusion_and_perceptual_step_wakes() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 2.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 20_000_000_000_u64;
    let oneshot = burst_rec(500, 12, 10);
    // Subtle slow alpha-only looping ring (from_r == to_r == 10, width = [2, 2],
    // alpha = 12/255, Linear fade, 4.0 s period -> conservative step = 4/12 = 333.3 ms!).
    let slow_loop = EmitterRec::ring(RingSpec {
        anchor: [40.0, 40.0],
        from_r: 10.0,
        to_r: 10.0,
        width: [2.0, 2.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 55,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .looping()
    .with_alpha(12)
    .with_ambient_period_s(4.0);

    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        assert!(band.play(owner, 0, oneshot));
        assert!(band.play(owner, 1, slow_loop));
    }
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 2);

    // WFX1a R6 + F-350 A-R4: OS cap Off drops one-shots and HIDES (does NOT destroy!) loops.
    phases.set_motion_cap(MotionMode::Off);
    assert_eq!(
        phases.band_stats().live_emitters,
        1,
        "looping emitter kept hidden"
    );
    assert!(
        !phases.lease().band().play(owner, 2, oneshot),
        "Off refuses finite one-shots"
    );
    assert_eq!(phases.band_stats().skipped_over_budget, 0);
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(16),
        ns0 + 16_000_000,
        &mut delta,
    );
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(32)));
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(32)),
        None
    );

    // Clear OS cap -> looping emitter automatically resumes and re-publishes!
    let t_res = t0 + Duration::from_millis(100);
    let ns_res = ns0 + 100_000_000;
    phases.set_motion_cap(MotionMode::Full);
    assert!(phases.wants_frame_at(t_res));
    step_frame(&mut phases, false, t_res, ns_res, &mut delta);
    assert_eq!(
        band_records_in(&delta, seg_id).as_deref(),
        Some(&[stamped(slow_loop, ns0)][..])
    );

    // Perceptual-step wake on slow_loop: next deadline is ~333 ms ahead, NOT 33 ms!
    let due = phases
        .next_anim_deadline(t_res + Duration::from_millis(16))
        .expect("slow loop schedules perceptual deadline");
    assert!(
        due >= t_res + Duration::from_millis(330) && due <= t_res + Duration::from_millis(340),
        "expected ~333 ms perceptual step, got {:?}",
        due.duration_since(t_res)
    );

    // Owner 10:01 EST: occluded => ZERO frames, ZERO wakes even with active loops,
    // and registering a new loop while occluded still demands ZERO wakes!
    phases.set_occluded(true);
    let t_occ = t_res + Duration::from_millis(400);
    assert!(!phases.wants_frame());
    assert!(!phases.wants_frame_at(t_occ));
    assert_eq!(phases.pending_class_at(t_occ), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_occ), None);
    assert!(phases.lease().band().play(owner, 2, ring_rec(0, 77)));
    assert!(!phases.wants_frame_at(t_occ));
    assert_eq!(phases.next_anim_deadline(t_occ), None);

    // Un-occlude -> publishes both loops cleanly on frame 1 at current planned time!
    let t_unocc = t_occ + Duration::from_secs(2);
    let ns_unocc = ns_res + 2_400_000_000;
    phases.set_occluded(false);
    assert!(phases.wants_frame_at(t_unocc));
    assert_eq!(phases.next_anim_deadline(t_unocc), Some(t_unocc));
    step_frame(&mut phases, false, t_unocc, ns_unocc, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 2);

    // Opt-in 30s idle timeout: pauses loops after 30s, ignores Leave/Cancel/Blur, wakes on Move!
    assert_opt_in_idle_pause_and_wake(&mut phases, &mut delta, seg_id, t_unocc, ns_unocc);
}

fn assert_opt_in_idle_pause_and_wake(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    seg_id: SegmentId,
    t0: Instant,
    ns0: u64,
) {
    phases.set_ambient_idle_timeout(Some(DEFAULT_AMBIENT_IDLE_TIMEOUT));
    // Seed idle timer on first sampled frame after opting in.
    step_frame(
        phases,
        false,
        t0 + Duration::from_millis(16),
        ns0 + 16_000_000,
        delta,
    );

    let t_idle = t0 + Duration::from_millis(16) + DEFAULT_AMBIENT_IDLE_TIMEOUT;
    let ns_idle = ns0 + 16_000_000 + 30_000_000_000;
    let f_hide = step_frame(phases, false, t_idle, ns_idle, delta);
    assert!(f_hide.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(!phases.wants_frame_at(t_idle + Duration::from_millis(50)));

    let t_synth = t_idle + Duration::from_secs(1);
    let mut pending = Pending::new();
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

    let t_wake = t_synth + Duration::from_secs(1);
    let ns_wake = ns_idle + 2_000_000_000;
    pending.push(Input::Move {
        at: Point::new(20.0, 20.0),
        stamp: Stamp::at(t_wake),
    });
    phases.dispatch(&mut pending, t_wake);
    assert!(phases.wants_frame_at(t_wake));
    let f_wake = step_frame(phases, false, t_wake, ns_wake, delta);
    assert!(f_wake.shown);
    assert_eq!(band_records_in(delta, seg_id).unwrap().len(), 2);
}

#[test]
fn steady_band_frames_allocate_nothing_with_planted_box_control() {
    let (control_allocs, boxed) = allocations(|| std::hint::black_box(Box::new(7_u64)));
    assert!(
        control_allocs >= 1,
        "planted Box::new control must register alloc"
    );
    drop(boxed);

    // The overflow counter's count and last offender are test-only.
    #[cfg(not(any(feature = "mutants", feature = "counters")))]
    assert!(
        std::mem::size_of::<Phases>() <= phases_size::PHASES_BYTES,
        "Phases grew past {} B: {}",
        phases_size::PHASES_BYTES,
        std::mem::size_of::<Phases>()
    );

    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(640, 480, 2.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut replay_delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    // Warm up lazy segment_id, 65-entry high-water mark (64 one-shots + 1 loop),
    // and FrameDelta arena/index slots once before measuring steady frames.
    {
        let mut lease = phases.lease();
        let mut band = lease.band();
        assert!(band.play(owner, 0, ring_rec(0, 5)));
        for s in 1..=64_u8 {
            assert!(band.play(owner, s, burst_rec(50, 16, u32::from(s))));
        }
    }
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    phases.replay(&mut replay_delta);
    replay_delta.reset();
    phases.lease().band().retire_owner(owner);
    step_frame(
        &mut phases,
        false,
        t0 + Duration::from_millis(60),
        ns0 + 60_000_000,
        &mut delta,
    );

    // Steady 200-frame loop mixing play, restart, 64-slot eviction, zero-write ticks,
    // expiry, retire, Calm/Full/Off/occluded toggles, FULL publish, and replay.
    let mut peak_live = 0usize;
    let (steady_allocs, ()) = allocations(|| {
        let mut cur_t = t0 + Duration::from_millis(100);
        let mut cur_ns = ns0 + 100_000_000;
        for step in 0..200_u64 {
            match step % 20 {
                0 => {
                    let mut lease = phases.lease();
                    let mut band = lease.band();
                    assert!(band.play(owner, 0, burst_rec(120, 32, step as u32 + 1)));
                    assert!(band.play(owner, 1, ring_rec(0, 5)));
                }
                3 => {
                    assert!(phases.lease().band().play(
                        owner,
                        0,
                        burst_rec(120, 24, step as u32 + 100)
                    ));
                }
                6 => {
                    // Fill all 64 finite one-shot slots + trigger eviction (slots 2..68 = 66 finite one-shots!).
                    let mut lease = phases.lease();
                    let mut band = lease.band();
                    for s in 2..68_u8 {
                        assert!(band.play(owner, s, burst_rec(80, 16, u32::from(s))));
                    }
                    peak_live = peak_live.max(band.stats().live_emitters);
                }
                10 => phases.set_motion_mode(MotionMode::Calm),
                12 => phases.set_motion_mode(MotionMode::Full),
                14 => phases.set_occluded(true),
                15 => phases.set_occluded(false),
                16 => {
                    phases.lease().band().retire_owner(owner);
                }
                17 => {
                    phases.set_motion_mode(MotionMode::Off);
                    phases.set_motion_mode(MotionMode::Full);
                }
                _ => {}
            }
            let full = step % 25 == 0;
            step_frame(&mut phases, full, cur_t, cur_ns, &mut delta);
            if step % 40 == 0 {
                replay_delta.reset();
                phases.replay(&mut replay_delta);
            }
            cur_t += Duration::from_millis(16);
            cur_ns += 16_000_000;
        }
    });

    // WFX1a R9: prove the loop actually exercised 64-slot occupancy & eviction!
    assert!(
        peak_live >= MAX_WINDOW_EMITTERS,
        "steady loop must reach full 64-emitter occupancy, got {peak_live}"
    );
    assert!(
        phases.band_stats().evicted_oneshots > 0,
        "steady loop must exercise finite one-shot eviction"
    );
    assert_eq!(
        steady_allocs, 0,
        "steady overlay-band frames must allocate 0 heap blocks, got {steady_allocs}"
    );
}

#[test]
fn pointer_moves_never_reset_slow_band_loop_or_force_frames() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 5_000_000_000_u64;
    // Slow alpha-only ring (step = 4.0 s / 12 = 333.3 ms).
    let slow_loop = EmitterRec::ring(RingSpec {
        anchor: [40.0, 40.0],
        from_r: 10.0,
        to_r: 10.0,
        width: [2.0, 2.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 55,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .looping()
    .with_alpha(12)
    .with_ambient_period_s(4.0);

    assert!(phases.lease().band().play(owner, 0, slow_loop));
    step_frame(&mut phases, false, t0, ns0, &mut delta);

    let deadline_before = phases
        .next_anim_deadline(t0)
        .expect("slow loop schedules perceptual deadline");
    assert!(deadline_before >= t0 + Duration::from_millis(330));
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(16)));

    // N1 regression: 20 pointer Move dispatches over non-interactive space must
    // request 0 frames and leave `next_anim_deadline` strictly unchanged!
    let mut pending = Pending::new();
    for i in 1..=20_u64 {
        let tm = t0 + Duration::from_millis(i * 10);
        pending.push(Input::Move {
            at: Point::new(10.0 + i as f32 * 5.0, 10.0),
            stamp: Stamp::at(tm),
        });
        phases.dispatch(&mut pending, tm);
        assert!(
            !phases.wants_frame_at(tm),
            "N1: pointer Move #{i} must not wake slow band loop"
        );
        assert_eq!(
            phases.next_anim_deadline(tm),
            Some(deadline_before),
            "N1: pointer Move #{i} must not reset slow band loop deadline"
        );
    }
}

#[test]
fn frame_sampled_syncs_host_ns_unsampled_hides_loops_and_action_loop_stamps_nonzero() {
    kui_core::state! {
        struct LoopActState {
            dummy: Local<u32>,
        }
    }
    fn start_loop_act(cx: &mut ActionCx<'_>, _st: StateId<LoopActState>, owner: NodeId, (): ()) {
        assert!(cx.band().play(owner, 0, ring_rec(0, 77)));
    }

    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let (st, owner) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let st = lease.insert_state(|cx| LoopActState { dummy: cx.local(0) });
        let owner = lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap();
        (st, owner)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    // N2a: `frame_sampled` without manual `delta.target.host_ns` derives non-zero host_ns
    // so finite one-shots are NOT silently dropped.
    assert!(phases.lease().band().play(owner, 1, burst_rec(400, 8, 12)));
    let seg_id = phases.band_segment_id().unwrap();
    delta.reset();
    let f1 = phases.frame_sampled(false, t0, &mut delta);
    assert!(f1.shown);
    assert_ne!(delta.target.host_ns, 0);
    let recs1 = band_records_in(&delta, seg_id).expect("oneshot published with synced host_ns");
    assert_eq!(recs1.len(), 1);
    assert_ne!(recs1[0].start_time_ns(), 0);
    // Expire the one-shot at t0 + 450ms (still without manual delta.target).
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(450), &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    // N2c: Action-handler looping emitter followed by two `frame_sampled` calls
    // publishes non-zero `start_time_ns` on frame 1 and stays live on frame 2.
    let act = Action::new(st, owner, start_loop_act);
    phases.lease().fire(&act, ());
    delta.reset();
    let f_a1 = phases.frame_sampled(false, t0 + Duration::from_millis(500), &mut delta);
    assert!(f_a1.shown);
    let recs_a = band_records_in(&delta, seg_id).expect("action loop emitted on frame 1");
    assert_eq!(recs_a.len(), 1);
    assert_ne!(
        recs_a[0].start_time_ns(),
        0,
        "GPU start_time_ns must be non-zero"
    );
    delta.reset();
    let f_a2 = phases.frame_sampled(false, t0 + Duration::from_millis(550), &mut delta);
    assert!(
        !f_a2.shown,
        "steady loop writes no redundant delta on frame 2"
    );
    assert_eq!(phases.band_stats().live_emitters, 1);

    // N2b: Unsampled `Phases::frame()` hides loops without wedging `wants_frame()`.
    delta.reset();
    let f_u = phases.frame(false, &mut delta);
    assert!(f_u.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(
        !phases.wants_frame(),
        "N2b: unsampled host must not spin on band loops"
    );
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(600)),
        None
    );

    // Resuming `frame_sampled` re-publishes the loop with non-zero start_time_ns.
    delta.reset();
    let f_res = phases.frame_sampled(false, t0 + Duration::from_millis(700), &mut delta);
    assert!(f_res.shown);
    let recs_r = band_records_in(&delta, seg_id).expect("loop re-published on sampled resume");
    assert_eq!(recs_r.len(), 1);
    assert_ne!(recs_r[0].start_time_ns(), 0);
}

#[test]
fn full_resync_while_occluded_then_unocclude_emits_band_segment() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 10_000_000_000_u64;
    assert!(phases.lease().band().play(owner, 0, ring_rec(0, 42)));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);

    // Occlude and force a `full = true` resync (e.g. device-lost recovery while covered).
    phases.set_occluded(true);
    step_frame(
        &mut phases,
        true,
        t0 + Duration::from_millis(50),
        ns0 + 50_000_000,
        &mut delta,
    );
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "N5: FULL resync while occluded matches fresh occluded state (no band segment)"
    );

    // Un-occlude: MUST re-emit the band segment cleanly on frame 1!
    let t_res = t0 + Duration::from_millis(200);
    let ns_res = ns0 + 200_000_000;
    phases.set_occluded(false);
    assert!(phases.wants_frame_at(t_res));
    step_frame(&mut phases, false, t_res, ns_res, &mut delta);
    let recs = band_records_in(&delta, seg_id)
        .expect("N5: un-occluding after occluded FULL resync must re-emit band segment");
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].start_time_ns(), ns0);
}

kui_core::state! {
    struct BandScrollState {
        y: Local<f32>,
    }
}

struct BandClipPort {
    offset: StateId<BandScrollState>,
    child_y: f32,
}

impl Body for BandClipPort {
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
        let y = *rd.local(&rd.state(self.offset).y);
        cx.set_child_offset(0.0, -y);
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -y);
            row.params = [0.0, 0.0, 200.0, 100.0];
            cx.delta().write_row(row0, row);
        }
    }
}

struct SizedLeaf(Size);

impl Body for SizedLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.0
    }
}

#[test]
fn culled_band_loop_outside_scroll_port_requests_zero_frames_and_resumes_on_scroll() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let (offset_st, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let offset_st = lease.insert_state(|cx| BandScrollState { y: cx.local(0.0) });
        let port_spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(88))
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
                BandClipPort {
                    offset: offset_st,
                    child_y: 220.0,
                },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(port),
                At::End,
                MountSpec::new(NodeKind::new(89)),
                SizedLeaf(Size::new(80.0, 32.0)),
            )
            .unwrap();
        (offset_st, child)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    assert!(phases.lease().band().play(child, 0, ring_rec(0, 33)));
    let seg_id = phases.band_segment_id().unwrap();

    // Child is at y=220..252 outside 200x100 scroll port -> culled: 0 records, 0 wakes!
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert!(band_records_in(&delta, seg_id).is_none());
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(20)),
        None
    );
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(20)));

    // Scroll child into view (y = 60..92) -> published in the SAME scroll frame!
    phases
        .lease()
        .update(offset_st, |st, marks| st.y.set(marks, 160.0));
    let t1 = t0 + Duration::from_millis(100);
    let ns1 = ns0 + 100_000_000;
    step_frame(&mut phases, false, t1, ns1, &mut delta);
    let recs = band_records_in(&delta, seg_id)
        .expect("N6: scrolling band loop into view emits emitter immediately");
    assert_eq!(recs.len(), 1);
    assert!(phases.next_anim_deadline(t1).is_some());

    // Scroll back out -> removed from band on the SAME scroll frame, 0 further wakes!
    phases
        .lease()
        .update(offset_st, |st, marks| st.y.set(marks, 0.0));
    let t2 = t1 + Duration::from_millis(100);
    let ns2 = ns1 + 100_000_000;
    step_frame(&mut phases, false, t2, ns2, &mut delta);
    assert_eq!(delta.removed(), &[seg_id]);
    assert_eq!(
        phases.next_anim_deadline(t2 + Duration::from_millis(20)),
        None
    );
    assert!(!phases.wants_frame_at(t2 + Duration::from_millis(20)));
}

/// A parent that measures its first child only while `show` is set: how
/// KUI hides a child (unmeasured, size 0, its offset kept).
struct BandGate {
    show: bool,
}

impl Body for BandGate {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show
            && let Some(child) = cx.first_child()
        {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }
}

/// A band loop whose owner its parent stops measuring (hidden, its kept
/// origin still in the viewport) leaves the band in the hiding frame and
/// asks for no frame; measured again, it is published in the showing frame.
#[test]
fn a_band_loop_hidden_by_its_parents_measure_leaves_the_band_until_shown() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let (gate, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let gate = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(90)),
                BandGate { show: true },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(gate),
                At::End,
                MountSpec::new(NodeKind::new(91)),
                SizedLeaf(Size::new(80.0, 32.0)),
            )
            .unwrap();
        (gate, child)
    };
    let show = |phases: &mut Phases, show: bool| {
        let mut lease = phases.lease();
        lease.body_mut::<BandGate>(gate).expect("a gate").show = show;
        lease.dirty(gate, LaneBits::from_bits(1 << MEASURE));
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    assert!(phases.lease().band().play(child, 0, ring_rec(0, 33)));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("shown: the loop is published");
    assert_eq!(recs.len(), 1);
    assert!(phases.next_anim_deadline(t0).is_some());

    show(&mut phases, false);
    let t1 = t0 + Duration::from_millis(100);
    let ns1 = ns0 + 100_000_000;
    step_frame(&mut phases, false, t1, ns1, &mut delta);
    assert_eq!(
        delta.removed(),
        &[seg_id],
        "hidden: removed in the hiding frame"
    );
    let later = t1 + Duration::from_millis(20);
    assert_eq!(
        phases.next_anim_deadline(later),
        None,
        "hidden: no deadline"
    );
    assert!(!phases.wants_frame_at(later), "hidden: no frame");

    show(&mut phases, true);
    let t2 = t1 + Duration::from_millis(100);
    let ns2 = ns1 + 100_000_000;
    step_frame(&mut phases, false, t2, ns2, &mut delta);
    let recs =
        band_records_in(&delta, seg_id).expect("shown again: published in the showing frame");
    assert_eq!(recs.len(), 1);
    assert!(phases.next_anim_deadline(t2).is_some());
}

/// A leaf that plays a finite band one-shot from its own `Props` while
/// `play` is set (F-622).
struct PropsPlayLeaf {
    play: bool,
}

impl Body for PropsPlayLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(80.0, 32.0)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if self.play {
            let _ = cx.play_band(1, ring_rec(800, 34));
        }
    }
}

/// A window with a [`BandGate`] and a [`PropsPlayLeaf`] under it (F-622).
fn gated_band_leaf() -> (Phases, NodeId, NodeId) {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let (gate, child) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let gate = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(90)),
                BandGate { show: true },
            )
            .unwrap();
        let child = lease
            .mount(
                Some(gate),
                At::End,
                MountSpec::new(NodeKind::new(91)),
                PropsPlayLeaf { play: false },
            )
            .unwrap();
        (gate, child)
    };
    (phases, gate, child)
}

fn show_band_gate(phases: &mut Phases, gate: NodeId, show: bool) {
    let mut lease = phases.lease();
    lease.body_mut::<BandGate>(gate).expect("a gate").show = show;
    lease.dirty(gate, LaneBits::from_bits(1 << MEASURE));
}

/// F-622: a band one-shot whose owner its parent stops measuring leaves the
/// band in the hiding frame and asks for no frame. Shown again in flight,
/// it is published again at its own start (it goes on at its time, never
/// restarted); shown after its end, it is gone and asks for nothing. A
/// play on the hidden owner, from a lease or from its own `Props`, is
/// dropped before it is drawn.
#[test]
fn a_band_oneshot_hidden_by_its_parents_measure_asks_no_frame_and_goes_on_when_shown() {
    let (mut phases, gate, child) = gated_band_leaf();
    let show = |phases: &mut Phases, show: bool| show_band_gate(phases, gate, show);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    let ms = |n: u64| Duration::from_millis(n);
    assert!(phases.lease().band().play(child, 0, ring_rec(800, 33)));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("shown: the one-shot is published");
    assert_eq!(recs.len(), 1);
    let start = recs[0].start_time_ns();
    assert!(phases.wants_frame_at(t0 + ms(16)), "shown: it runs");

    show(&mut phases, false);
    let (t1, ns1) = (t0 + ms(100), ns0 + 100_000_000);
    step_frame(&mut phases, false, t1, ns1, &mut delta);
    assert_eq!(
        delta.removed(),
        &[seg_id],
        "hidden: removed in the hiding frame"
    );
    let later = t1 + ms(20);
    assert_eq!(
        phases.next_anim_deadline(later),
        None,
        "hidden: no deadline"
    );
    assert!(!phases.wants_frame_at(later), "hidden: no frame");

    // Plays on the hidden owner: refused from a lease, dropped from Props.
    assert!(
        !phases.lease().band().play(child, 1, ring_rec(800, 34)),
        "hidden: a lease's play is refused"
    );
    {
        let mut lease = phases.lease();
        lease.body_mut::<PropsPlayLeaf>(child).expect("a leaf").play = true;
        lease.dirty(child, LaneBits::from_bits(1 << PROPS));
    }
    step_frame(&mut phases, false, later, ns1 + 20_000_000, &mut delta);
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "hidden: a Props play is not drawn"
    );
    phases
        .lease()
        .body_mut::<PropsPlayLeaf>(child)
        .expect("a leaf")
        .play = false;
    let later = later + ms(20);
    assert_eq!(
        phases.next_anim_deadline(later),
        None,
        "hidden: still no deadline"
    );
    assert!(!phases.wants_frame_at(later), "hidden: still no frame");

    // A play on a leaf mounted under the hidden gate in the same turn: a
    // frame is owed (its mount), so it is accepted, and the hidden check
    // after that frame's layout drops it.
    {
        let mut lease = phases.lease();
        let fresh = lease
            .mount(
                Some(gate),
                At::End,
                MountSpec::new(NodeKind::new(92)),
                SizedLeaf(Size::new(10.0, 10.0)),
            )
            .unwrap();
        assert!(
            lease.band().play(fresh, 0, ring_rec(800, 35)),
            "a frame is owed: accepted"
        );
    }
    step_frame(&mut phases, false, later, ns1 + 40_000_000, &mut delta);
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "still hidden after its first layout: dropped"
    );
    let later = later + ms(20);
    assert_eq!(
        phases.next_anim_deadline(later),
        None,
        "dropped: no deadline"
    );
    assert!(!phases.wants_frame_at(later), "dropped: no frame");

    show(&mut phases, true);
    let (t2, ns2) = (t1 + ms(100), ns1 + 100_000_000);
    step_frame(&mut phases, false, t2, ns2, &mut delta);
    let recs =
        band_records_in(&delta, seg_id).expect("shown again: published in the showing frame");
    assert_eq!(recs.len(), 1, "only the one played while shown");
    assert_eq!(recs[0].start_time_ns(), start, "it goes on at its time");
    assert!(phases.wants_frame_at(t2 + ms(16)), "shown again: it runs");

    // Hidden again until after its end: shown, it is gone.
    show(&mut phases, false);
    let (t3, ns3) = (t2 + ms(20), ns2 + 20_000_000);
    step_frame(&mut phases, false, t3, ns3, &mut delta);
    assert!(!phases.wants_frame_at(t3 + ms(20)), "hidden: no frame");
    show(&mut phases, true);
    let (t4, ns4) = (t0 + ms(2_000), ns0 + 2_000_000_000);
    step_frame(&mut phases, false, t4, ns4, &mut delta);
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "ended while hidden: never drawn again"
    );
    let later = t4 + ms(20);
    assert_eq!(phases.next_anim_deadline(later), None, "ended: no deadline");
    assert!(!phases.wants_frame_at(later), "ended: no frame");
}

/// F-622 (review finding 4): beside a shown loop (the band stays
/// published), a hidden one-shot's expiry rewrites nothing.
#[test]
fn a_hidden_band_oneshots_expiry_rewrites_nothing() {
    let (mut phases, gate, child) = gated_band_leaf();
    let show = |phases: &mut Phases, show: bool| show_band_gate(phases, gate, show);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let ms = |n: u64| Duration::from_millis(n);
    let (t4, ns4) = (Instant::now(), 1_000_000_000_u64);
    assert!(phases.lease().band().play(gate, 0, ring_rec(0, 36)));
    assert!(phases.lease().band().play(child, 0, ring_rec(800, 37)));
    let seg_id = phases.band_segment_id().unwrap();
    let (t5, ns5) = (t4 + ms(100), ns4 + 100_000_000);
    step_frame(&mut phases, false, t5, ns5, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("the loop and the one-shot");
    assert_eq!(recs.len(), 2);
    show(&mut phases, false);
    let (t6, ns6) = (t5 + ms(16), ns5 + 16_000_000);
    step_frame(&mut phases, false, t6, ns6, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("hidden: the loop alone");
    assert_eq!(recs.len(), 1);
    let (t7, ns7) = (t5 + ms(1_000), ns5 + 1_000_000_000);
    step_frame(&mut phases, false, t7, ns7, &mut delta);
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "the hidden one-shot expired: the band is not rewritten"
    );
}

#[test]
fn band_loop_step_uses_sum_bound_and_recomputes_on_scale_change() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 5_000_000_000_u64;
    // Ring with equal radius_rate = 1 pt/s and half-width rate = 1 pt/s (4.0 s period, alpha = 1/255):
    // N9 sum bound = 2 pt/s -> at 1x, 0.25 / 2 = 125 ms (NOT 250 ms from `.max()`!).
    let ring = EmitterRec::ring(RingSpec {
        anchor: [20.0, 20.0],
        from_r: 10.0,
        to_r: 14.0,
        width: [2.0, 10.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 10,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    })
    .looping()
    .with_alpha(1)
    .with_ambient_period_s(4.0);

    assert!(phases.lease().band().play(owner, 0, ring));
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    let due_1x = phases.next_anim_deadline(t0).unwrap().duration_since(t0);
    assert!(
        due_1x >= Duration::from_millis(120) && due_1x <= Duration::from_millis(130),
        "N9 sum bound at 1x must be ~125 ms (not 250 ms), got {due_1x:?}"
    );

    // Changing scale 1x -> 2x halves the conservative step to ~62.5 ms!
    phases.set_viewport(640, 480, 2.0);
    let t1 = t0 + Duration::from_millis(150);
    let ns1 = ns0 + 150_000_000;
    step_frame(&mut phases, false, t1, ns1, &mut delta);
    let due_2x = phases.next_anim_deadline(t1).unwrap().duration_since(t1);
    assert!(
        due_2x >= Duration::from_millis(60) && due_2x <= Duration::from_millis(66),
        "N9 scale change 1x->2x must halve step to ~62.5 ms, got {due_2x:?}"
    );
}

#[test]
fn bursts_under_a_cover_never_play_late_and_ask_no_frame() {
    // Review S3: a covered window refuses new bursts, drops undrawn ones,
    // reports no deadline, and its first frame back publishes no burst that
    // the cover hid; a drawn one expires in that frame.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);

    let t0 = Instant::now();
    let ns0 = 30_000_000_000_u64;
    // Drawn before the cover.
    assert!(phases.lease().band().play(owner, 0, burst_rec(300, 8, 1)));
    let seg_id = phases.band_segment_id().unwrap();
    step_frame(&mut phases, false, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);
    // Played, not yet drawn, when the cover comes.
    assert!(phases.lease().band().play(owner, 1, burst_rec(300, 8, 2)));
    assert_eq!(phases.band_stats().live_emitters, 2);

    phases.set_occluded(true);
    assert_eq!(
        phases.band_stats().live_emitters,
        1,
        "the undrawn burst is dropped"
    );
    assert!(
        !phases.lease().band().play(owner, 2, burst_rec(300, 8, 3)),
        "a covered window refuses a burst"
    );
    assert_eq!(phases.band_stats().live_emitters, 1);
    for ms in [0_u64, 16, 100, 1_000, 9_000] {
        let t = t0 + Duration::from_millis(ms);
        assert!(
            !phases.wants_frame_at(t),
            "covered window asked at +{ms} ms"
        );
        assert_eq!(phases.pending_class_at(t), DemandClass::None);
        assert_eq!(phases.next_anim_deadline(t), None);
    }
    assert!(!phases.wants_frame());

    // Uncover 10 s later: one frame removes the expired burst; none plays.
    let t_back = t0 + Duration::from_secs(10);
    let ns_back = ns0 + 10_000_000_000;
    phases.set_occluded(false);
    assert!(phases.wants_frame_at(t_back));
    step_frame(&mut phases, false, t_back, ns_back, &mut delta);
    assert!(
        band_records_in(&delta, seg_id).is_none(),
        "no emitter record is published after the cover"
    );
    assert_eq!(delta.removed(), &[seg_id]);
    assert_eq!(phases.band_stats().live_emitters, 0);
    let t_after = t_back + Duration::from_millis(16);
    assert!(!phases.wants_frame_at(t_after));
    assert_eq!(phases.next_anim_deadline(t_after), None);

    // With nothing drawn, a burst dropped by the cover leaves nothing owed.
    assert!(phases.lease().band().play(owner, 3, burst_rec(300, 8, 4)));
    phases.set_occluded(true);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(phases.next_anim_deadline(t_after), None);
    phases.set_occluded(false);
    let t_back2 = t_after + Duration::from_secs(10);
    assert!(!phases.wants_frame_at(t_back2));
    assert_eq!(phases.next_anim_deadline(t_back2), None);
    step_frame(
        &mut phases,
        false,
        t_back2,
        ns_back + 10_016_000_000,
        &mut delta,
    );
    assert!(band_records_in(&delta, seg_id).is_none());
}

#[test]
fn a_zero_life_without_the_loop_bit_is_refused_as_expired() {
    // R4-4 M2: only `EmitterRec::looping` loops; a zero life without the
    // bit has already expired, so the band refuses it instead of looping.
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(320, 240, 1.0);
    let owner = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
            .unwrap()
    };
    let expired = EmitterRec::ring(RingSpec {
        anchor: [10.0, 10.0],
        from_r: 2.0,
        to_r: 8.0,
        width: [2.0, 1.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: 3,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    });
    assert!(!expired.is_looping());
    assert!(!phases.lease().band().play(owner, 0, expired));
    assert!(phases.lease().band().play(owner, 0, expired.looping()));
    assert_eq!(phases.band_stats().live_emitters, 1);
}

/// A band loop on a node mounted past `Config::nodes` writes loop counts
/// its mount already sized (F-631), so the play allocates nothing: a
/// `PropsCx::play_band` inside a frame takes the same count path.
#[test]
fn a_band_loop_past_the_node_reserve_allocates_nothing() {
    let config = Config {
        nodes: 4,
        ..Config::default()
    };
    let mut phases = Phases::new(config, || {}, ());
    phases.set_viewport(640, 480, 2.0);
    let owners: Vec<NodeId> = {
        let mut lease = phases.lease();
        let root = lease.root();
        (0..12)
            .map(|_| {
                lease
                    .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), ())
                    .unwrap()
            })
            .collect()
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    // The band's segment and entries, warmed through the first owner.
    assert!(phases.lease().band().play(owners[0], 0, ring_rec(0, 5)));
    step_frame(
        &mut phases,
        false,
        Instant::now(),
        1_000_000_000,
        &mut delta,
    );
    let last = owners[owners.len() - 1];
    assert!(last.index() >= 4, "{last:?} is past the reserve");
    let (allocs, played) = allocations(|| phases.lease().band().play(last, 0, ring_rec(0, 5)));
    assert!(played);
    assert_eq!(allocs, 0, "the play grew no count");
}
