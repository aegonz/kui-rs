//! Integration, policy, pacing, culling, §3.5 theme-switch, and zero-allocation
//! proofs for `WFX2` (§5 Looping Drifts, `Feel::idles()`, `Feel::still()`,
//! `Scope::ambient_gen`, `Themes::{set_ambient_idle, ambient_idle}`, and the
//! 10:01 & 10:06 EST Owner Rulings).

use std::time::{Duration, Instant};

use kui_core::anim::{Curve, LoopSpec, LoopWave, MotionMode, PerceptualQuantum};
use kui_core::cells::Local;
use kui_core::input::{Button as PointerButton, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::{Flex, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PROPS, Phases,
    PropsCx, Rd, StateId, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{
    DeltaCapacity, EmitterKind, EmitterRec, FrameDelta, KindId, Layer, PresentTime, RowIndex,
    SegmentId,
};
use kui_widgets::feel::fidelity;
use kui_widgets::fx::{
    AMBIENT_DRIFT_SLOT, Ambient, AmbientKind, Anchor, Blend, EffectRecipe, EffectSet, Emitter,
    FX_REACH, MIN_AMBIENT_PERIOD_MS, Sprite, States,
};
use kui_widgets::probe::{FEEL as PROBE_FEEL, THEME};
use kui_widgets::theme::Token;
use kui_widgets::{
    Button, ButtonBody, Component, Cue, Feel, Finish, Look, Mute, Part, Scroll, ScrollState, State,
    Toggle, ToggleBody, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 512,
    edits: 256,
    ids: 512,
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

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if phases.body::<B>(id).is_some() {
            out.push(id);
        }
        if let Some(children) = phases.nodes().children(id) {
            let mut kids: Vec<_> = children.into_iter().collect();
            kids.reverse();
            stack.extend(kids);
        }
    }
    out
}

fn down(at: Point, t: Instant) -> Input {
    Input::Down {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t),
    }
}

fn up(at: Point, t: Instant) -> Input {
    Input::Up {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t),
    }
}

fn move_to(at: Point, t: Instant) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(t),
    }
}

fn feed(phases: &mut Phases, at: Instant, inputs: &[Input]) {
    let mut p = Pending::default();
    for &input in inputs {
        p.push(input);
    }
    phases.dispatch(&mut p, at);
}

fn step_ns(
    phases: &mut Phases,
    full: bool,
    at: Instant,
    t0: Instant,
    ns0: u64,
    delta: &mut FrameDelta,
) -> kui_core::phase::Frame {
    delta.reset();
    let elapsed = u64::try_from(at.saturating_duration_since(t0).as_nanos()).unwrap_or(u64::MAX);
    delta.target = PresentTime {
        host_ns: ns0.saturating_add(elapsed),
    };
    phases.frame_sampled(full, at, delta)
}

// ---------------------------------------------------------------------------
// Shared static ambient recipes & feels
// ---------------------------------------------------------------------------

static DRIFT_IDLE_A: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 8,
            speed: [6.0, 18.0],
            cone: [240.0, 300.0],
            gravity: -4.0,
            drag: 1.0,
            size: [6.0, 2.0],
            fade: Curve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_000,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};

static DRIFT_IDLE_B: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Ring {
            from: 4.0,
            to: 24.0,
            width: [2.0, 0.5],
            ease: Curve::EaseOut,
            fade: Curve::Linear,
            token: Token::Success,
            blend: Blend::Over,
        },
        period_ms: 1_600,
        anchor: Anchor::Center,
        reach: 40.0,
    },
};

static DRIFT_SELECTED_OR_FOCUS: Ambient = Ambient {
    when: States::SELECTED.union(States::FOCUS),
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 12,
            speed: [10.0, 24.0],
            cone: [0.0, 360.0],
            gravity: 0.0,
            drag: 1.5,
            size: [5.0, 1.5],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 1_500,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};

static PULSE_IDLE: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Pulse {
        opacity: [0.85, 1.0],
        period_ms: 2_000,
        curve: Curve::EaseInOut,
    },
};

static CUE_BURST: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 16,
        speed: [40.0, 120.0],
        cone: [0.0, 360.0],
        gravity: 200.0,
        drag: 2.0,
        size: [4.0, 1.0],
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: 350,
    anchor: Anchor::Center,
    reach: 64.0,
};

static FX_DRIFT_A: EffectSet = EffectSet::NONE
    .ambient(&DRIFT_IDLE_A)
    .on(Cue::Activate, &CUE_BURST);
static FX_DRIFT_B: EffectSet = EffectSet::NONE.ambient(&DRIFT_IDLE_B);
static FX_DRIFT_SEL_FOCUS: EffectSet = EffectSet::NONE.ambient(&DRIFT_SELECTED_OR_FOCUS);
static FX_PULSE_IDLE: EffectSet = EffectSet::NONE.ambient(&PULSE_IDLE);
static FX_CUE_ONLY: EffectSet = EffectSet::NONE.on(Cue::Activate, &CUE_BURST);

static FEEL_DRIFT_A: Feel = PROBE_FEEL
    .derive("DriftA")
    .fx(Part::Key, Finish::Neutral, &FX_DRIFT_A);
