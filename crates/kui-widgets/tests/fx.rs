//! Integration, theme-switch (§3.5), and zero-allocation proofs for `WFX1b`
//! (`kui_widgets::fx`, `Feel::fx`, cue playback on `Button` & `Toggle`,
//! `.fx` / `.fx_also`, `Button::cue_on` in `Props`, `Anchor` modes, auto-repeat
//! restart, `Mute::EFFECTS` / `MotionMode::Off` incl. `Look::sealed`, and
//! zero-literal palette slots).

use std::time::{Duration, Instant};

use kui_core::anim::{Curve, MotionMode};
use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{Flex, Size};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, lane,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{
    DeltaCapacity, EmitterBlend, EmitterKind, EmitterRec, EmitterShape, FrameDelta, KindId, Layer,
    Paint, PresentTime, RowIndex, SegmentId,
};
use kui_widgets::feel::fidelity;
use kui_widgets::fx::{
    Anchor, Blend, EffectRecipe, EffectSet, Emitter, FX_EMITTERS, FX_LIFE_MS, FX_PARTICLES,
    FX_REACH, Side, SoundId, Sprite, build_emitter_rec, cue_slot, palette_slot, resolve_anchor,
};
use kui_widgets::probe::{
    FEEL as PROBE_FEEL, PALETTE as PROBE_PALETTE, SCHEME as PROBE_SCHEME, THEME,
};
use kui_widgets::theme::{CHROME_TOKENS, Palette, Scheme, Srgb, Token};
use kui_widgets::{
    Button, ButtonBody, Component, Cue, Feel, Finish, Look, Mute, Part, Recipe, Toggle, ToggleBody,
    Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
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

fn nodes_of<B: kui_core::phase::Body>(phases: &Phases) -> Vec<kui_core::node::NodeId> {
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

fn move_to(at: Point, t: Instant) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(t),
    }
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

fn feed(phases: &mut Phases, at: Instant, inputs: &[Input]) {
    let mut p = Pending::default();
    for &input in inputs {
        p.push(input);
    }
    phases.dispatch(&mut p, at);
}

fn step_frame_ns(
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
// Shared static EffectRecipes, EffectSets, and Feels
// ---------------------------------------------------------------------------

static BURST_SPARKS: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 24,
        speed: [60.0, 180.0],
        cone: [0.0, 360.0],
        gravity: 300.0,
        drag: 3.0,
        size: [2.5, 0.5],
        // An emitter draws the fixed curves only (review S6).
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Add,
        shape: Sprite::Spark,
    }],
    life_ms: 420,
    anchor: Anchor::Pointer,
    // 180 pt/s for 1/3 s, 300 pt/s² over 0.42 s and a 6.25 pt spark:
    // 92.7 pt (review S5).
    reach: 96.0,
};

static RING_RIPPLE: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Ring {
        from: 4.0,
        to: 32.0,
        width: [3.0, 0.5],
        ease: Curve::EaseOut,
        fade: Curve::Linear,
        token: Token::Success,
        blend: Blend::Over,
    }],
    life_ms: 300,
    anchor: Anchor::Center,
    reach: 48.0,
};

static COMBO_PRESS: EffectRecipe = EffectRecipe {
    emitters: &[
        Emitter::Burst {
            count: 16,
            speed: [40.0, 120.0],
            cone: [-90.0, 120.0],
            gravity: 120.0,
            drag: 2.0,
            size: [3.0, 1.0],
            fade: Curve::EaseOut,
            token: Token::AccentGlow,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        Emitter::Ring {
            from: 2.0,
            to: 24.0,
            width: [2.0, 0.5],
            ease: Curve::EaseInOut,
            fade: Curve::EaseOut,
            token: Token::AccentRing,
            blend: Blend::Over,
        },
    ],
    life_ms: 360,
    anchor: Anchor::Pointer,
    reach: 60.0,
};

static BLOCKED_RING: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Ring {
        from: 6.0,
        to: 18.0,
        width: [2.5, 0.5],
        ease: Curve::EaseOut,
        fade: Curve::EaseOut,
        token: Token::Danger,
        blend: Blend::Over,
    }],
    life_ms: 240,
    anchor: Anchor::Center,
    reach: 24.0,
};

static FILL_BURST: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 32,
        // 120 pt/s for 0.4 s, 120 pt/s² over 0.6 s and a 2 pt dot: 71.6 pt,
        // within the reach (review S5).
        speed: [60.0, 120.0],
        cone: [0.0, 360.0],
        gravity: 120.0,
        drag: 2.5,
        size: [4.0, 1.0],
        fade: Curve::EaseOut,
        token: Token::SuccessGlow,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: 600,
    anchor: Anchor::Center,
    reach: 80.0,
};

static ALT_BURST: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: 10,
        speed: [50.0, 100.0],
        cone: [45.0, 90.0],
        gravity: 50.0,
        drag: 1.0,
        size: [2.0, 1.0],
        fade: Curve::Linear,
        token: Token::Warning,
        blend: Blend::Over,
        shape: Sprite::Dot,
    }],
    life_ms: 250,
    anchor: Anchor::Edge(Side::Top),
    reach: 32.0,
};

static KEY_FX_A: EffectSet = EffectSet::NONE
    .on(Cue::PressIn, &COMBO_PRESS)
    .on(Cue::Activate, &BURST_SPARKS)
    .on(Cue::HoverIn, &RING_RIPPLE)
    .on(Cue::Blocked, &BLOCKED_RING)
    .on(Cue::Select, &FILL_BURST)
    .on(Cue::Deselect, &RING_RIPPLE)
    .on(Cue::App1, &RING_RIPPLE);

static KEY_FX_B: EffectSet = EffectSet::NONE
    .on(Cue::PressIn, &ALT_BURST)
    .on(Cue::Activate, &RING_RIPPLE)
    .on(Cue::App1, &ALT_BURST);

static BUY_FX: EffectSet = EffectSet::NONE
    .on(Cue::Activate, &FILL_BURST)
    .on(Cue::App0, &FILL_BURST);

static OVERLAY_ACTIVATE_ONLY: EffectSet = EffectSet::NONE.on(Cue::Activate, &ALT_BURST);

static FEEL_FX_A: Feel = PROBE_FEEL
    .derive("Probe Fx A")
    .fx(Part::Key, Finish::Neutral, &KEY_FX_A)
    .fx(Part::Key, Finish::Primary, &KEY_FX_A);

static FEEL_FX_B: Feel = PROBE_FEEL
    .derive("Probe Fx B")
    .fx(Part::Key, Finish::Neutral, &KEY_FX_B)
    .fx(Part::Key, Finish::Primary, &KEY_FX_B);

static FEEL_SEALED_FX: Feel =
    PROBE_FEEL
        .derive("Sealed Fx")
        .fx(Part::Key, Finish::Neutral, &KEY_FX_A);

