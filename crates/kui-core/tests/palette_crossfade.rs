//! Integration & zero-allocation proofs for `S-anim` palette-range cross-fades
//! (`Lease::fade_palette`, `ActionCx::fade_palette`, core-anchored 1-period
//! lead-in, slot-indexed mirror buffer, premultiplied linear `a + (b - a) * e`
//! interpolation with clamped overshoot, C0 mid-flight retargeting, instant
//! `set_palette` cancellation, `MotionMode::Off` immediate snap, unsampled
//! `Phases::frame()` snap, >8 concurrent blocks + middle-split 0-alloc proof,
//! pinned `size_of::<Phases>()`, and the pinned room a default window is made
//! with).

#[allow(
    dead_code,
    reason = "a feature set that compiles out a size bound leaves its constant unread"
)]
#[path = "support/phases_size.rs"]
mod phases_size;

use std::time::{Duration, Instant};

use kui_core::anim::{Curve, MotionMode, PALETTE_FADE_SLOTS};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, DemandClass, MEASURE, PAINT, PLACE, PROPS, Phases, StateId,
    Untracked,
};
use kui_counters::alloc::{Counting, Counts, REGIONS, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, PaletteEntry};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Nominal 120 Hz lead-in subtracted on first sampled frame (`8_333_333 ns`).
const LEAD: Duration = Duration::from_nanos(8_333_333);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 128,
    edits: 64,
    ids: 128,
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

fn entry(rgba: [f32; 4]) -> PaletteEntry {
    PaletteEntry { rgba }
}

fn lerp(a: PaletteEntry, b: PaletteEntry, e: f32) -> PaletteEntry {
    let e = e.clamp(0.0, 1.0);
    PaletteEntry {
        rgba: [
            a.rgba[0] + (b.rgba[0] - a.rgba[0]) * e,
            a.rgba[1] + (b.rgba[1] - a.rgba[1]) * e,
            a.rgba[2] + (b.rgba[2] - a.rgba[2]) * e,
            a.rgba[3] + (b.rgba[3] - a.rgba[3]) * e,
        ],
    }
}

fn assert_entry_close(actual: PaletteEntry, expected: PaletteEntry, tol: f32, ctx: &str) {
    for c in 0..4 {
        assert!(
            (actual.rgba[c] - expected.rgba[c]).abs() <= tol,
            "{ctx}: channel {c} mismatch: actual={:?} expected={:?}",
            actual.rgba,
            expected.rgba
        );
    }
}

fn delta_palette_at(delta: &FrameDelta, slot: u16) -> Option<PaletteEntry> {
    let mut found = None;
    for write in delta.palette_writes() {
        let start = write.first;
        let end = start + write.count;
        let target = u32::from(slot);
        if target >= start && target < end {
            found = Some(delta.palette_entries(write)[(target - start) as usize]);
        }
    }
    found
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(42_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn premultiplied_linear_interpolation_zero_visits_and_clean_settle() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();

    // Prime initial mirror values so baseline settles cleanly.
    let from = [
        entry([0.1, 0.2, 0.3, 1.0]),
        entry([0.2, 0.1, 0.05, 0.5]),
        entry([0.0, 0.0, 0.0, 0.0]),
        entry([0.4, 0.4, 0.4, 1.0]),
    ];
    let to = [
        entry([0.9, 0.8, 0.7, 1.0]),
        entry([0.8, 0.4, 0.2, 1.0]),
        entry([0.4, 0.2, 0.1, 0.5]),
        entry([0.4, 0.4, 0.4, 1.0]), // unchanged slot stays bit-identical mid-fade (M2)
    ];
    phases.lease().set_palette(10, &from).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t0), None);

    let dur = Duration::from_millis(180);
    phases
        .lease()
        .fade_palette(10, &to, dur, Curve::EASE)
        .unwrap();
    assert!(phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::Decorative);
    assert_eq!(phases.next_anim_deadline(t0), Some(t0));
    assert_eq!(phases.active_animations(), 1);

    // Frame 1 at `t_first` anchors `start = t_first - LEAD` (even after an idle
    // gap!) so frame 1 already shows real progress (`e > 0`, S4 / ruling 9).
    let t_first = t0 + Duration::from_secs(30);
    for ms in [0_u64, 45, 90, 135, 165] {
        let t = t_first + Duration::from_millis(ms);
        let visits_before = phases.visits();
        let frame = phases.frame_sampled(false, t, &mut delta);
        assert!(frame.shown, "frame at +{ms} ms must publish palette");
        assert_eq!(
            lane_counts(&phases, visits_before),
            [0, 0, 0, 0, 0],
            "palette fade at +{ms} ms must visit zero nodes"
        );
        assert!(
            delta.segments().is_empty(),
            "palette fade at +{ms} ms must emit zero segment writes"
        );
        let elapsed = Duration::from_millis(ms) + LEAD;
        let e = Curve::EASE.sample((elapsed.as_secs_f64() / dur.as_secs_f64()) as f32);
        assert!(e > 0.0 && e < 1.0);
        for i in 0..from.len() {
            let got =
                delta_palette_at(&delta, 10 + i as u16).expect("palette slot published mid-flight");
            assert_entry_close(
                got,
                lerp(from[i], to[i], e),
                1e-6,
                &format!("t=+{ms}ms slot={i}"),
            );
        }
        // M2: unchanged slot (`from[3] == to[3]`) stays bit-exact mid-fade.
        assert_eq!(delta_palette_at(&delta, 13), Some(from[3]));
        assert!(phases.wants_frame(), "still active at +{ms} ms");
        assert_eq!(phases.pending_class(), DemandClass::Decorative);
        delta.reset();
    }

    // S4: sampling at exact `elapsed == 0` (at anchored `start`) publishes
    // nothing because the mirror already holds `from`.
    let t_zero = t_first - LEAD;
    let frame_zero = phases.frame_sampled(false, t_zero, &mut delta);
    assert!(!frame_zero.shown, "elapsed == 0 must not re-publish mirror");
    assert!(delta.palette_writes().is_empty());
    delta.reset();

    // Settle at `t_first + 180 ms`: exact bit-for-bit `to`, retires immediately.
    let t_end = t_first + dur;
    let visits_before = phases.visits();
    let frame = phases.frame_sampled(false, t_end, &mut delta);
    assert!(frame.shown);
    assert_eq!(lane_counts(&phases, visits_before), [0, 0, 0, 0, 0]);
    assert!(delta.segments().is_empty());
    for (i, &expected) in to.iter().enumerate() {
        assert_eq!(
            delta_palette_at(&delta, 10 + i as u16),
            Some(expected),
            "settled slot {i} must match exact target bit-for-bit"
        );
    }
    assert!(!phases.wants_frame(), "retired after settle");
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t_end), None);
    assert_eq!(phases.active_animations(), 0);
}