static FEEL_DRIFT_B: Feel = PROBE_FEEL
    .derive("DriftB")
    .fx(Part::Key, Finish::Neutral, &FX_DRIFT_B);
static FEEL_DRIFT_SEL_FOCUS: Feel =
    PROBE_FEEL
        .derive("DriftSelFocus")
        .fx(Part::Key, Finish::Neutral, &FX_DRIFT_SEL_FOCUS);
static FEEL_PULSE: Feel =
    PROBE_FEEL
        .derive("PulseOnly")
        .fx(Part::Key, Finish::Neutral, &FX_PULSE_IDLE);
static FEEL_STILL_FROM_DRIFT: Feel = FEEL_DRIFT_A.derive("StillDrift").still();
static FEEL_CLEARED_DRIFT: Feel =
    FEEL_DRIFT_A
        .derive("ClearedDrift")
        .fx(Part::Key, Finish::Neutral, &EffectSet::NONE);
static FEEL_CUE_ONLY: Feel =
    PROBE_FEEL
        .derive("CueOnly")
        .fx(Part::Key, Finish::Neutral, &FX_CUE_ONLY);

const _: () = assert!(PROBE_FEEL.fits() && PROBE_FEEL.idles());
const _: () = assert!(FEEL_DRIFT_A.fits() && !FEEL_DRIFT_A.idles());
const _: () = assert!(FEEL_DRIFT_B.fits() && !FEEL_DRIFT_B.idles());
const _: () = assert!(FEEL_PULSE.fits() && !FEEL_PULSE.idles());
const _: () = assert!(
    FEEL_STILL_FROM_DRIFT.fits()
        && FEEL_STILL_FROM_DRIFT.idles()
        && FEEL_STILL_FROM_DRIFT.is_still()
);
const _: () = assert!(FEEL_CLEARED_DRIFT.fits() && FEEL_CLEARED_DRIFT.idles());
const _: () = assert!(FEEL_CUE_ONLY.fits() && FEEL_CUE_ONLY.idles());

// ---------------------------------------------------------------------------
// 1. Feel::idles(), Feel::still(), States bitset, and compile-time validation
// ---------------------------------------------------------------------------

#[test]
fn feel_idles_still_states_and_ambient_validation() {
    // States bitset operations and matching.
    let s = States::IDLE | State::Hover | States::FOCUS;
    assert!(s.matches(State::Idle, false));
    assert!(s.matches(State::Hover, false));
    assert!(!s.matches(State::Pressed, false));
    assert!(s.matches(State::Pressed, true));
    assert!(s.contains_focus());
    assert!(!States::EMPTY.matches(State::Idle, true));

    // Invalid Ambient declarations rejected by `fits()`.
    let empty_when = Ambient {
        when: States::EMPTY,
        kind: DRIFT_IDLE_A.kind,
    };
    assert!(!empty_when.fits());

    let too_fast_drift = Ambient {
        when: States::IDLE,
        kind: AmbientKind::Drift {
            emitter: Emitter::Ring {
                from: 2.0,
                to: 8.0,
                width: [1.0, 1.0],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Accent,
                blend: Blend::Over,
            },
            period_ms: MIN_AMBIENT_PERIOD_MS - 1,
            anchor: Anchor::Center,
            reach: 16.0,
        },
    };
    assert!(!too_fast_drift.fits());

    let over_reach = Ambient {
        when: States::IDLE,
        kind: AmbientKind::Drift {
            emitter: Emitter::Ring {
                from: 2.0,
                to: 8.0,
                width: [1.0, 1.0],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Accent,
                blend: Blend::Over,
            },
            period_ms: 500,
            anchor: Anchor::Center,
            reach: FX_REACH + 1.0,
        },
    };
    assert!(!over_reach.fits());

    let clear_token = Ambient {
        when: States::IDLE,
        kind: AmbientKind::Drift {
            emitter: Emitter::Ring {
                from: 2.0,
                to: 8.0,
                width: [1.0, 1.0],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Clear,
                blend: Blend::Over,
            },
            period_ms: 500,
            anchor: Anchor::Center,
            reach: 16.0,
        },
    };
    assert!(!clear_token.fits());

    let inverted_pulse = Ambient {
        when: States::IDLE,
        kind: AmbientKind::Pulse {
            opacity: [0.9, 0.4],
            period_ms: 1_000,
            curve: Curve::Linear,
        },
    };
    assert!(!inverted_pulse.fits());
    assert!(PULSE_IDLE.fits() && PULSE_IDLE.is_pulse() && !PULSE_IDLE.is_drift());
    assert!(DRIFT_IDLE_A.fits() && DRIFT_IDLE_A.is_drift() && !DRIFT_IDLE_A.is_pulse());

    // Feel::still() suppresses both ambient drifts and chassis motion.
    #[derive(PartialEq)]
    struct SingleBtn;
    impl Component for SingleBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let still_id = themes.add_feel(&mut lease, &FEEL_STILL_FROM_DRIFT);
        themes.set_feel(&mut lease, still_id);
        themes
    };
    let mut phases = unrooted.root(themes.root(SingleBtn));
    phases.set_viewport(200, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    step_ns(&mut phases, true, t0, t0, 1_000_000_000, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert!(!phases.wants_frame_at(t0));
    assert_eq!(phases.next_anim_deadline(t0), None);
}

// ---------------------------------------------------------------------------
// 2. AmbientKind::Pulse gated off until R5 (w-design ruling 10)
// ---------------------------------------------------------------------------

#[test]
fn ambient_pulse_is_gated_off_until_r5_and_retires_prior_drift() {
    const {
        assert!(
            !fidelity::AMBIENT_PULSES,
            "w-design ruling 10: ambient pulses stay off until R5 dirty-subtree row resolve"
        );
    }

    #[derive(PartialEq)]
    struct SingleBtn;
    impl Component for SingleBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, pulse_id) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let drift_id = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        let pulse_id = themes.add_feel(&mut lease, &FEEL_PULSE);
        themes.set_feel(&mut lease, drift_id);
        (themes, pulse_id)
    };
    let mut phases = unrooted.root(themes.root(SingleBtn));
    phases.set_viewport(200, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 2_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Switch Drift -> Pulse: Drift retires cleanly and Pulse starts 0 loops / 0 frames.
    themes.set_feel(&mut phases.lease(), pulse_id);
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(50),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert!(!phases.wants_frame_at(t0 + Duration::from_millis(100)));
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_millis(100)),
        None
    );
}