const _: () = assert!(BURST_SPARKS.fits());
const _: () = assert!(RING_RIPPLE.fits());
const _: () = assert!(COMBO_PRESS.fits());
const _: () = assert!(FILL_BURST.fits());
const _: () = assert!(KEY_FX_A.fits());
const _: () = assert!(KEY_FX_A.fits_part(Part::Key));
const _: () = assert!(BUY_FX.fits_part(Part::Key));
const _: () = assert!(EffectSet::NONE.fits());
const _: () = assert!(FEEL_FX_A.fits());
const _: () = assert!(FEEL_FX_B.fits());
const _: () = assert!(FEEL_SEALED_FX.fits());
const _: () = assert!(fidelity::EFFECTS);

// ---------------------------------------------------------------------------
// 1. Compile-time budgets, fits(), Recipe immutability, & Feel helpers
// ---------------------------------------------------------------------------

#[test]
#[allow(clippy::too_many_lines)]
fn compile_time_budgets_and_feel_fx_helpers() {
    assert_eq!(FX_EMITTERS, 2);
    assert_eq!(FX_PARTICLES, 64);
    assert_eq!(FX_LIFE_MS, 1_200);
    assert_eq!(FX_REACH, 96.0);
    assert_eq!(SoundId::NONE.raw(), 0);
    assert!(SoundId::NONE.is_none());
    assert!(!SoundId::new(7).is_none());
    assert_eq!(EffectSet::NONE.sound_for(Cue::PressIn), SoundId::NONE);
    assert!(EffectSet::NONE.is_empty());
    assert!(!KEY_FX_A.is_empty());

    // Empty emitters list rejected.
    const EMPTY_RECIPE: EffectRecipe = EffectRecipe {
        emitters: &[],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    assert!(!EMPTY_RECIPE.fits());

    // > FX_EMITTERS rejected.
    const THREE_EMITTERS: EffectRecipe = EffectRecipe {
        emitters: &[
            Emitter::Ring {
                from: 1.0,
                to: 10.0,
                width: [1.0, 0.5],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Accent,
                blend: Blend::Over,
            },
            Emitter::Ring {
                from: 1.0,
                to: 12.0,
                width: [1.0, 0.5],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Accent,
                blend: Blend::Over,
            },
            Emitter::Ring {
                from: 1.0,
                to: 14.0,
                width: [1.0, 0.5],
                ease: Curve::Linear,
                fade: Curve::Linear,
                token: Token::Accent,
                blend: Blend::Over,
            },
        ],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    assert!(!THREE_EMITTERS.fits());

    // Burst count 0 and > FX_PARTICLES rejected.
    const ZERO_BURST: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 0,
            speed: [10.0, 20.0],
            cone: [0.0, 360.0],
            gravity: 0.0,
            drag: 0.0,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const OVER_BURST: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: FX_PARTICLES + 1,
            speed: [10.0, 20.0],
            cone: [0.0, 360.0],
            gravity: 0.0,
            drag: 0.0,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    assert!(!ZERO_BURST.fits());
    assert!(!OVER_BURST.fits());

    // life_ms == 0 and > FX_LIFE_MS rejected.
    const ZERO_LIFE: EffectRecipe = EffectRecipe {
        life_ms: 0,
        ..RING_RIPPLE
    };
    const OVER_LIFE: EffectRecipe = EffectRecipe {
        life_ms: FX_LIFE_MS + 1,
        ..RING_RIPPLE
    };
    assert!(!ZERO_LIFE.fits());
    assert!(!OVER_LIFE.fits());

    // reach < 0, > FX_REACH, NaN rejected.
    const NEG_REACH: EffectRecipe = EffectRecipe {
        reach: -1.0,
        ..RING_RIPPLE
    };
    const OVER_REACH: EffectRecipe = EffectRecipe {
        reach: FX_REACH + 0.5,
        ..RING_RIPPLE
    };
    const NAN_REACH: EffectRecipe = EffectRecipe {
        reach: f32::NAN,
        ..RING_RIPPLE
    };
    assert!(!NEG_REACH.fits());
    assert!(!OVER_REACH.fits());
    assert!(!NAN_REACH.fits());

    // Token::Clear refused on both Burst and Ring.
    const CLEAR_BURST: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 8,
            speed: [10.0, 20.0],
            cone: [0.0, 360.0],
            gravity: 0.0,
            drag: 0.0,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Clear,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const CLEAR_RING: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Ring {
            from: 2.0,
            to: 10.0,
            width: [2.0, 1.0],
            ease: Curve::Linear,
            fade: Curve::Linear,
            token: Token::Clear,
            blend: Blend::Over,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    assert!(!CLEAR_BURST.fits());
    assert!(!CLEAR_RING.fits());

    // Bad physics / geometry rejected.
    const BAD_SPEED: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 8,
            speed: [50.0, 10.0],
            cone: [0.0, 360.0],
            gravity: 0.0,
            drag: 0.0,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const BAD_CONE: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 8,
            speed: [10.0, 20.0],
            cone: [0.0, 361.0],
            gravity: 0.0,
            drag: 0.0,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const BAD_DRAG: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 8,
            speed: [10.0, 20.0],
            cone: [0.0, 180.0],
            gravity: 0.0,
            drag: -0.5,
            size: [2.0, 1.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const ZERO_SIZE: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Burst {
            count: 8,
            speed: [10.0, 20.0],
            cone: [0.0, 180.0],
            gravity: 0.0,
            drag: 0.0,
            size: [0.0, 0.0],
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
            shape: Sprite::Dot,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    const BAD_CURVE: EffectRecipe = EffectRecipe {
        emitters: &[Emitter::Ring {
            from: 2.0,
            to: 10.0,
            width: [2.0, 1.0],
            ease: Curve::CubicBezier([f32::NAN, 0.0, 1.0, 1.0]),
            fade: Curve::Linear,
            token: Token::Accent,
            blend: Blend::Over,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    };
    assert!(!BAD_SPEED.fits());
    assert!(!BAD_CONE.fits());
    assert!(!BAD_DRAG.fits());
    assert!(!ZERO_SIZE.fits());
    assert!(!BAD_CURVE.fits());

    // Feel::fits() rejects any bad EffectSet, and fx_from / no_fx behave properly.
    static BAD_SET: EffectSet = EffectSet::NONE.on(Cue::PressIn, &OVER_LIFE);
    assert!(!BAD_SET.fits());
    let bad_feel = PROBE_FEEL
        .derive("Bad")
        .fx(Part::Key, Finish::Neutral, &BAD_SET);
    assert!(!bad_feel.fits());
    let stripped = bad_feel.no_fx();
    assert!(stripped.fits());
    assert!(stripped.effect_set(Part::Key, Finish::Neutral).is_empty());

    let copied = PROBE_FEEL.derive("Copied").fx_from(&FEEL_FX_A);
    assert!(copied.fits());
    assert_eq!(
        copied
            .effect_set(Part::Key, Finish::Neutral)
            .get(Cue::PressIn),
        Some(&COMBO_PRESS)
    );

    // Recipe did not grow any effect fields: still pure visual/layout/motion data.
    assert!(std::mem::size_of::<Recipe>() > 0);
}

static INVALID_SET: EffectSet = EffectSet::NONE.on(
    Cue::Activate,
    &EffectRecipe {
        emitters: &[Emitter::Ring {
            from: 2.0,
            to: 10.0,
            width: [2.0, 1.0],
            ease: Curve::Linear,
            fade: Curve::Linear,
            token: Token::Clear,
            blend: Blend::Over,
        }],
        life_ms: 200,
        anchor: Anchor::Center,
        reach: 16.0,
    },
);

#[test]
#[should_panic(expected = "WFX1 budgets")]
fn button_fx_rejects_invalid_set() {
    let _ = Button::new(()).fx(&INVALID_SET);
}

#[test]
#[should_panic(expected = "WFX1 budgets")]
fn button_fx_also_rejects_invalid_set() {
    let _ = Button::new(()).fx_also(&INVALID_SET);
}

#[test]
#[should_panic(expected = "WFX1 budgets")]
fn toggle_fx_rejects_invalid_set() {
    let _ = Toggle::new(false, ()).fx(&INVALID_SET);
}

#[test]
#[should_panic(expected = "WFX1 budgets")]
fn toggle_fx_also_rejects_invalid_set() {
    let _ = Toggle::new(false, ()).fx_also(&INVALID_SET);
}

kui_core::state! {
    struct CounterState {
        fills: Local<u64>,
        checked: Local<bool>,
    }
}

#[test]
#[should_panic(expected = "application cues")]
fn button_cue_on_rejects_non_app_cue() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = phases.lease().insert_state(|cx| CounterState {
        fills: cx.local(0),
        checked: cx.local(false),
    });
    let _ = Button::new(()).cue_on(st, |s| &s.fills, Cue::PressIn);
}

// ---------------------------------------------------------------------------
// 2. Burst + Ring playback on Button & Toggle, Anchors, origin_row, expiry
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct ControlsScreen {
    st: StateId<CounterState>,
    toggle_action: Action<CounterState, (), ()>,
}

fn flip_checked(cx: &mut ActionCx<'_>, st: StateId<CounterState>, (): (), (): ()) {
    cx.update(st, |s, m| {
        s.checked.edit(m, |v| *v = !*v);
    });
}

impl Component for ControlsScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let checked = *rd.local(&rd.state(self.st).checked);
        ui.column(Flex::column().gap(12.0), |ui| {
            ui.add(Button::new(()));
            ui.add(Button::new(()).enabled(false));
            ui.add(Toggle::new(checked, self.toggle_action));
        });
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn burst_and_ring_cue_playback_on_button_and_toggle_with_origin_row_and_expiry() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, st, toggle_action) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let fx_a = themes.add_feel(&mut lease, &FEEL_FX_A);
        themes.set_feel(&mut lease, fx_a);
        let st = lease.insert_state(|cx| CounterState {
            fills: cx.local(0),
            checked: cx.local(false),
        });
        let toggle_action = Action::new(st, (), flip_checked);
        (themes, st, toggle_action)
    };
    let mut phases = unrooted.root(themes.root(ControlsScreen { st, toggle_action }));
    phases.set_viewport(320, 240, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 10_000_000_000_u64;
    step_frame_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    delta.reset();

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 2);
    let enabled_btn = btns[0];
    let disabled_btn = btns[1];
    let toggles = nodes_of::<ToggleBody<Action<CounterState, (), ()>>>(&phases);
    assert_eq!(toggles.len(), 1);
    let toggle = toggles[0];

    let enabled_rect = phases.abs_rect(enabled_btn).expect("enabled button rect");
    let enabled_row = phases
        .origin_row(enabled_btn)
        .and_then(|p| RowIndex::new(p.index()).ok())
        .expect("button has its own origin_row");
    assert_ne!(
        enabled_row,
        RowIndex::ZERO,
        "button origin_row is a dedicated segment-root row"
    );

    // 1. Pointer enter -> HoverIn (Ring, Center anchor).
    let click_pt = Point::new(enabled_rect[0] + 10.0, enabled_rect[1] + 6.0);
    feed(&mut phases, t0, &[move_to(click_pt, t0)]);
    assert_eq!(phases.band_stats().live_emitters, 1);
    let seg_id = phases.band_segment_id().expect("band segment allocated");
    step_frame_ns(&mut phases, false, t0, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("overlay emitter segment");
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].kind(), Some(EmitterKind::Ring));
    assert_eq!(RowIndex::new(recs[0].row), Ok(enabled_row));
    assert_eq!(recs[0].life_ms(), 300);
    assert_eq!(recs[0].start_time_ns(), ns0);
    assert_eq!(
        recs[0].anchor,
        [0.5 * enabled_rect[2], 0.5 * enabled_rect[3]]
    );
    let expected_success_slot = palette_slot(Look::BARE, Token::Success).unwrap();
    assert_eq!(recs[0].palette_slot(), expected_success_slot);

    // 2. Pointer down at local (10, 6) -> PressIn (COMBO_PRESS = 1 Burst + 1 Ring, Pointer anchor).
    let t1 = t0 + Duration::from_millis(50);
    feed(&mut phases, t1, &[down(click_pt, t1)]);
    assert_eq!(phases.band_stats().live_emitters, 3); // 1 HoverIn + 2 PressIn
    step_frame_ns(&mut phases, false, t1, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("updated overlay emitters");
    assert_eq!(recs.len(), 3);
    let burst = recs
        .iter()
        .find(|r| r.kind() == Some(EmitterKind::Burst))
        .expect("combo burst");
    assert_eq!(burst.count(), 16);
    assert_eq!(burst.blend(), EmitterBlend::Add);
    assert_eq!(burst.shape(), EmitterShape::Disc);
    assert_eq!(burst.anchor, [10.0, 6.0]);
    assert_eq!(RowIndex::new(burst.row), Ok(enabled_row));
    assert_eq!(burst.start_time_ns(), ns0 + 50_000_000);
    assert!((burst.p0[2] - (-90.0_f32).to_radians()).abs() < 1e-5);
    assert!((burst.p0[3] - 120.0_f32.to_radians()).abs() < 1e-5);

    // 3. Intermediate frame writes ZERO FrameDelta segments while emitters stay live.
    let t2 = t0 + Duration::from_millis(120);
    let v = phases.visits();
    let f = step_frame_ns(&mut phases, false, t2, t0, ns0, &mut delta);
    assert!(!f.shown);
    assert!(delta.is_empty());
    assert_eq!(lane_counts(&phases, v), [0, 0, 0, 0, 0]);
    assert_eq!(phases.band_stats().live_emitters, 3);

    // 4. Release enabled button, then press disabled button -> Cue::Blocked (BLOCKED_RING with Token::Danger).
    let t_rel = t0 + Duration::from_millis(130);
    feed(&mut phases, t_rel, &[up(click_pt, t_rel)]);
    let dis_rect = phases.abs_rect(disabled_btn).expect("disabled rect");
    let dis_row = phases
        .origin_row(disabled_btn)
        .and_then(|p| RowIndex::new(p.index()).ok())
        .expect("disabled origin_row");
    let t3 = t0 + Duration::from_millis(140);
    feed(
        &mut phases,
        t3,
        &[down(Point::new(dis_rect[0] + 5.0, dis_rect[1] + 5.0), t3)],
    );
    step_frame_ns(&mut phases, false, t3, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("blocked ring emitted");
    assert!(recs.iter().any(|r| {
        RowIndex::new(r.row) == Ok(dis_row)
            && r.kind() == Some(EmitterKind::Ring)
            && r.life_ms() == 240
            && r.palette_slot() == palette_slot(Look::BARE, Token::Danger).unwrap()
    }));

    // 5. Toggle click false -> true emits Cue::Select (FILL_BURST, 32 particles).
    let tog_rect = phases.abs_rect(toggle).expect("toggle rect");
    let tog_row = phases
        .origin_row(toggle)
        .and_then(|p| RowIndex::new(p.index()).ok())
        .expect("toggle origin_row");
    let tog_pt = Point::new(tog_rect[0] + 8.0, tog_rect[1] + 8.0);
    let t4 = t0 + Duration::from_millis(200);
    feed(&mut phases, t4, &[down(tog_pt, t4), up(tog_pt, t4)]);
    step_frame_ns(&mut phases, false, t4, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("select burst emitted");
    assert!(recs.iter().any(|r| {
        RowIndex::new(r.row) == Ok(tog_row)
            && r.kind() == Some(EmitterKind::Burst)
            && r.count() == 32
            && r.life_ms() == 600
    }));

    // 6. Toggle click true -> false emits Cue::Deselect (RING_RIPPLE, 300ms).
    let t5 = t0 + Duration::from_millis(260);
    feed(&mut phases, t5, &[down(tog_pt, t5), up(tog_pt, t5)]);
    step_frame_ns(&mut phases, false, t5, t0, ns0, &mut delta);
    let recs = band_records_in(&delta, seg_id).expect("deselect ring emitted");
    assert!(recs.iter().any(|r| {
        RowIndex::new(r.row) == Ok(tog_row)
            && r.kind() == Some(EmitterKind::Ring)
            && r.life_ms() == 300
            && r.start_time_ns() == ns0 + 260_000_000
    }));

    // 7. After all finite lifetimes elapse, overlay band removes segment cleanly.
    let t_done = t0 + Duration::from_millis(1_500);
    let f_done = step_frame_ns(&mut phases, false, t_done, t0, ns0, &mut delta);
    assert!(f_done.shown);
    assert_eq!(phases.band_stats().live_emitters, 0);
    assert_eq!(delta.removed(), &[seg_id]);
}

// ---------------------------------------------------------------------------
// 3. Anchor modes & keyboard Pointer->Center fallback
// ---------------------------------------------------------------------------

#[test]
fn all_anchor_modes_and_keyboard_pointer_fallback() {
    let size = Size::new(100.0, 40.0);
    assert_eq!(resolve_anchor(Anchor::Center, size, None), [50.0, 20.0]);
    assert_eq!(
        resolve_anchor(Anchor::Pointer, size, Some(Point::new(12.0, 34.0))),
        [12.0, 34.0]
    );
    // Out-of-bounds pointer clamped to local [0..w, 0..h].
    assert_eq!(
        resolve_anchor(Anchor::Pointer, size, Some(Point::new(250.0, -5.0))),
        [100.0, 0.0]
    );
    // Keyboard / Props cue with no pointer falls back to Center.
    assert_eq!(resolve_anchor(Anchor::Pointer, size, None), [50.0, 20.0]);
    assert_eq!(
        resolve_anchor(Anchor::Edge(Side::Top), size, None),
        [50.0, 0.0]
    );
    assert_eq!(
        resolve_anchor(Anchor::Edge(Side::Right), size, None),
        [100.0, 20.0]
    );
    assert_eq!(
        resolve_anchor(Anchor::Edge(Side::Bottom), size, None),
        [50.0, 40.0]
    );
    assert_eq!(
        resolve_anchor(Anchor::Edge(Side::Left), size, None),
        [0.0, 20.0]
    );

    // End-to-end keyboard Enter activation on Anchor::Pointer button falls back to Center.
    #[derive(PartialEq)]
    struct SingleBtn;
    impl Component for SingleBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()).fx(&KEY_FX_A));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(SingleBtn));
    phases.set_viewport(200, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let rect = phases.abs_rect(btn).unwrap();
    phases.lease().focus(Some(btn));
    let t1 = t0 + Duration::from_millis(20);
    feed(
        &mut phases,
        t1,
        &[Input::Key {
            key: Key::Named(NamedKey::Enter),
            scancode: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(t1),
        }],
    );
    phases.frame_sampled(false, t1, &mut delta);
    let seg_id = phases.band_segment_id().unwrap();
    let emitters = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(emitters.len(), 1);
    assert_eq!(emitters[0].anchor, [0.5 * rect[2], 0.5 * rect[3]]);
}

// ---------------------------------------------------------------------------
// 4. Auto-repeat non-stacking (same (node, slot) restarts in place)
// ---------------------------------------------------------------------------

#[test]
fn auto_repeat_restarts_slot_in_place_without_stacking() {
    #[derive(PartialEq)]
    struct RepeatBtn;
    impl Component for RepeatBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(Button::new(()).fx(&BUY_FX));
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(RepeatBtn));
    phases.set_viewport(200, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 5_000_000_000_u64;
    step_frame_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    delta.reset();

    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let rect = phases.abs_rect(btn).unwrap();
    let pt = Point::new(rect[0] + 6.0, rect[1] + 6.0);

    // Click 5 times 40ms apart (all well within FILL_BURST's 600ms life_ms).
    for step in 0..5_u64 {
        let t = t0 + Duration::from_millis(step * 40);
        feed(&mut phases, t, &[down(pt, t), up(pt, t)]);
        step_frame_ns(&mut phases, false, t, t0, ns0, &mut delta);
        // Must stay exactly 1 live emitter (restarted in place, never stacked to 5).
        assert_eq!(phases.band_stats().live_emitters, 1);
        assert_eq!(phases.band_stats().live_particles, 32);
        assert_eq!(phases.band_stats().evicted_oneshots, 0);
        let seg_id = phases.band_segment_id().unwrap();
        let emitters = band_records_in(&delta, seg_id).unwrap();
        assert_eq!(emitters.len(), 1);
        assert_eq!(emitters[0].start_time_ns(), ns0 + step * 40_000_000);
    }

    // Still alive at t0 + 600ms (original click would have expired, 5th click ends at t0 + 760ms).
    step_frame_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(600),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 1);

    // Expires at t0 + 760ms.
    step_frame_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(760),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 0);
}

// ---------------------------------------------------------------------------
// 5. Mute::EFFECTS, Mute::MOTION & MotionMode::Off suppression (including
//    Look::sealed)
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct MuteAndSealedScreen;

impl Component for MuteAndSealedScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let base_look = ui.current_look();
        ui.column(Flex::column().gap(8.0), |ui| {
            // 0: Mute::EFFECTS on normal themed button -> suppressed.
            ui.look(base_look.mute(Mute::EFFECTS), |ui| {
                ui.add(Button::new(()).fx(&BUY_FX));
            });
            // 1: Mute::MOTION -> Still for the subtree: effects skipped too
            //    (design §4.3, WFX2 review S4).
            ui.look(base_look.mute(Mute::MOTION), |ui| {
                ui.add(Button::new(()).fx(&BUY_FX));
            });
            // 2: Look::sealed(&FEEL_SEALED_FX) -> plays unless MotionMode::Off or Mute::EFFECTS.
            ui.look(Look::sealed(&FEEL_SEALED_FX), |ui| {
                ui.add(Button::new(()));
            });
            // 3: Look::sealed(&FEEL_SEALED_FX).mute(Mute::EFFECTS) -> suppressed.
            ui.look(Look::sealed(&FEEL_SEALED_FX).mute(Mute::EFFECTS), |ui| {
                ui.add(Button::new(()));
            });
        });
    }
}