#[test]
fn mid_flight_c0_retarget_exact_and_partial_overlap() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [
        entry([0.0, 0.0, 0.0, 1.0]),
        entry([0.0, 0.5, 1.0, 1.0]),
        entry([0.25, 0.25, 0.25, 1.0]),
    ];
    let b = [entry([1.0, 0.0, 0.0, 1.0]), entry([1.0, 0.5, 0.0, 1.0])];
    let c = [entry([0.0, 1.0, 0.0, 1.0]), entry([0.2, 0.2, 0.2, 0.5])];

    // Prime mirror with `a[0..3]`.
    phases.lease().set_palette(20, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();

    let dur = Duration::from_millis(200);
    phases
        .lease()
        .fade_palette(20, &b, dur, Curve::Linear)
        .unwrap();

    // Frame 1 anchors at `t0 - LEAD`, then sample at `t_mid = t0 + 100 ms`.
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    let t_mid = t0 + Duration::from_millis(100);
    phases.frame_sampled(false, t_mid, &mut delta);
    let mid0 = delta_palette_at(&delta, 20).unwrap();
    let mid1 = delta_palette_at(&delta, 21).unwrap();
    let mid_frac = ((Duration::from_millis(100) + LEAD).as_secs_f64() / dur.as_secs_f64()) as f32;
    assert_entry_close(mid0, lerp(a[0], b[0], mid_frac), 1e-6, "mid0");
    assert_entry_close(mid1, lerp(a[1], b[1], mid_frac), 1e-6, "mid1");
    delta.reset();

    // Exact retarget `20..22 -> c`: `from` must capture `[mid0, mid1]` straight
    // from the live mirror (C0 continuity — no jump back to `a` or to `b`!).
    phases
        .lease()
        .fade_palette(20, &c, dur, Curve::Linear)
        .unwrap();
    let t_ret_1 = t_mid + LEAD;
    phases.frame_sampled(false, t_ret_1, &mut delta);
    let step_e = (LEAD.as_secs_f64() / dur.as_secs_f64()) as f32;
    assert_entry_close(
        delta_palette_at(&delta, 20).unwrap(),
        lerp(mid0, c[0], step_e),
        1e-6,
        "C0 continuity at first retarget frame slot 20",
    );
    assert_entry_close(
        delta_palette_at(&delta, 21).unwrap(),
        lerp(mid1, c[1], step_e),
        1e-6,
        "C0 continuity at first retarget frame slot 21",
    );
    delta.reset();

    // Advance to `t_part = t_ret_1 + 100 ms`, record live slot 21 value, then
    // partially overlap with `21..23 -> d_to`.
    let t_part = t_ret_1 + Duration::from_millis(100);
    phases.frame_sampled(false, t_part, &mut delta);
    let live21 = delta_palette_at(&delta, 21).unwrap();
    delta.reset();

    let d_to = [entry([0.0, 0.0, 1.0, 1.0]), entry([0.75, 0.75, 0.75, 1.0])];
    phases
        .lease()
        .fade_palette(21, &d_to, dur, Curve::Linear)
        .unwrap();
    let t_part_next = t_part + LEAD;
    phases.frame_sampled(false, t_part_next, &mut delta);
    let s20_elapsed = Duration::from_millis(100) + LEAD + LEAD;
    let s20_e = (s20_elapsed.as_secs_f64() / dur.as_secs_f64()) as f32;
    assert_entry_close(
        delta_palette_at(&delta, 20).unwrap(),
        lerp(mid0, c[0], s20_e),
        1e-6,
        "untouched slot 20 keeps progressing along its original retarget",
    );
    assert_entry_close(
        delta_palette_at(&delta, 21).unwrap(),
        lerp(live21, d_to[0], step_e),
        1e-6,
        "partially overlapped slot 21 preserves C0 continuity from live mirror",
    );
    assert_entry_close(
        delta_palette_at(&delta, 22).unwrap(),
        lerp(a[2], d_to[1], step_e),
        1e-6,
        "non-overlapping slot 22 starts from mirror `a[2]`",
    );
    delta.reset();

    // Settle all remaining fades.
    phases.frame_sampled(false, t_part_next + dur, &mut delta);
    assert_eq!(delta_palette_at(&delta, 20), Some(c[0]));
    assert_eq!(delta_palette_at(&delta, 21), Some(d_to[0]));
    assert_eq!(delta_palette_at(&delta, 22), Some(d_to[1]));
    assert!(!phases.wants_frame());
}