// ---------------------------------------------------------------------------
// 3. State-bound Drift + >4 simultaneous drifts (no 8/4 per-window cap)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ToggleState {
        checked: Local<bool>,
    }
}

fn flip_toggle(cx: &mut ActionCx<'_>, st: StateId<ToggleState>, (): (), (): ()) {
    cx.update(st, |s, m| {
        s.checked.edit(m, |v| *v = !*v);
    });
}

#[test]
fn state_bound_drift_lifecycle_and_more_than_four_drifts_allowed() {
    #[derive(PartialEq)]
    struct ToggleScreen {
        st: StateId<ToggleState>,
        act: Action<ToggleState, (), ()>,
    }
    impl Component for ToggleScreen {
        fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let checked = *rd.local(&rd.state(self.st).checked);
            ui.add(Toggle::new(checked, self.act));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, st, act) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let f_id = themes.add_feel(&mut lease, &FEEL_DRIFT_SEL_FOCUS);
        themes.set_feel(&mut lease, f_id);
        let st = lease.insert_state(|cx| ToggleState {
            checked: cx.local(false),
        });
        let act = Action::new(st, (), flip_toggle);
        (themes, st, act)
    };
    let mut phases = unrooted.root(themes.root(ToggleScreen { st, act }));
    phases.set_viewport(240, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 5_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);

    // Idle & unfocused: 0 emitters, 0 frames wanted.
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert!(!phases.wants_frame_at(t0));

    let tog = nodes_of::<ToggleBody<Action<ToggleState, (), ()>>>(&phases)[0];
    let rect = phases.abs_rect(tog).unwrap();
    let pt = Point::new(rect[0] + 6.0, rect[1] + 6.0);
    let tog_row = phases
        .origin_row(tog)
        .and_then(|p| RowIndex::new(p.index()).ok())
        .expect("toggle origin_row");

    // Click -> Selected: starts life_ms == 0 drift on origin_row, core-stamped non-zero start_ns.
    let t1 = t0 + Duration::from_millis(50);
    feed(&mut phases, t1, &[down(pt, t1), up(pt, t1)]);
    step_ns(&mut phases, false, t1, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 1);
    let seg_id = phases.band_segment_id().expect("band segment");
    let emitted = band_records_in(&delta, seg_id).expect("drift published");
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].life_ms(), 0);
    assert_eq!(emitted[0].kind(), Some(EmitterKind::Burst));
    assert_eq!(RowIndex::new(emitted[0].row), Ok(tog_row));
    assert_eq!(emitted[0].start_time_ns(), ns0 + 50_000_000);

    // Intermediate frame writes ZERO FrameDelta segments while drift stays live.
    let t2 = t0 + Duration::from_millis(100);
    let f2 = step_ns(&mut phases, false, t2, t0, ns0, &mut delta);
    assert!(!f2.shown);
    assert!(delta.is_empty());
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Click again -> Deselected (Idle): retires drift cleanly!
    let t3 = t0 + Duration::from_millis(200);
    feed(&mut phases, t3, &[down(pt, t3), up(pt, t3)]);
    step_ns(&mut phases, false, t3, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(delta.removed(), &[seg_id]);

    // 10:01 EST ruling: NO 8/4 per-window policy cap! Mount 8 simultaneous drifting buttons (> 4).
    #[derive(PartialEq)]
    struct EightDrifts {
        extra_scope: Look,
    }
    impl Component for EightDrifts {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.column(Flex::column().gap(4.0), |ui| {
                for i in 0..4_u64 {
                    ui.key(i).add(Button::new(()));
                }
                ui.look(self.extra_scope, |ui| {
                    for i in 4..8_u64 {
                        ui.key(i).add(Button::new(()));
                    }
                });
            });
        }
    }
    let mut unrooted8 = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes8, extra_scope) = {
        let mut lease = unrooted8.lease();
        let themes = THEME.install(&mut lease);
        let f_a = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        let f_b = themes.add_feel(&mut lease, &FEEL_DRIFT_B);
        themes.set_feel(&mut lease, f_a);
        let extra = themes.add_scope(&mut lease, Some(f_b));
        (themes, extra)
    };
    let mut p8 = unrooted8.root(themes8.root(EightDrifts { extra_scope }));
    p8.set_viewport(320, 600, 1.0);
    let mut d8 = FrameDelta::with_capacity(CAP);
    step_ns(&mut p8, true, t0, t0, ns0, &mut d8);
    assert_eq!(
        p8.band_stats().live_emitters,
        8,
        "10:01 EST ruling: >4 simultaneous drifts must all be accepted with no 4-drift cap"
    );
    let seg8 = p8.band_segment_id().unwrap();
    let recs8 = band_records_in(&d8, seg8).unwrap();
    assert_eq!(recs8.len(), 8);
    assert!(recs8.iter().all(|r| r.life_ms() == 0));
}