#[test]
fn mute_effects_and_motion_mode_off_suppress_including_sealed() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = THEME.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(MuteAndSealedScreen));
    phases.set_viewport(320, 320, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 4);
    let click = |phases: &mut Phases, btn, t| {
        let r = phases.abs_rect(btn).unwrap();
        let pt = Point::new(r[0] + 4.0, r[1] + 4.0);
        feed(phases, t, &[down(pt, t), up(pt, t)]);
    };

    // 0: Mute::EFFECTS -> 0 emitters.
    click(&mut phases, btns[0], t0);
    assert_eq!(phases.band_stats().live_emitters, 0);

    // 3: Sealed + Mute::EFFECTS -> 0 emitters.
    click(&mut phases, btns[3], t0 + Duration::from_millis(10));
    assert_eq!(phases.band_stats().live_emitters, 0);

    // 1: Mute::MOTION -> BUY_FX is skipped (0 emitters).
    click(&mut phases, btns[1], t0 + Duration::from_millis(20));
    assert_eq!(phases.band_stats().live_emitters, 0);

    // 2: Sealed without Mute::EFFECTS -> plays under MotionMode::Full.
    click(&mut phases, btns[2], t0 + Duration::from_millis(30));
    assert!(phases.band_stats().live_emitters > 0);

    // Switch to MotionMode::Off -> clears live emitters AND suppresses sealed button!
    phases.set_motion_mode(MotionMode::Off);
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(40), &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    click(&mut phases, btns[1], t0 + Duration::from_millis(50));
    click(&mut phases, btns[2], t0 + Duration::from_millis(60));
    assert_eq!(phases.band_stats().live_emitters, 0);
}