#[test]
fn instant_set_palette_cancels_overlapping_fade_without_stale_overwrite() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [entry([0.0, 0.0, 0.0, 1.0]), entry([0.1, 0.1, 0.1, 1.0])];
    let b = [entry([1.0, 1.0, 1.0, 1.0]), entry([0.9, 0.9, 0.9, 1.0])];
    let explicit = [entry([0.3, 0.6, 0.9, 1.0])];

    phases.lease().set_palette(5, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();

    let dur = Duration::from_millis(200);
    phases
        .lease()
        .fade_palette(5, &b, dur, Curve::Linear)
        .unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();

    // Instant write on slot 5 cancels slot 5's fade while leaving slot 6's fade active.
    phases.lease().set_palette(5, &explicit).unwrap();
    phases.frame_sampled(false, t0 + Duration::from_millis(100), &mut delta);
    assert_eq!(delta_palette_at(&delta, 5), Some(explicit[0]));
    let s6_e = ((Duration::from_millis(100) + LEAD).as_secs_f64() / dur.as_secs_f64()) as f32;
    assert_entry_close(
        delta_palette_at(&delta, 6).unwrap(),
        lerp(a[1], b[1], s6_e),
        1e-6,
        "non-overlapping slot 6 keeps fading",
    );
    delta.reset();

    // Later frame must NOT overwrite slot 5 with stale fade `b[0]`.
    phases.frame_sampled(false, t0 + dur, &mut delta);
    assert_eq!(
        delta_palette_at(&delta, 5),
        None,
        "cancelled slot 5 must not be rewritten by stale fade"
    );
    assert_eq!(delta_palette_at(&delta, 6), Some(b[1]));
    assert!(!phases.wants_frame());
    delta.reset();

    // Full-range instant cancellation retires immediately after 1 publish.
    phases
        .lease()
        .fade_palette(5, &a, dur, Curve::Linear)
        .unwrap();
    assert_eq!(phases.active_animations(), 1);
    phases.lease().set_palette(5, &b).unwrap();
    assert_eq!(phases.active_animations(), 0);
    phases.frame_sampled(false, t0 + dur + Duration::from_millis(20), &mut delta);
    assert!(!phases.wants_frame());
}