// ---------------------------------------------------------------------------
// 4. Perceptual-step pacing: slow loop (±5% / 2 s), fast loop, loop + drag
// ---------------------------------------------------------------------------

#[test]
fn slow_loop_wakes_only_on_8bit_change_fast_runs_native_and_drag_samples_every_frame() {
    use std::sync::{Arc, Mutex};

    struct LoopProbe {
        log: Arc<Mutex<Vec<(u64, f32)>>>,
        ch: u16,
        t0: Instant,
    }
    impl Body for LoopProbe {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
            Size::new(40.0, 20.0)
        }
        fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
            if let Some(v) = cx.loop_value(self.ch)
                && let Some(st) = cx.sample_time()
            {
                let ms = u64::try_from(st.saturating_duration_since(self.t0).as_millis())
                    .unwrap_or(u64::MAX);
                self.log.lock().unwrap().push((ms, v));
            }
        }
    }

    // (a) Slow loop: ±5% opacity (`0.90..=1.0`, amplitude 0.05) over 2 s at 120 Hz.
    let t0 = Instant::now();
    let slow_spec = LoopSpec::new(
        LoopWave::Cosine {
            from: 0.90,
            to: 1.0,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    );
    let slow_log = Arc::new(Mutex::new(Vec::new()));
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(200, 120, 1.0);
    let node = {
        let mut lease = phases.lease();
        let root = lease.root();
        let n = lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(50)),
                LoopProbe {
                    log: Arc::clone(&slow_log),
                    ch: 0,
                    t0,
                },
            )
            .unwrap();
        lease.register_loop(n, 0, t0, slow_spec);
        n
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame_sampled(true, t0, &mut delta);

    let mut drawn_frames = 0u32;
    let mut last_drawn_q = slow_spec.sample_quantized(Duration::ZERO, 1.0);
    let vsync = Duration::from_nanos(8_333_333); // 120 Hz
    for i in 1..=240_u32 {
        let t = t0 + vsync * i;
        let expected_q = slow_spec.sample_quantized(t.saturating_duration_since(t0), 1.0);
        if phases.wants_frame_at(t) {
            delta.reset();
            phases.frame_sampled(false, t, &mut delta);
            drawn_frames += 1;
            let logged = slow_log.lock().unwrap().last().copied().unwrap().1;
            assert_eq!(logged, expected_q);
            last_drawn_q = logged;
        } else {
            // Every skipped frame must be bit-identical to the last drawn 8-bit value!
            assert_eq!(
                expected_q, last_drawn_q,
                "vsync #{i}: skipped frame diverged from last drawn 8-bit value"
            );
        }
    }
    assert!(
        drawn_frames > 20 && drawn_frames < 70,
        "±5% opacity over 2 s should wake ~51 times, not 240 (got {drawn_frames})"
    );

    // (b) Slow loop + active drag: every drag frame samples the slow loop at planned time!
    slow_log.lock().unwrap().clear();
    let drag_base = t0 + Duration::from_secs(3);
    for step in 0..10_u32 {
        let t = drag_base + vsync * step;
        // Simulate a drag causing a frame to be drawn on every 120 Hz vsync.
        phases
            .lease()
            .dirty(node, kui_core::node::LaneBits::from_bits(1 << PROPS));
        delta.reset();
        phases.frame_sampled(false, t, &mut delta);
    }
    assert_eq!(
        slow_log.lock().unwrap().len(),
        10,
        "every frame drawn during a drag must sample active loops at planned time"
    );

    // (c) Fast loop (0..=1 over 200 ms) wakes at full native 120 Hz refresh.
    let fast_spec = LoopSpec::new(
        LoopWave::Cosine { from: 0.0, to: 1.0 },
        Duration::from_millis(200),
        PerceptualQuantum::Color8Bit,
    );
    let fast_base = t0 + Duration::from_secs(5);
    phases.lease().register_loop(node, 1, fast_base, fast_spec);
    delta.reset();
    phases.frame_sampled(false, fast_base, &mut delta);
    let mut fast_wakes = 0u32;
    for i in 1..=24_u32 {
        let t = fast_base + vsync * i;
        if phases.wants_frame_at(t) {
            delta.reset();
            phases.frame_sampled(false, t, &mut delta);
            fast_wakes += 1;
        }
    }
    assert!(
        fast_wakes >= 22,
        "fast loop must run near native 120 Hz refresh (got {fast_wakes}/24)"
    );
}