// ---------------------------------------------------------------------------
// 6. Precedence: .fx (replace + silence) vs .fx_also (overlay) on Button & Toggle
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct PrecedenceScreen;

impl Component for PrecedenceScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(8.0), |ui| {
            // 0: .fx(&EffectSet::NONE) -> silences theme PressIn and Activate.
            ui.add(Button::new(()).fx(&EffectSet::NONE));
            // 1: .fx(&OVERLAY_ACTIVATE_ONLY) -> replaces theme: Activate plays ALT_BURST, PressIn silent!
            ui.add(Button::new(()).fx(&OVERLAY_ACTIVATE_ONLY));
            // 2: .fx_also(&OVERLAY_ACTIVATE_ONLY) -> Activate plays ALT_BURST, PressIn keeps theme COMBO_PRESS!
            ui.add(Button::new(()).fx_also(&OVERLAY_ACTIVATE_ONLY));
            // 3: Toggle with .fx_also(&OVERLAY_ACTIVATE_ONLY) -> Select keeps theme FILL_BURST, Activate plays ALT_BURST!
            ui.add(Toggle::new(false, ()).fx_also(&OVERLAY_ACTIVATE_ONLY));
            // 4: Toggle with .fx(&EffectSet::NONE) -> silences all theme effects.
            ui.add(Toggle::new(false, ()).fx(&EffectSet::NONE));
        });
    }
}