#[test]
fn zero_duration_motion_off_calm_overshoot_clamp_and_unsampled_snap() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [entry([0.1, 0.2, 0.3, 1.0])];
    let b = [entry([0.8, 0.7, 0.6, 1.0])];

    phases.lease().set_palette(1, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();

    // 1. duration == 0 snaps in 1 pass and retires.
    phases
        .lease()
        .fade_palette(1, &b, Duration::ZERO, Curve::EASE)
        .unwrap();
    assert_eq!(phases.active_animations(), 0);
    assert!(phases.wants_frame());
    phases.frame_sampled(false, t0, &mut delta);
    assert_eq!(delta_palette_at(&delta, 1), Some(b[0]));
    assert!(!phases.wants_frame());
    delta.reset();

    // 2. MotionMode::Off before registration snaps immediately.
    phases.set_motion_mode(MotionMode::Off);
    phases
        .lease()
        .fade_palette(1, &a, Duration::from_millis(180), Curve::EASE)
        .unwrap();
    assert_eq!(phases.active_animations(), 0);
    phases.frame_sampled(false, t0, &mut delta);
    assert_eq!(delta_palette_at(&delta, 1), Some(a[0]));
    assert!(!phases.wants_frame());
    delta.reset();

    // 3. MotionMode::Calm allows Decorative palette cross-fade to run smoothly.
    phases.set_motion_mode(MotionMode::Calm);
    let dur = Duration::from_millis(180);
    phases
        .lease()
        .fade_palette(1, &b, dur, Curve::Linear)
        .unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(90), &mut delta);
    let mid_e = ((Duration::from_millis(90) + LEAD).as_secs_f64() / dur.as_secs_f64()) as f32;
    assert_entry_close(
        delta_palette_at(&delta, 1).unwrap(),
        lerp(a[0], b[0], mid_e),
        1e-6,
        "Calm runs decorative fade",
    );
    assert!(phases.wants_frame());
    delta.reset();

    // 4. Runtime switch to MotionMode::Off mid-flight snaps mirror immediately
    //    and retires (even if flipped back to Full before next frame, M4!).
    phases.set_motion_mode(MotionMode::Off);
    assert!(phases.wants_frame());
    assert_eq!(phases.active_animations(), 0);
    phases.set_motion_mode(MotionMode::Full);
    phases.frame_sampled(false, t0 + Duration::from_millis(100), &mut delta);
    assert_eq!(delta_palette_at(&delta, 1), Some(b[0]));
    assert!(!phases.wants_frame());
    delta.reset();

    // 5. M3: an overshooting cubic Bézier (y > 1) is clamped to [0, 1] so
    //    premultiplied channels never escape [0, alpha].
    let overshoot = Curve::CubicBezier([0.2, 1.8, 0.8, 1.6]);
    assert!(overshoot.sample(0.5) > 1.0, "control: curve overshoots 1.0");
    phases
        .lease()
        .fade_palette(1, &[entry([1.0, 1.0, 1.0, 1.0])], dur, overshoot)
        .unwrap();
    phases.frame_sampled(false, t0 + Duration::from_secs(1), &mut delta);
    delta.reset();
    phases.frame_sampled(
        false,
        t0 + Duration::from_secs(1) + Duration::from_millis(90),
        &mut delta,
    );
    let clamped = delta_palette_at(&delta, 1).unwrap();
    for c in 0..4 {
        assert!(
            (0.0..=1.0).contains(&clamped.rgba[c]),
            "clamped channel {c} out of [0,1]: {clamped:?}"
        );
    }
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_secs(2), &mut delta);
    delta.reset();

    // 6. Unsampled `Phases::frame()` snaps immediately to exact `to` and retires.
    phases
        .lease()
        .fade_palette(1, &a, dur, Curve::EASE)
        .unwrap();
    assert!(phases.wants_frame());
    let frame = phases.frame(false, &mut delta);
    assert!(frame.shown);
    assert_eq!(delta_palette_at(&delta, 1), Some(a[0]));
    assert!(!phases.wants_frame());
    assert_eq!(phases.active_animations(), 0);
    delta.reset();

    // 7. Out-of-range error writes nothing and asks for no frame.
    assert!(
        phases
            .lease()
            .fade_palette(u16::MAX, &[b[0], a[0]], dur, Curve::EASE)
            .is_err()
    );
    assert!(!phases.wants_frame());
}

kui_core::state! {
    struct FadeMsg {
        fired: Untracked<u32>,
    }
}

fn fade_reducer(
    cx: &mut ActionCx<'_>,
    st: StateId<FadeMsg>,
    (first, to): (u16, PaletteEntry),
    (): (),
) {
    cx.fade_palette(first, &[to], Duration::from_millis(100), Curve::Linear)
        .unwrap();
    cx.update(st, |s, _| *s.fired.get_mut() += 1);
}