// ---------------------------------------------------------------------------
// 5. Occluded(true) -> 0 frames -> Occluded(false) resumes on frame 1;
//    visible non-key keeps animating
// ---------------------------------------------------------------------------

#[test]
fn occluded_stops_completely_resumes_frame_1_and_non_key_keeps_animating() {
    #[derive(PartialEq)]
    struct DriftBtn;
    impl Component for DriftBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let d = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        themes.set_feel(&mut lease, d);
        themes
    };
    let mut phases = unrooted.root(themes.root(DriftBtn));
    phases.set_viewport(240, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    let seg_id = phases.band_segment_id().expect("drift segment");
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Visible non-key window (Input::Blur while !occluded) keeps animating (10:01 EST amendment)!
    let t_unfocused = t0 + Duration::from_millis(50);
    feed(
        &mut phases,
        t_unfocused,
        &[Input::Blur {
            stamp: Stamp::at(t_unfocused),
        }],
    );
    assert!(
        phases.next_anim_deadline(t_unfocused).is_some(),
        "visible non-key window must keep animating drifts"
    );
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Occlude: 0 frames wanted, 0 deadlines, 0 wakes across 10 s!
    phases.set_occluded(true);
    for sec in 1..=10_u64 {
        let t = t0 + Duration::from_secs(sec);
        assert!(
            !phases.wants_frame_at(t),
            "occluded window must request 0 frames at +{sec}s"
        );
        assert_eq!(
            phases.next_anim_deadline(t),
            None,
            "occluded window must schedule 0 wake deadlines at +{sec}s"
        );
    }

    // Un-occlude (after 0 frames while occluded): resumes immediately on frame 1
    // at current planned time with zero redundant segment rewrite!
    let t_res = t0 + Duration::from_secs(11);
    phases.set_occluded(false);
    assert!(phases.wants_frame_at(t_res));
    assert_eq!(phases.next_anim_deadline(t_res), Some(t_res));
    step_ns(&mut phases, false, t_res, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 1);

    // If a FULL resync ran while occluded (clearing the GPU band segment),
    // un-occluding re-emits the band segment on frame 1!
    phases.set_occluded(true);
    let t_occ_full = t0 + Duration::from_secs(12);
    step_ns(&mut phases, true, t_occ_full, t0, ns0, &mut delta);
    assert!(band_records_in(&delta, seg_id).is_none());
    phases.set_occluded(false);
    let t_res2 = t0 + Duration::from_secs(13);
    assert!(phases.wants_frame_at(t_res2));
    let f_res2 = step_ns(&mut phases, false, t_res2, t0, ns0, &mut delta);
    assert!(f_res2.shown);
    let recs = band_records_in(&delta, seg_id).expect("drift re-emitted on frame 1");
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].life_ms(), 0);
}

// ---------------------------------------------------------------------------
// 6. Clipped / scrolled out-of-view drift requests 0 frames until scrolled in
// ---------------------------------------------------------------------------

#[test]
fn scrolled_out_of_view_drift_requests_zero_frames_and_resumes_on_scroll_in() {
    #[derive(PartialEq)]
    struct ScrollDriftScreen(StateId<ScrollState>);
    impl Component for ScrollDriftScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.scroll(Scroll::new(self.0), |ui| {
                ui.column(Flex::column().gap(10.0), |ui| {
                    // Push the drifting button well below the 120 pt viewport (y > 400).
                    for i in 0..10_u64 {
                        ui.key(i).add(Button::new(()).fx(&EffectSet::NONE));
                    }
                    ui.add(Button::new(()).fx(&FX_DRIFT_A));
                });
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, scroll_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll_st = lease.insert_state(ScrollState::new);
        (themes, scroll_st)
    };
    let mut phases = unrooted.root(themes.root(ScrollDriftScreen(scroll_st)));
    phases.set_viewport(240, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 3_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);

    let seg_id = phases
        .band_segment_id()
        .expect("drifting button registered its band entry");
    // Out of view inside ScrollPort -> 0 frames, 0 deadlines, segment NOT emitted!
    assert!(band_records_in(&delta, seg_id).is_none());
    let t1 = t0 + Duration::from_secs(1);
    assert!(
        !phases.wants_frame_at(t1),
        "scrolled out-of-view drift must request 0 frames"
    );
    assert_eq!(phases.next_anim_deadline(t1), None);

    // Scroll down to bring the drifting button into view -> publishes on THAT scroll frame!
    let btns = nodes_of::<ButtonBody<()>>(&phases);
    let drift_btn = *btns.last().unwrap();
    let drift_rect = phases.abs_rect(drift_btn).unwrap();
    assert!(
        drift_rect[1] > 120.0,
        "drifting button must start below the 120 pt viewport (y={})",
        drift_rect[1]
    );
    let target_y = (drift_rect[1] - 40.0).max(0.0);
    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, target_y);
    let t2 = t0 + Duration::from_millis(1_100);
    let f_in = step_ns(&mut phases, false, t2, t0, ns0, &mut delta);
    assert!(f_in.shown);
    let recs = band_records_in(&delta, seg_id).expect("drift visible on scroll-in frame");
    assert_eq!(recs.len(), 1);
    assert!(phases.next_anim_deadline(t2).is_some());

    // Scroll back to top (0.0) -> drift culled again -> segment removed, 0 wakes!
    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 0.0);
    let t3 = t0 + Duration::from_millis(1_200);
    let f_out = step_ns(&mut phases, false, t3, t0, ns0, &mut delta);
    assert!(f_out.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(!phases.wants_frame_at(t0 + Duration::from_secs(2)));
    assert_eq!(phases.next_anim_deadline(t0 + Duration::from_secs(2)), None);
}