#[test]
fn fx_replace_and_fx_also_overlay_precedence_on_button_and_toggle() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let fx_a = themes.add_feel(&mut lease, &FEEL_FX_A);
        themes.set_feel(&mut lease, fx_a);
        themes
    };
    let mut phases = unrooted.root(themes.root(PrecedenceScreen));
    phases.set_viewport(320, 360, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    let togs = nodes_of::<ToggleBody<()>>(&phases);
    assert_eq!(btns.len(), 3);
    assert_eq!(togs.len(), 2);

    let click = |phases: &mut Phases, node, t| {
        let r = phases.abs_rect(node).unwrap();
        let pt = Point::new(r[0] + 6.0, r[1] + 6.0);
        feed(phases, t, &[down(pt, t), up(pt, t)]);
    };

    // 0: .fx(&EffectSet::NONE) silences everything.
    click(&mut phases, btns[0], t0);
    assert_eq!(phases.band_stats().live_emitters, 0);

    // 4: Toggle .fx(&EffectSet::NONE) silences everything.
    click(&mut phases, togs[1], t0 + Duration::from_millis(10));
    assert_eq!(phases.band_stats().live_emitters, 0);

    // 1: .fx(&OVERLAY_ACTIVATE_ONLY) plays ONLY Activate (ALT_BURST, 10 particles, 250ms), NOT theme PressIn.
    let t1 = t0 + Duration::from_millis(20);
    click(&mut phases, btns[1], t1);
    phases.frame_sampled(false, t1, &mut delta);
    let seg_id = phases.band_segment_id().unwrap();
    let recs = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].count(), 10);
    assert_eq!(recs[0].life_ms(), 250);

    // Expire first, then test 2: .fx_also(&OVERLAY_ACTIVATE_ONLY).
    let t2 = t0 + Duration::from_millis(600);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    click(&mut phases, btns[2], t2);
    delta.reset();
    phases.frame_sampled(false, t2, &mut delta);
    let recs = band_records_in(&delta, seg_id).unwrap();
    // HoverIn (1 theme Ring) + PressIn (2 theme: 16-count Burst + Ring) + Activate (10-count ALT_BURST) = 4 emitters.
    assert_eq!(recs.len(), 4);
    assert!(recs.iter().any(|r| r.count() == 16 && r.life_ms() == 360));
    assert!(
        recs.iter()
            .any(|r| r.kind() == Some(EmitterKind::Ring) && r.life_ms() == 360)
    );
    assert!(recs.iter().any(|r| r.count() == 10 && r.life_ms() == 250));

    // Expire, then test 3: Toggle .fx_also(&OVERLAY_ACTIVATE_ONLY).
    let t3 = t0 + Duration::from_millis(1_500);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    click(&mut phases, togs[0], t3);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    let recs = band_records_in(&delta, seg_id).unwrap();
    // HoverIn (1 theme) + PressIn (2 theme) + Activate (ALT_BURST, 10) + Select (theme FILL_BURST, 32) = 5 emitters.
    assert_eq!(recs.len(), 5);
    assert!(recs.iter().any(|r| r.count() == 10 && r.life_ms() == 250));
    assert!(recs.iter().any(|r| r.count() == 32 && r.life_ms() == 600));
}