#[test]
fn action_cx_and_many_blocks_with_middle_split_allocate_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let st = phases.lease().insert_state(|_| FadeMsg {
        fired: Untracked::new(0),
    });
    let from = entry([0.0, 0.2, 0.4, 1.0]);
    let to = entry([1.0, 0.8, 0.6, 1.0]);

    // Pre-size palette mirror to 512 slots and warm up lazy `PaletteFades`.
    let init = vec![from; 512];
    phases.lease().set_palette(0, &init).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();

    let warmup = Action::new(st, (1, to), fade_reducer);
    phases.lease().fire(&warmup, ());
    phases.frame_sampled(false, t0 + Duration::from_millis(50), &mut delta);
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(200), &mut delta);
    delta.reset();
    assert!(!phases.wants_frame());

    // S6: start 14 concurrent disjoint ranges (> old INITIAL_SLOTS = 8), perform
    // a middle split via both `set_palette` and partial `fade_palette`, retarget
    // via `ActionCx`, step mid-fade, and settle — strictly ZERO heap allocations!
    let t1 = t0 + Duration::from_secs(1);
    let action_fwd = Action::new(st, (1, from), fade_reducer);
    let action_rev = Action::new(st, (1, to), fade_reducer);
    let block_to = [to; 16];
    let split_to = [entry([0.5, 0.5, 0.5, 1.0]); 4];
    let (allocs, ()) = allocations(|| {
        phases.lease().fire(&action_fwd, ());
        for idx in 0..14_u16 {
            let base = 32 + idx * 24;
            phases
                .lease()
                .fade_palette(base, &block_to, Duration::from_millis(180), Curve::EASE)
                .unwrap();
        }
        assert_eq!(phases.active_animations(), 15);
        phases.frame_sampled(false, t1, &mut delta);
        delta.reset();

        // Middle-split range 32..48 with an explicit `set_palette` on 36..40,
        // and middle-split range 56..72 with a partial `fade_palette` on 60..64.
        phases.lease().set_palette(36, &split_to).unwrap();
        phases
            .lease()
            .fade_palette(60, &split_to, Duration::from_millis(120), Curve::Linear)
            .unwrap();
        assert_eq!(phases.active_animations(), 18);

        for ms in [16_u64, 32, 50] {
            phases.frame_sampled(false, t1 + Duration::from_millis(ms), &mut delta);
            delta.reset();
        }
        phases.lease().fire(&action_rev, ());
        for ms in [66_u64, 100, 150, 260] {
            phases.frame_sampled(false, t1 + Duration::from_millis(ms), &mut delta);
            delta.reset();
        }
    });
    assert_eq!(
        allocs, 0,
        "14+ concurrent blocks, middle splits, retarget, and settle must allocate zero bytes"
    );
    assert!(!phases.wants_frame());
    let lease = phases.lease();
    assert_eq!(*lease.state(st).unwrap().fired.get(&lease), 3);

    // M10: pin exact `size_of::<Phases>()` (no silent struct growth), per
    // build: a debug build's ids carry a tag a release build's do not. The
    // sizes, and what each re-pin added, are in `support/phases_size.rs`.
    #[cfg(all(debug_assertions, not(any(feature = "mutants", feature = "counters"))))]
    assert_eq!(
        std::mem::size_of::<Phases>(),
        phases_size::PHASES_BYTES,
        "Phases size must stay pinned at {} B",
        phases_size::PHASES_BYTES
    );
    #[cfg(not(any(debug_assertions, feature = "mutants", feature = "counters")))]
    assert_eq!(
        std::mem::size_of::<Phases>(),
        phases_size::PHASES_BYTES_RELEASE,
        "Phases size in a release build must stay pinned at {} B",
        phases_size::PHASES_BYTES_RELEASE
    );
    #[cfg(all(debug_assertions, feature = "mutants", not(feature = "counters")))]
    assert_eq!(
        std::mem::size_of::<Phases>(),
        phases_size::PHASES_BYTES_MUTANTS,
        "Phases size under mutants feature must stay pinned at {} B",
        phases_size::PHASES_BYTES_MUTANTS
    );
}

/// The fade mirror holds every theme slot and the headers of a theme's
/// blocks: 56 blocks of 17 slots fading at once (a theme's three ambient
/// blocks and 53 fixed ones) and one more ending at the last theme slot
/// start, step and settle with no allocation, once the first fade has made
/// the mirror.
#[test]
fn a_fade_of_every_theme_block_up_to_the_last_theme_slot_allocates_nothing() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let from = entry([0.0, 0.2, 0.4, 1.0]);
    let to = entry([1.0, 0.8, 0.6, 1.0]);
    // The painter holds every theme slot, as a window's does once its
    // blocks are written.
    let init = vec![from; usize::from(PALETTE_FADE_SLOTS)];
    phases.lease().set_palette(0, &init).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    // The first fade makes the mirror.
    phases
        .lease()
        .fade_palette(0, &[to], Duration::from_millis(50), Curve::Linear)
        .unwrap();
    for ms in [16_u64, 100] {
        phases.frame_sampled(false, t0 + Duration::from_millis(ms), &mut delta);
        delta.reset();
    }
    assert!(!phases.wants_frame());

    let block = [to; 17];
    let t1 = t0 + Duration::from_secs(1);
    let (allocs, ()) = allocations(|| {
        for k in 0..56_u16 {
            phases
                .lease()
                .fade_palette(1 + 17 * k, &block, Duration::from_millis(180), Curve::EASE)
                .unwrap();
        }
        phases
            .lease()
            .fade_palette(
                PALETTE_FADE_SLOTS - 17,
                &block,
                Duration::from_millis(180),
                Curve::EASE,
            )
            .unwrap();
        assert_eq!(phases.active_animations(), 57);
        for ms in [16_u64, 90, 200] {
            phases.frame_sampled(false, t1 + Duration::from_millis(ms), &mut delta);
            delta.reset();
        }
    });
    assert_eq!(
        allocs, 0,
        "57 theme blocks fading at once, the last ending at slot {PALETTE_FADE_SLOTS}, allocate nothing"
    );
    assert!(!phases.wants_frame());
}