// ---------------------------------------------------------------------------
// 7. Mute::EFFECTS, Mute::AMBIENT, MotionMode::{Calm, Off}, OS motion cap
// ---------------------------------------------------------------------------

#[test]
fn mute_effects_mute_ambient_motion_modes_and_os_cap_control_drifts() {
    #[derive(PartialEq)]
    struct PolicyScreen;
    impl Component for PolicyScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let base = ui.current_look();
            ui.column(Flex::column().gap(6.0), |ui| {
                // 0: Normal drifting button (also has Cue::Activate burst).
                ui.add(Button::new(()));
                // 1: Mute::AMBIENT -> drift suppressed, Activate cue burst STILL plays!
                ui.look(base.mute(Mute::AMBIENT), |ui| {
                    ui.add(Button::new(()));
                });
                // 2: Mute::EFFECTS -> BOTH drift and Activate cue burst suppressed!
                ui.look(base.mute(Mute::EFFECTS), |ui| {
                    ui.add(Button::new(()));
                });
                // 3: Sealed drifting button (obeys MotionMode & OS cap).
                ui.look(Look::sealed(&FEEL_DRIFT_A), |ui| {
                    ui.add(Button::new(()));
                });
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let d = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        themes.set_feel(&mut lease, d);
        themes
    };
    let mut phases = unrooted.root(themes.root(PolicyScreen));
    phases.set_viewport(240, 300, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 4_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);

    // Only buttons 0 and 3 registered drifts (1 muted AMBIENT, 2 muted EFFECTS).
    assert_eq!(phases.band_stats().live_emitters, 2);
    let seg_id = phases.band_segment_id().unwrap();
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 2);

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 4);
    let click = |phases: &mut Phases, btn, t| {
        let r = phases.abs_rect(btn).unwrap();
        let pt = Point::new(r[0] + 5.0, r[1] + 5.0);
        // Move off the button after up so `States::IDLE` returns cleanly.
        feed(
            phases,
            t,
            &[down(pt, t), up(pt, t), move_to(Point::new(235.0, 295.0), t)],
        );
    };

    // Clicking button 1 (Mute::AMBIENT) still fires Cue::Activate one-shot burst!
    let t1 = t0 + Duration::from_millis(20);
    click(&mut phases, btns[1], t1);
    assert_eq!(phases.band_stats().live_emitters, 3);
    // Clicking button 2 (Mute::EFFECTS) fires nothing!
    click(&mut phases, btns[2], t0 + Duration::from_millis(30));
    assert_eq!(phases.band_stats().live_emitters, 3);
    // Expire the one-shot burst.
    step_ns(&mut phases, false, t1, t0, ns0, &mut delta);
    let t_exp = t0 + Duration::from_millis(500);
    step_ns(&mut phases, false, t_exp, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 2);

    // MotionMode::Calm hides both drifts (incl. sealed!) and stops wakes, while cues still play.
    themes.set_motion(&mut phases.lease(), MotionMode::Calm);
    let t_calm = t0 + Duration::from_millis(550);
    let f_calm = step_ns(&mut phases, false, t_calm, t0, ns0, &mut delta);
    assert!(f_calm.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(!phases.wants_frame_at(t0 + Duration::from_secs(2)));
    assert_eq!(phases.next_anim_deadline(t0 + Duration::from_secs(2)), None);
    // One-shot cue STILL plays under Calm!
    click(&mut phases, btns[0], t0 + Duration::from_millis(600));
    assert_eq!(phases.band_stats().live_emitters, 3); // 2 hidden drifts + 1 live cue
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(600),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(1_100),
        t0,
        ns0,
        &mut delta,
    );

    // MotionMode::Off blocks one-shots too, while preserving drifts for Full return.
    themes.set_motion(&mut phases.lease(), MotionMode::Off);
    click(&mut phases, btns[0], t0 + Duration::from_millis(1_150));
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(1_150),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 2); // 0 cues added

    // OS motion cap (Reduce Motion -> Calm) overrides app MotionMode::Full!
    phases.set_motion_cap(MotionMode::Calm);
    themes.set_motion(&mut phases.lease(), MotionMode::Full);
    assert_eq!(phases.motion_mode(), MotionMode::Calm);
    assert!(!phases.wants_frame_at(t0 + Duration::from_secs(2)));
    assert_eq!(phases.next_anim_deadline(t0 + Duration::from_secs(2)), None);

    // Lifting OS cap resumes both drifts (normal + sealed) on frame 1!
    phases.set_motion_cap(MotionMode::Full);
    let t_res = t0 + Duration::from_secs(3);
    assert!(phases.wants_frame_at(t_res));
    step_ns(&mut phases, false, t_res, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 2);
}