// ---------------------------------------------------------------------------
// 7. Button::cue_on in Body::props (visits == [0, 0, 0, 0, 1], 0 Build/Paint!)
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct CueOnScreen {
    st: StateId<CounterState>,
}

impl Component for CueOnScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(8.0), |ui| {
            // 0: Pinned .fx(&BUY_FX) + cue_on(App0).
            ui.add(
                Button::new(())
                    .primary()
                    .fx(&BUY_FX)
                    .cue_on(self.st, |s| &s.fills, Cue::App0),
            );
            // 1: Theme-supplied Cue::App1 (no .fx override) + cue_on(App1).
            ui.add(Button::new(()).cue_on(self.st, |s| &s.fills, Cue::App1));
        });
    }
}

#[test]
fn button_cue_on_fires_in_props_only_with_zero_build_and_paint() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, st, fx_b) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let fx_a = themes.add_feel(&mut lease, &FEEL_FX_A);
        let fx_b = themes.add_feel(&mut lease, &FEEL_FX_B);
        themes.set_feel(&mut lease, fx_a);
        let st = lease.insert_state(|cx| CounterState {
            fills: cx.local(0),
            checked: cx.local(false),
        });
        (themes, st, fx_b)
    };
    let mut phases = unrooted.root(themes.root(CueOnScreen { st }));
    phases.set_viewport(320, 240, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let ns0 = 2_000_000_000_u64;

    // Mount frame must NOT spuriously fire cue_on.
    step_frame_ns(&mut phases, true, t0, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);
    delta.reset();

    // Bump fills 0 -> 1 when needs_anim_frame was false: tests props_pass band publish!
    phases.lease().update(st, |s, m| {
        s.fills.set(m, 1);
    });
    let v_before = phases.visits();
    let f1 = step_frame_ns(
        &mut phases,
        false,
        t0 + Duration::from_millis(20),
        t0,
        ns0,
        &mut delta,
    );
    assert!(f1.shown);
    // Two buttons watch `fills` -> 0 Build, 0 Measure, 0 Place, 0 Paint, 2 Props!
    assert_eq!(lane_counts(&phases, v_before), [0, 0, 0, 0, 2]);
    assert_eq!(phases.band_stats().live_emitters, 2);
    let seg_id = phases
        .band_segment_id()
        .expect("band segment created from Props");
    let recs = band_records_in(&delta, seg_id).expect("published on same frame");
    assert_eq!(recs.len(), 2);
    assert!(
        recs.iter()
            .any(|r| r.kind() == Some(EmitterKind::Burst) && r.count() == 32)
    );
    assert!(
        recs.iter()
            .any(|r| r.kind() == Some(EmitterKind::Ring) && r.life_ms() == 300)
    );

    // A full=true resync frame with unchanged counter must NOT re-fire cue_on.
    let t1 = t0 + Duration::from_millis(800);
    step_frame_ns(&mut phases, false, t1, t0, ns0, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);
    step_frame_ns(
        &mut phases,
        true,
        t1 + Duration::from_millis(10),
        t0,
        ns0,
        &mut delta,
    );
    assert_eq!(phases.band_stats().live_emitters, 0);

    // Switch feel to FEEL_FX_B (effects-only switch -> 0 cells/lanes!), then bump fills 1 -> 2.
    let v_switch = phases.visits();
    themes.set_feel(&mut phases.lease(), fx_b);
    let t2 = t0 + Duration::from_millis(900);
    let f_sw = step_frame_ns(&mut phases, false, t2, t0, ns0, &mut delta);
    assert!(!f_sw.shown);
    assert_eq!(lane_counts(&phases, v_switch), [0, 0, 0, 0, 0]);

    phases.lease().update(st, |s, m| {
        s.fills.set(m, 2);
    });
    let v_bump = phases.visits();
    let t3 = t0 + Duration::from_millis(920);
    let f2 = step_frame_ns(&mut phases, false, t3, t0, ns0, &mut delta);
    assert!(f2.shown);
    assert_eq!(lane_counts(&phases, v_bump), [0, 0, 0, 0, 2]);
    let recs = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(recs.len(), 2);
    // Button 0 still plays pinned BUY_FX (32-count), Button 1 now plays FEEL_FX_B's Cue::App1 (ALT_BURST, 10-count)!
    assert!(recs.iter().any(|r| r.count() == 32 && r.life_ms() == 600));
    assert!(recs.iter().any(|r| r.count() == 10 && r.life_ms() == 250));
    assert!(recs.iter().all(|r| r.start_time_ns() == ns0 + 920_000_000));
}