/// What making a window with `Config::default()` allocates, pinned (F-747).
/// A window reserves much of its frames' room from its declared node count
/// when it is made (F-519's Props asks and F-742's refit, deferred and
/// per-node lists among them), and room for 512 marks (2,048 bytes, so a
/// feel switch's first burst of writes grows nothing); no frame, timing row
/// or allocation row sees that, so each such reservation changes this
/// figure and names its cost in the change that makes it. The second window
/// is counted, so the process's and the thread's one-time setup stays out.
/// Pinned in a debug build (a debug build adds fields to some elements),
/// with the default features and with `mutants` alone, as
/// `size_of::<Phases>()` is: the floor runs this binary on kui-core alone in
/// both. F-746 added the lanes' eight work lists, a node each: 397,024 bytes
/// more in a debug build (each id carries a tag) and about 276 KiB in a
/// release one, and three allocations net, as the root's first marks no
/// longer grow them. The three pools of boxes used again are an allocation
/// each, 88 bytes while they are empty. The constraints kept for sleeping
/// nodes are a list in the layout's boxed scratch: 24 bytes. The last
/// dispatch's clock sample, which a Build reads, sits in the painter's
/// boxed time: 16 bytes. The window's locale facts are one allocation of
/// 64 bytes, and their three source ids widen the read edges' four
/// per-source columns by 63 bytes: 127 bytes. The window's series range table
/// (its ranges, plot rows, counters and the flag every frame tests) sits in the
/// animations' box: 160 bytes more there, and no allocation until a chart
/// writes. Paint's series lookups add 120 bytes to it: the ranges and plots
/// become slot lists (each with its vacant list), a node's chains are found
/// from a list by node index and a plot from a list by row index, and paint's
/// lookups are counted; still no allocation until a chart writes. Counting
/// over-dense series (`RangeStats::dense`) adds 8 bytes to that counter table
/// in the animations' box, still with no allocation until a chart writes. The
/// list of ranges a new x scale leaves to check adds 24 bytes there, and
/// allocates in the first frame that changes a plot's x scale. The
/// three `u32` awake counters inside the boxed `Painter` add 16 bytes in the
/// default build (8 bytes under `mutants`, filling existing padding) and 0
/// bytes to `Phases`.
#[test]
fn a_default_window_is_made_with_a_pinned_room() {
    drop(Phases::new(Config::default(), || {}, ()));
    let before = Snapshot::now();
    let phases = Phases::new(Config::default(), || {}, ());
    let since = Snapshot::now().since(before);
    drop(phases);
    let made = (0..REGIONS).fold(Counts::ZERO, |sum, region| sum.plus(since.region(region)));
    let room = (made.allocs, made.alloc_bytes, made.dealloc_bytes);
    #[cfg(all(debug_assertions, not(any(feature = "mutants", feature = "counters"))))]
    assert_eq!(
        room,
        (93, 3_073_767, 0),
        "Phases::new(Config::default()): allocations, bytes allocated, bytes freed"
    );
    #[cfg(all(debug_assertions, feature = "mutants", not(feature = "counters")))]
    assert_eq!(
        room,
        (93, 3_188_455, 0),
        "Phases::new(Config::default()) under mutants: allocations, bytes allocated, bytes freed"
    );
    let _ = room;
}

/// Lowering `Config::shown` from 4,096 to 1,024 saves the 14 single-page awake
/// lists (`176 B/slot` debug, `124 B/slot` release over 3,072 slots) plus
/// `Layout::{touched, resized}` at `(2 * 1,024).min(4,096)` (`40 B/slot` debug,
/// `32 B/slot` release over 2,048 slots), with zero change to `deferred` or
/// `props_asks` (both capped at 1,024).
#[test]
fn a_reduced_shown_window_saves_the_exact_frame_room() {
    drop(Phases::new(Config::default(), || {}, ()));
    let measure = |cfg: Config| {
        let before = Snapshot::now();
        let phases = Phases::new(cfg, || {}, ());
        let since = Snapshot::now().since(before);
        drop(phases);
        (0..REGIONS).fold(0_u64, |sum, r| sum + since.region(r).alloc_bytes)
    };
    let full = measure(Config::default());
    let reduced = measure(Config::default().with_shown(1_024));
    let expected: u64 = if cfg!(debug_assertions) {
        3_072 * 176 + 2_048 * 40
    } else {
        3_072 * 124 + 2_048 * 32
    };
    assert_eq!(
        full - reduced,
        expected,
        "full={full} reduced={reduced} expected={expected}"
    );
}

/// The bodies [`unmounting_a_whole_sleeping_page_allocates_nothing`] mounts.
mod sleeping_page {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use kui_core::layout::{Constraints, Size};
    use kui_core::phase::{Body, BuildCx, MeasureCx, PaintCx, PlaceCx, Rd, lane};
    use kui_records::Paint;

    /// The root: its children are shown until `sleep` is set, and its
    /// next Build puts them all to sleep.
    pub(super) struct SleepChildren {
        pub(super) sleep: Arc<AtomicBool>,
        pub(super) slept: bool,
    }
    impl Body for SleepChildren {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if !self.sleep.load(Ordering::Relaxed) {
                return;
            }
            let children: Vec<_> = cx
                .nodes()
                .children(cx.node())
                .into_iter()
                .flatten()
                .collect();
            for &page in &children {
                cx.set_child_awake(page, false);
            }
            self.slept = true;
        }

        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            if !self.slept {
                let c = cx.constraints();
                let mut child = cx.first_child();
                while let Some(at) = child {
                    cx.measure(at, c);
                    child = cx.next_sibling(at);
                }
            }
            cx.constraints().max
        }
    }

    /// A page: its rows in a column.
    pub(super) struct Column;
    impl Body for Column {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let c = Constraints::loose(cx.constraints().max);
            let mut child = cx.first_child();
            while let Some(at) = child {
                cx.measure(at, c);
                child = cx.next_sibling(at);
            }
            cx.constraints().max
        }

        fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
            let mut y = 0.0;
            let mut child = cx.first_child();
            while let Some(at) = child {
                cx.place(at, 0.0, y);
                y += cx.child_size(at).height;
                child = cx.next_sibling(at);
            }
        }
    }

    /// A row: a square that paints.
    pub(super) struct Leaf;
    impl Body for Leaf {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
            Size::new(10.0, 10.0)
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            cx.fill_rect([0.0, 0.0, 10.0, 10.0], Paint::slot(1));
        }
    }
}