// ---------------------------------------------------------------------------
// 8. Opt-in 30 s ambient idle timeout (`None` by default)
// ---------------------------------------------------------------------------

#[test]
fn opt_in_ambient_idle_timeout_default_none_30s_pause_and_input_resume() {
    #[derive(PartialEq)]
    struct DriftBtn;
    impl Component for DriftBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        assert_eq!(
            themes.ambient_idle(&lease),
            None,
            "10:01 EST ruling: ambient idle timeout is opt-in (None by default)"
        );
        let d = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        themes.set_feel(&mut lease, d);
        themes
    };
    let mut phases = unrooted.root(themes.root(DriftBtn));
    phases.set_viewport(240, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    let seg_id = phases.band_segment_id().unwrap();

    // With default None, drift keeps running past 60 s with no input.
    assert!(
        phases
            .next_anim_deadline(t0 + Duration::from_secs(65))
            .is_some()
    );

    // Opt in to 30 s idle timeout and record initial input at t0 + 1 s.
    themes.set_ambient_idle(&mut phases.lease(), Some(Duration::from_secs(30)));
    assert_eq!(
        themes.ambient_idle(&phases.lease()),
        Some(Duration::from_secs(30))
    );
    let t_in = t0 + Duration::from_secs(1);
    // Move over empty window space so the button stays in `State::Idle`.
    feed(
        &mut phases,
        t_in,
        &[move_to(Point::new(235.0, 115.0), t_in)],
    );
    step_ns(&mut phases, false, t_in, t0, ns0, &mut delta);

    // At +29 s (t0 + 30 s): still active.
    assert!(
        phases
            .next_anim_deadline(t0 + Duration::from_secs(30))
            .is_some()
    );

    // At +30 s (t0 + 31 s): pauses/hides cleanly and requests 0 frames thereafter!
    let t_idle = t0 + Duration::from_secs(31);
    let f_hide = step_ns(&mut phases, false, t_idle, t0, ns0, &mut delta);
    assert!(f_hide.shown);
    assert_eq!(delta.removed(), &[seg_id]);
    assert!(!phases.wants_frame_at(t0 + Duration::from_secs(40)));
    assert_eq!(
        phases.next_anim_deadline(t0 + Duration::from_secs(40)),
        None
    );

    // User input wakes it on frame 1!
    let t_wake = t0 + Duration::from_secs(45);
    feed(
        &mut phases,
        t_wake,
        &[move_to(Point::new(230.0, 115.0), t_wake)],
    );
    assert!(phases.wants_frame_at(t_wake));
    let f_wake = step_ns(&mut phases, false, t_wake, t0, ns0, &mut delta);
    assert!(f_wake.shown);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);

    // Pause again, then disable timeout (`None`) -> resumes immediately!
    let t_idle2 = t_wake + Duration::from_secs(31);
    step_ns(&mut phases, false, t_idle2, t0, ns0, &mut delta);
    assert!(!phases.wants_frame_at(t_idle2 + Duration::from_secs(1)));
    themes.set_ambient_idle(&mut phases.lease(), None);
    let t_dis = t_idle2 + Duration::from_secs(2);
    assert!(phases.wants_frame_at(t_dis));
    step_ns(&mut phases, false, t_dis, t0, ns0, &mut delta);
    assert_eq!(band_records_in(&delta, seg_id).unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// 9. §3.5 Scope::ambient_gen live swap (0 edges for non-ambient / sealed / .fx)
// ---------------------------------------------------------------------------

#[test]
fn scope_ambient_gen_swaps_live_in_one_frame_with_zero_edges_for_non_ambient() {
    #[derive(PartialEq)]
    struct GenScreen;
    impl Component for GenScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.column(Flex::column().gap(6.0), |ui| {
                // 0: Theme-inherited Neutral button (reads Scope::ambient_gen).
                ui.add(Button::new(()));
                // 1: Primary button (no ambient on Primary -> 0 ambient_gen edges).
                ui.add(Button::new(()).primary());
                // 2: Pinned .fx(&EffectSet::NONE) -> 0 ambient_gen edges.
                ui.add(Button::new(()).fx(&EffectSet::NONE));
                // 3: Sealed drifting button -> untouched by app feel switches.
                ui.look(Look::sealed(&FEEL_DRIFT_A), |ui| {
                    ui.add(Button::new(()));
                });
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, drift_b, cue_only) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let drift_a = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        let drift_b = themes.add_feel(&mut lease, &FEEL_DRIFT_B);
        let cue_only = themes.add_feel(&mut lease, &FEEL_CUE_ONLY);
        themes.set_feel(&mut lease, drift_a);
        (themes, drift_b, cue_only)
    };
    let mut phases = unrooted.root(themes.root(GenScreen));
    phases.set_viewport(240, 300, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    let seg_id = phases.band_segment_id().unwrap();
    assert_eq!(phases.band_stats().live_emitters, 2); // button 0 (Burst) + sealed 3 (Burst)

    // Switch FEEL_DRIFT_A -> FEEL_DRIFT_B: ONLY button 0 runs Props ([0, 0, 0, 0, 1])!
    let v1 = phases.visits();
    themes.set_feel(&mut phases.lease(), drift_b);
    let t1 = t0 + Duration::from_millis(50);
    let f1 = step_ns(&mut phases, false, t1, t0, ns0, &mut delta);
    assert!(f1.shown);
    assert_eq!(
        lane_counts(&phases, v1),
        [0, 0, 0, 0, 1],
        "§3.5: only theme-inherited ambient control may run Props on ambient feel switch"
    );
    let recs = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(recs.len(), 2);
    assert!(recs.iter().any(|r| r.kind() == Some(EmitterKind::Ring)));
    assert!(recs.iter().any(|r| r.kind() == Some(EmitterKind::Burst)));

    // Switch FEEL_DRIFT_B -> PROBE_FEEL (idle): ONLY button 0 runs Props and retires its drift.
    let v2 = phases.visits();
    themes.set_feel(&mut phases.lease(), kui_widgets::FeelId::INSTALLED);
    let t2 = t0 + Duration::from_millis(100);
    step_ns(&mut phases, false, t2, t0, ns0, &mut delta);
    assert_eq!(lane_counts(&phases, v2), [0, 0, 0, 0, 1]);
    assert_eq!(phases.band_stats().live_emitters, 1); // sealed button 3 remains live!

    // Switch PROBE_FEEL -> FEEL_CUE_ONLY (both idle): 0 lanes anywhere!
    let v3 = phases.visits();
    themes.set_feel(&mut phases.lease(), cue_only);
    let t3 = t0 + Duration::from_millis(150);
    step_ns(&mut phases, false, t3, t0, ns0, &mut delta);
    assert_eq!(lane_counts(&phases, v3), [0, 0, 0, 0, 0]);
}

// ---------------------------------------------------------------------------
// 10. Zero steady-frame allocations (+ planted Box positive control)
// ---------------------------------------------------------------------------

#[test]
fn steady_ambient_drift_policy_flips_and_feel_swaps_allocate_zero_bytes() {
    #[derive(PartialEq)]
    struct DriftBtn;
    impl Component for DriftBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, drift_a, drift_b) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let drift_a = themes.add_feel(&mut lease, &FEEL_DRIFT_A);
        let drift_b = themes.add_feel(&mut lease, &FEEL_DRIFT_B);
        themes.set_feel(&mut lease, drift_a);
        (themes, drift_a, drift_b)
    };
    let mut phases = unrooted.root(themes.root(DriftBtn));
    phases.set_viewport(240, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 1_000_000_000_u64;

    // Warm up mount, feel swap, occlusion, and Calm/Full cycles.
    step_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    themes.set_feel(&mut phases.lease(), drift_b);
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(16),
        t0,
        ns0,
        &mut delta,
    );
    themes.set_feel(&mut phases.lease(), drift_a);
    step_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(32),
        t0,
        ns0,
        &mut delta,
    );

    let (allocs, ()) = allocations(|| {
        let mut t = t0 + Duration::from_secs(1);
        for round in 0..4_u64 {
            // Steady intermediate frames.
            for _ in 0..4 {
                t += Duration::from_millis(16);
                step_ns(&mut phases, false, t, t0, ns0, &mut delta);
            }
            // Live ambient feel swap via Scope::ambient_gen.
            themes.set_feel(
                &mut phases.lease(),
                if round % 2 == 0 { drift_b } else { drift_a },
            );
            t += Duration::from_millis(16);
            step_ns(&mut phases, false, t, t0, ns0, &mut delta);
            // Occlude -> unocclude cycle.
            phases.set_occluded(true);
            phases.set_occluded(false);
            t += Duration::from_millis(16);
            step_ns(&mut phases, false, t, t0, ns0, &mut delta);
            // Calm -> Full cycle.
            themes.set_motion(&mut phases.lease(), MotionMode::Calm);
            t += Duration::from_millis(16);
            step_ns(&mut phases, false, t, t0, ns0, &mut delta);
            themes.set_motion(&mut phases.lease(), MotionMode::Full);
            t += Duration::from_millis(16);
            step_ns(&mut phases, false, t, t0, ns0, &mut delta);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady ambient drifts, swaps, occlusion, and mode flips must allocate 0 bytes"
    );

    // Verify `AMBIENT_DRIFT_SLOT` stays disjoint from cue slots and positive-control allocator.
    const {
        assert!(AMBIENT_DRIFT_SLOT >= 26);
    }
    let (ctrl, b) = allocations(|| std::hint::black_box(Box::new(42u64)));
    std::hint::black_box(b);
    assert!(
        ctrl >= 1,
        "Counting allocator positive control must detect heap allocation"
    );
}