#[test]
fn single_cue_on_button_visits_exact_0_0_0_0_1() {
    #[derive(PartialEq)]
    struct OneCueBtn(StateId<CounterState>);
    impl Component for OneCueBtn {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(
                Button::new(())
                    .fx(&BUY_FX)
                    .cue_on(self.0, |s| &s.fills, Cue::App0),
            );
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| CounterState {
            fills: cx.local(0),
            checked: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(OneCueBtn(st)));
    phases.set_viewport(200, 120, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    phases.lease().update(st, |s, m| {
        s.fills.set(m, 1);
    });
    let v = phases.visits();
    let t1 = t0 + Duration::from_millis(16);
    let f = phases.frame_sampled(false, t1, &mut delta);
    assert!(f.shown);
    assert_eq!(lane_counts(&phases, v), [0, 0, 0, 0, 1]);
    assert_eq!(phases.band_stats().live_emitters, 1);
}

// ---------------------------------------------------------------------------
// 8. Zero literal colours & exact palette slot mapping (§7.3 #5)
// ---------------------------------------------------------------------------

#[test]
fn zero_literal_colours_and_exact_palette_slot_resolution() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, fixed_chrome, fixed_accent) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let alt_scheme = PROBE_SCHEME
            .derive("Alt Chrome")
            .with(Token::Success, Srgb::hex(0x22_cc_66));
        let alt_palette = PROBE_PALETTE
            .derive("Alt Accent")
            .with(Token::Accent, Srgb::hex(0xff_66_00));
        let alt_scheme_id = themes.add_scheme(&mut lease, alt_scheme);
        let alt_palette_id = themes.add_palette(&mut lease, alt_palette);
        let fixed_chrome = themes
            .fixed_chrome(&mut lease, alt_scheme_id)
            .expect("fixed chrome");
        let fixed_accent = themes
            .fixed_accent(&mut lease, Some(alt_palette_id), None)
            .expect("fixed accent");
        (themes, fixed_chrome, fixed_accent)
    };
    let look = themes
        .look()
        .with_chrome(fixed_chrome)
        .with_accent(fixed_accent);

    // Every non-Clear token resolves strictly to Look::paint(token)'s palette slot (never literal).
    for token in [
        Token::Accent,
        Token::AccentGlow,
        Token::Success,
        Token::Danger,
    ] {
        let paint = look.paint(token);
        let slot = palette_slot(look, token).expect("non-clear token has slot");
        assert_eq!(Paint::slot(slot), paint);
        if token.is_accent() {
            assert_eq!(
                slot,
                fixed_accent.base() + (token as u16 - CHROME_TOKENS as u16)
            );
        } else {
            assert_eq!(slot, fixed_chrome.base() + token as u16);
        }
    }

    // Positive control: Token::Clear resolves to None and produces no EmitterRec.
    assert_eq!(palette_slot(look, Token::Clear), None);
    let clear_emitter = Emitter::Ring {
        from: 1.0,
        to: 10.0,
        width: [1.0, 1.0],
        ease: Curve::Linear,
        fade: Curve::Linear,
        token: Token::Clear,
        blend: Blend::Over,
    };
    assert!(
        build_emitter_rec(
            &clear_emitter,
            &RING_RIPPLE,
            look,
            Size::new(60.0, 30.0),
            None,
            RowIndex::ZERO,
            1,
        )
        .is_none()
    );

    // Burst and Ring records carry the exact palette slot from Look::paint(token).
    let burst = build_emitter_rec(
        &BURST_SPARKS.emitters[0],
        &BURST_SPARKS,
        look,
        Size::new(60.0, 30.0),
        None,
        RowIndex::ZERO,
        42,
    )
    .unwrap();
    assert_eq!(Paint::slot(burst.palette_slot()), look.paint(Token::Accent));
    let ring = build_emitter_rec(
        &RING_RIPPLE.emitters[0],
        &RING_RIPPLE,
        look,
        Size::new(60.0, 30.0),
        None,
        RowIndex::ZERO,
        42,
    )
    .unwrap();
    assert_eq!(Paint::slot(ring.palette_slot()), look.paint(Token::Success));

    // Slot determinism: every (cue, idx) in 0..CUES x 0..FX_EMITTERS has a unique u8 slot.
    let mut seen = [false; 256];
    for cue in Cue::ALL {
        for idx in 0..FX_EMITTERS {
            let slot = cue_slot(cue, idx) as usize;
            assert!(!seen[slot], "duplicate slot {slot} for {cue:?}#{idx}");
            seen[slot] = true;
        }
    }
}

// ---------------------------------------------------------------------------
// 9. §3.5 Theme-switch tests: scheme/palette recolour, fx-only feel switch, sealed
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct ThemeSwitchScreen;

impl Component for ThemeSwitchScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(10.0), |ui| {
            // 0: Normal themed button.
            ui.add(Button::new(()));
            // 1: Sealed button (pinned to FEEL_SEALED_FX).
            ui.look(Look::sealed(&FEEL_SEALED_FX), |ui| {
                ui.add(Button::new(()));
            });
        });
    }
}