/// Unmounting a whole 400-node sleeping page under `shown: Some(64)` allocates
/// nothing once `gone` and `spare_bodies` are warmed (both start empty in a
/// fresh window). The page's rows are segment roots, measured, placed and
/// painted awake, then put to sleep, and the test checks that they sleep.
/// Their segments left the painter when they slept (`removed`, in that
/// frame); the unmount frees their 400 origin rows into `removed_rows`,
/// which the frame that mounted them sized to the table's slots.
#[test]
fn unmounting_a_whole_sleeping_page_allocates_nothing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use kui_core::node::{LaneBits, MountSpec, NodeKind, SegmentSpec};
    use kui_core::slots::At;
    use sleeping_page::{Column, Leaf, SleepChildren};

    let cfg = Config {
        nodes: 512,
        ..Config::default().with_shown(64)
    };
    let sleep = Arc::new(AtomicBool::new(false));
    let mut phases = Phases::new(
        cfg,
        || {},
        SleepChildren {
            sleep: Arc::clone(&sleep),
            slept: false,
        },
    );
    phases.set_viewport(800, 600, 1.0);
    let plain = MountSpec::new(NodeKind::new(1));
    let roots = plain.segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    let paint_lane = LaneBits::from_bits(1 << PAINT);
    let mut delta = FrameDelta::with_capacity(CAP);
    // Warm the pre-existing `Phases::gone` list and `spare_bodies` pool
    // shelf with one 400-node unmount before measuring the sleeping page.
    let warm = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease.mount(Some(root), At::End, plain, Leaf).unwrap()
    };
    phases.frame(false, &mut delta);
    {
        let mut lease = phases.lease();
        for _ in 0..400 {
            lease.mount(Some(warm), At::End, plain, Leaf).unwrap();
        }
    }
    delta.reset();
    phases.frame(false, &mut delta);
    phases.lease().unmount(warm).unwrap();

    let page = {
        let mut lease = phases.lease();
        let root = lease.root();
        lease.mount(Some(root), At::End, plain, Column).unwrap()
    };
    delta.reset();
    phases.frame(false, &mut delta);
    let rows: Vec<_> = {
        let mut lease = phases.lease();
        (0..400)
            .map(|_| lease.mount(Some(page), At::End, roots, Leaf).unwrap())
            .collect()
    };
    let before = phases.visits();
    delta.reset();
    phases.frame(false, &mut delta);
    let [_, measures, places, paints_run, _] = lane_counts(&phases, before);
    assert!(
        measures >= 400 && places >= 400 && paints_run >= 400,
        "the awake page's rows were not all laid out and painted: {measures} Measures, \
         {places} Places, {paints_run} Paints"
    );

    // A Paint mark reaches an awake row, and none that sleeps.
    let marked = |phases: &mut Phases, delta: &mut FrameDelta| {
        {
            let mut lease = phases.lease();
            for &row in &rows {
                lease.dirty(row, paint_lane);
            }
        }
        let before = phases.visits();
        delta.reset();
        phases.frame(false, delta);
        lane_counts(phases, before)[3]
    };
    assert_eq!(
        marked(&mut phases, &mut delta),
        400,
        "the rows paint while awake"
    );
    sleep.store(true, Ordering::Relaxed);
    {
        let mut lease = phases.lease();
        let root = lease.root();
        lease.dirty(root, LaneBits::from_bits(1 << BUILD));
    }
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(marked(&mut phases, &mut delta), 0, "the page sleeps");

    let before = Snapshot::now();
    phases.lease().unmount(page).unwrap();
    let since = Snapshot::now().since(before);
    let allocs = (0..REGIONS).fold(0_u64, |sum, r| sum + since.region(r).allocs);
    assert_eq!(allocs, 0, "unmounting a 400-node sleeping page allocated");
}

/// Drive frames the way a host does, only when the core asks, and return how
/// many ran before it stopped asking (bounded so a wedge fails, not hangs).
fn run_until_idle(phases: &mut Phases, delta: &mut FrameDelta, mut t: Instant) -> (u32, Instant) {
    let mut frames = 0;
    while frames < 1_000 && phases.wants_frame_at(t) {
        delta.reset();
        phases.frame_sampled(false, t, delta);
        frames += 1;
        t += Duration::from_nanos(8_333_333);
    }
    (frames, t)
}