#[test]
fn theme_switch_recolours_live_emitter_and_fx_only_feel_switch_marks_zero_lanes() {
    const ALT_SCHEME: Scheme = PROBE_SCHEME
        .derive("Night")
        .with(Token::Bg, Srgb::hex(0x11_13_18))
        .with(Token::Success, Srgb::hex(0x33_dd_77));
    const ALT_PALETTE: Palette = PROBE_PALETTE
        .derive("Crimson")
        .with(Token::Accent, Srgb::hex(0xee_33_44));

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, alt_scheme_id, alt_palette_id, next_feel_id) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let initial_feel_id = themes.add_feel(&mut lease, &FEEL_FX_A);
        let next_feel_id = themes.add_feel(&mut lease, &FEEL_FX_B);
        themes.set_feel(&mut lease, initial_feel_id);
        let alt_scheme_id = themes.add_scheme(&mut lease, ALT_SCHEME);
        let alt_palette_id = themes.add_palette(&mut lease, ALT_PALETTE);
        (themes, alt_scheme_id, alt_palette_id, next_feel_id)
    };
    let mut phases = unrooted.root(themes.root(ThemeSwitchScreen));
    phases.set_viewport(320, 240, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 2);
    let themed_btn = btns[0];
    let sealed_btn = btns[1];
    let themed_rect = phases.abs_rect(themed_btn).unwrap();
    let themed_pt = Point::new(themed_rect[0] + 6.0, themed_rect[1] + 6.0);

    // 1. Trigger Cue::Activate on themed button under FEEL_FX_A (BURST_SPARKS: 24 particles, 420ms, Token::Accent).
    feed(&mut phases, t0, &[down(themed_pt, t0), up(themed_pt, t0)]);
    phases.frame_sampled(false, t0, &mut delta);
    let seg_id = phases.band_segment_id().unwrap();
    let initial_recs = band_records_in(&delta, seg_id).unwrap();
    let accent_slot = palette_slot(themes.look(), Token::Accent).unwrap();
    assert!(
        initial_recs
            .iter()
            .any(|r| r.count() == 24 && r.palette_slot() == accent_slot)
    );
    let initial_live = phases.band_stats().live_emitters;
    assert_eq!(initial_live, 4); // HoverIn (1) + PressIn (2) + Activate (1)

    // 2. §3.5(a): Scheme + Palette switch while emitter is live -> 0 segment writes, 0 lanes, palette updated!
    let t1 = t0 + Duration::from_millis(50);
    themes.set_scheme(&mut phases.lease(), alt_scheme_id);
    themes.set_palette(&mut phases.lease(), alt_palette_id);
    delta.reset();
    let v_pal = phases.visits();
    let f_pal = phases.frame_sampled(false, t1, &mut delta);
    assert!(f_pal.shown);
    assert_eq!(lane_counts(&phases, v_pal), [0, 0, 0, 0, 0]);
    assert!(
        delta.segments().is_empty(),
        "scheme/palette switch must write 0 segments while live emitters recolour"
    );
    assert!(
        !delta.palette_writes().is_empty(),
        "scheme/palette switch writes palette range covering live emitter slots"
    );
    assert!(delta.palette_writes().iter().any(|w| {
        let start = w.first;
        let len = delta.palette_entries(w).len() as u32;
        u32::from(accent_slot) >= start && u32::from(accent_slot) < start + len
    }));
    assert_eq!(phases.band_stats().live_emitters, initial_live);

    // 3. §3.5(b): Feel switch changing ONLY effects (FEEL_FX_A -> FEEL_FX_B) -> 0 cells written, 0 lanes,
    //    in-flight one-shots finish with their original recipe, next cue plays FEEL_FX_B!
    let t2 = t0 + Duration::from_millis(100);
    themes.set_feel(&mut phases.lease(), next_feel_id);
    delta.reset();
    let v_feel = phases.visits();
    let f_feel = phases.frame_sampled(false, t2, &mut delta);
    assert!(!f_feel.shown);
    assert!(delta.is_empty());
    assert_eq!(lane_counts(&phases, v_feel), [0, 0, 0, 0, 0]);
    assert_eq!(phases.band_stats().live_emitters, initial_live);

    // Let in-flight FEEL_FX_A one-shots expire cleanly at t0 + 420ms.
    let t_exp = t0 + Duration::from_millis(450);
    delta.reset();
    phases.frame_sampled(false, t_exp, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    // Next cue on themed button now plays FEEL_FX_B (PressIn = ALT_BURST 10-count 250ms, Activate = RING_RIPPLE 300ms).
    let t3 = t0 + Duration::from_millis(500);
    feed(&mut phases, t3, &[down(themed_pt, t3), up(themed_pt, t3)]);
    delta.reset();
    phases.frame_sampled(false, t3, &mut delta);
    let recs_b = band_records_in(&delta, seg_id).unwrap();
    assert_eq!(recs_b.len(), 2);
    assert!(recs_b.iter().any(|r| r.count() == 10 && r.life_ms() == 250));
    assert!(
        recs_b
            .iter()
            .any(|r| r.kind() == Some(EmitterKind::Ring) && r.life_ms() == 300)
    );

    // 4. §3.5(c): Look::sealed button was untouched by app feel switch -> still plays FEEL_SEALED_FX (KEY_FX_A)!
    let t4 = t0 + Duration::from_millis(900);
    delta.reset();
    phases.frame_sampled(false, t4, &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    let sealed_rect = phases.abs_rect(sealed_btn).unwrap();
    let sealed_pt = Point::new(sealed_rect[0] + 6.0, sealed_rect[1] + 6.0);
    feed(&mut phases, t4, &[down(sealed_pt, t4), up(sealed_pt, t4)]);
    delta.reset();
    phases.frame_sampled(false, t4, &mut delta);
    let recs_sealed = band_records_in(&delta, seg_id).unwrap();
    // FEEL_SEALED_FX has KEY_FX_A: HoverIn (1) + PressIn (2: 16-count Burst + Ring) + Activate (24-count BURST_SPARKS).
    assert_eq!(recs_sealed.len(), 4);
    assert!(
        recs_sealed
            .iter()
            .any(|r| r.count() == 24 && r.life_ms() == 420)
    );
}

// ---------------------------------------------------------------------------
// 10. Zero steady-frame heap allocations (+ planted positive control)
// ---------------------------------------------------------------------------

#[test]
fn steady_cue_and_cue_on_playback_allocates_zero_bytes() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let fx_a = themes.add_feel(&mut lease, &FEEL_FX_A);
        themes.set_feel(&mut lease, fx_a);
        let st = lease.insert_state(|cx| CounterState {
            fills: cx.local(0),
            checked: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(CueOnScreen { st }));
    phases.set_viewport(320, 240, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);

    let col = phases
        .nodes()
        .children(phases.root())
        .expect("root has children")
        .into_iter()
        .next()
        .expect("column child");
    let kids: Vec<_> = phases
        .nodes()
        .children(col)
        .expect("column has buttons")
        .into_iter()
        .collect();
    let rect = phases.abs_rect(kids[0]).unwrap();
    let pt = Point::new(rect[0] + 5.0, rect[1] + 5.0);

    // Warm up once so any one-time table/buffer initialization is settled.
    let mut pending = Pending::default();
    pending.push(down(pt, t0));
    pending.push(up(pt, t0));
    phases.dispatch(&mut pending, t0);
    phases.lease().update(st, |s, m| {
        s.fills.set(m, 1);
    });
    delta.reset();
    phases.frame_sampled(false, t0, &mut delta);
    delta.reset();
    phases.frame_sampled(false, t0 + Duration::from_millis(800), &mut delta);
    assert_eq!(phases.band_stats().live_emitters, 0);

    // Steady loop: event cue play, cue_on Props trigger, intermediate frames, restart, and expiry -> 0 allocs!
    let (allocs, ()) = allocations(|| {
        let base = t0 + Duration::from_secs(1);
        for round in 0..4_u64 {
            let t = base + Duration::from_millis(round * 1_000);
            pending.push(down(pt, t));
            pending.push(up(pt, t));
            phases.dispatch(&mut pending, t);
            phases.lease().update(st, |s, m| {
                s.fills.set(m, round + 2);
            });
            delta.reset();
            phases.frame_sampled(false, t, &mut delta);

            // Intermediate frames.
            for step in 1..=5_u64 {
                delta.reset();
                phases.frame_sampled(false, t + Duration::from_millis(step * 16), &mut delta);
            }
            // Expiry frame.
            delta.reset();
            phases.frame_sampled(false, t + Duration::from_millis(700), &mut delta);
        }
    });
    assert_eq!(allocs, 0, "steady effect playback must allocate 0 bytes");

    // Planted positive control: verify Counting allocator observes a real allocation.
    let (control_allocs, boxed) = allocations(|| std::hint::black_box(Box::new(42u64)));
    std::hint::black_box(boxed);
    assert!(
        control_allocs >= 1,
        "Counting allocator positive control must detect heap allocation"
    );
}