#[test]
fn a_palette_fade_alone_reaches_its_end_and_clears_wants_frame() {
    // Review S4 item 1 (the wedge): with no S-anim entry and no band, the
    // fade's frame pass must still run, or `wants_frame` stays true forever.
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [entry([0.1, 0.2, 0.3, 1.0]), entry([0.0, 0.5, 0.0, 1.0])];
    let b = [entry([0.9, 0.8, 0.7, 1.0]), entry([0.5, 0.0, 0.5, 0.5])];
    phases.lease().set_palette(4, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);
    assert!(!phases.wants_frame());

    let dur = Duration::from_millis(100);
    phases
        .lease()
        .fade_palette(4, &b, dur, Curve::Linear)
        .unwrap();
    assert_eq!(phases.active_animations(), 1);
    let mut last = None;
    let mut t = t0 + Duration::from_millis(16);
    let mut frames = 0;
    while frames < 1_000 && phases.wants_frame_at(t) {
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
        if let Some(e) = delta_palette_at(&delta, 4) {
            last = Some(e);
        }
        frames += 1;
        t += Duration::from_nanos(8_333_333);
    }
    // 100 ms at 120 Hz with one period of lead-in: 12 frames, never 1,000.
    assert!(
        (11..=13).contains(&frames),
        "a lone palette fade ran {frames} frames"
    );
    assert_eq!(last, Some(b[0]), "the last frame wrote the exact target");
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
    assert!(!phases.wants_frame_at(t));
    assert_eq!(phases.pending_class_at(t), DemandClass::None);
    assert_eq!(phases.next_anim_deadline(t), None);
}

#[test]
fn reduce_motion_through_the_os_cap_snaps_a_palette_fade() {
    // Review S4 item 3: the effective mode also changes through
    // `set_motion_cap`, so Reduce Motion stops a cross-fade.
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [entry([0.1, 0.2, 0.3, 1.0])];
    let b = [entry([0.8, 0.7, 0.6, 1.0])];
    phases.lease().set_palette(2, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);

    let dur = Duration::from_millis(400);
    phases
        .lease()
        .fade_palette(2, &b, dur, Curve::Linear)
        .unwrap();
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(16), &mut delta);
    let mid = delta_palette_at(&delta, 2).unwrap();
    assert_ne!(mid, b[0]);
    assert_eq!(phases.active_animations(), 1);

    phases.set_motion_cap(MotionMode::Off);
    assert_eq!(phases.motion_mode(), MotionMode::Off);
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(phases.next_anim_deadline(t0), None);
    let (frames, _) = run_until_idle(&mut phases, &mut delta, t0 + Duration::from_millis(24));
    assert_eq!(frames, 1, "one frame publishes the snapped target");
    assert_eq!(delta_palette_at(&delta, 2), Some(b[0]));

    // Under the cap an app's Full asks nothing new: a fade snaps at once.
    phases.set_motion_mode(MotionMode::Full);
    assert_eq!(phases.motion_mode(), MotionMode::Off);
    phases
        .lease()
        .fade_palette(2, &a, dur, Curve::Linear)
        .unwrap();
    assert_eq!(phases.active_animations(), 0);
    let (frames, _) = run_until_idle(&mut phases, &mut delta, t0 + Duration::from_millis(40));
    assert_eq!(frames, 1);
    assert_eq!(delta_palette_at(&delta, 2), Some(a[0]));

    // Lifting the cap lets cross-fades run again.
    phases.set_motion_cap(MotionMode::Full);
    phases
        .lease()
        .fade_palette(2, &b, dur, Curve::Linear)
        .unwrap();
    assert_eq!(phases.active_animations(), 1);
}

#[test]
fn a_covered_window_snaps_palette_fades_and_asks_no_animation_frame() {
    // Review S3 with S4 item 4: a covered window cannot show a cross-fade.
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let a = [entry([0.1, 0.2, 0.3, 1.0])];
    let b = [entry([0.8, 0.7, 0.6, 1.0])];
    phases.lease().set_palette(2, &a).unwrap();
    phases.frame_sampled(false, t0, &mut delta);

    let dur = Duration::from_millis(400);
    phases
        .lease()
        .fade_palette(2, &b, dur, Curve::Linear)
        .unwrap();
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(16), &mut delta);
    assert_eq!(phases.active_animations(), 1);

    phases.set_occluded(true);
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(24)),
        None
    );
    // A fade started under the cover is an instant write.
    phases
        .lease()
        .fade_palette(3, &a, dur, Curve::Linear)
        .unwrap();
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(phases.next_anim_deadline(t0 + Duration::from_secs(5)), None);

    phases.set_occluded(false);
    let (frames, _) = run_until_idle(&mut phases, &mut delta, t0 + Duration::from_secs(10));
    assert_eq!(frames, 1, "one frame back publishes both final values");
    assert_eq!(delta_palette_at(&delta, 2), Some(b[0]));
    assert_eq!(delta_palette_at(&delta, 3), Some(a[0]));
}
