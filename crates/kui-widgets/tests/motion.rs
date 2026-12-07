//! Verification tests for `WM1` (chassis motion, `Cue`/`Cues`, `S-anim`
//! transitions, press scale, `MOTION_MS` ceiling, `Mute::MOTION` &
//! `MotionMode`, and 1,000-control zero steady-frame work).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::Curve as CoreCurve;
use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, DemandClass, MEASURE, PAINT, PLACE, PROPS, Phases,
    StateId, TextConfig,
};
use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, GlyphRec, QuadRec, QuadVariant, Record, RowLocal,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::feel::{
    Curve, Feel, Fill, Finish, Layer, MOTION_MS, Part, Press, Recipe, Shade, State, Sweep,
    Transition, fidelity,
};
use kui_widgets::probe;
use kui_widgets::theme::{Srgb, Token};
use kui_widgets::{
    Button, ButtonBody, CUES, Component, Cue, Cues, Interaction, Lay, Look, MotionMode, Mute,
    Toggle, ToggleBody, Ui, toggle_state,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

fn font_library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn text_cfg() -> (Config, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 256,
        ..Config::default()
    }
    .with_text(TextConfig::new(font_library(), declared));
    (cfg, style)
}

#[derive(Default)]
struct RowMirror {
    rows: BTreeMap<u32, RowLocal>,
}

impl RowMirror {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.rows.clear();
        }
        for &id in delta.removed_rows() {
            self.rows.remove(&id.index());
        }
        for write in delta.rows() {
            self.rows.insert(write.id.index(), write.row);
        }
    }

    fn get(&self, id: kui_records::PropId) -> RowLocal {
        *self.rows.get(&id.index()).expect("mirrored row")
    }
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("rect");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("rect");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    Point::new(x + 0.5 * w, y + 0.5 * h)
}

fn move_to(at: Point, t: Instant) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(t),
    }
}

fn down(at: Point, t: Instant) -> Input {
    Input::Down {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t),
    }
}

fn up(at: Point, t: Instant) -> Input {
    Input::Up {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t),
    }
}

fn tab(t: Instant) -> [Input; 2] {
    [
        Input::Key {
            key: Key::Named(NamedKey::Tab),
            scancode: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(t),
        },
        Input::Key {
            key: Key::Named(NamedKey::Tab),
            scancode: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: InputText::EMPTY,
            command: None,
            stamp: Stamp::at(t),
        },
    ]
}

fn send_and_sample(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    mirror: &mut RowMirror,
    inputs: &[Input],
    t: Instant,
) -> kui_core::visits::Visits {
    for &inp in inputs {
        pending.push(inp);
    }
    phases.dispatch(pending, t);
    delta.reset();
    let before = phases.visits();
    phases.frame_sampled(false, t, delta);
    mirror.apply(delta);
    phases.rehover(t);
    phases.visits().since(before)
}

fn sample_frame(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    mirror: &mut RowMirror,
    t: Instant,
) -> kui_core::visits::Visits {
    delta.reset();
    let before = phases.visits();
    phases.frame_sampled(false, t, delta);
    mirror.apply(delta);
    phases.visits().since(before)
}

/// kui-core's `FIRST_FRAME_LEAD` (`w-design` ruling 9, WFX1a council item
/// 2): a motion starts one 120 Hz period before the frame that stamps it.
const LEAD: Duration = Duration::from_nanos(8_333_333);

/// The instant `ms` into a motion the frame at `frame` stamped.
fn into_motion(frame: Instant, ms: u64) -> Instant {
    frame - LEAD + Duration::from_millis(ms)
}

// ---------------------------------------------------------------------------
// Probe feels with distinct sentinel durations & sweeps
// ---------------------------------------------------------------------------

const SENTINEL_PRESS: Press = Press {
    scale: 0.92,
    dy: 2.0,
};

static LINEAR_240_KEY: Recipe = Recipe {
    press: SENTINEL_PRESS,
    motion: [
        Transition::INSTANT,
        Transition {
            ms: 240,
            curve: Curve::Linear,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};

static LINEAR_240_FEEL: Feel = probe::FEEL
    .derive("linear-240")
    .part(Part::Key, &LINEAR_240_KEY);
const _: () = assert!(LINEAR_240_FEEL.fits());

static FAST_180_KEY: Recipe = Recipe {
    press: SENTINEL_PRESS,
    motion: [
        Transition::INSTANT,
        Transition {
            ms: 180,
            curve: Curve::EaseOut,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};

static SLOW_360_KEY: Recipe = Recipe {
    press: SENTINEL_PRESS,
    motion: [
        Transition::INSTANT,
        Transition {
            ms: 360,
            curve: Curve::EaseOut,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};

static FAST_180_FEEL: Feel = probe::FEEL
    .derive("fast-180")
    .part(Part::Key, &FAST_180_KEY);
static SLOW_360_FEEL: Feel = probe::FEEL
    .derive("slow-360")
    .part(Part::Key, &SLOW_360_KEY);
const _: () = assert!(FAST_180_FEEL.fits());
const _: () = assert!(SLOW_360_FEEL.fits());

static FADE_KEY: Recipe = Recipe {
    press: SENTINEL_PRESS,
    motion: [
        Transition::INSTANT,
        Transition {
            ms: 150,
            curve: Curve::Linear,
            sweep: Sweep::Scale,
        },
        Transition {
            ms: 200,
            curve: Curve::Linear,
            sweep: Sweep::Fade(0b001),
        },
        Transition {
            ms: 140,
            curve: Curve::Linear,
            sweep: Sweep::Ink,
        },
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};

static FADE_RING: Recipe = Recipe {
    motion: [
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
        Transition {
            ms: 160,
            curve: Curve::EaseOut,
            sweep: Sweep::Fade(0b001),
        },
    ],
    ..*probe::FEEL.recipe(Part::FocusRing, Finish::Neutral)
};

static FADE_FEEL: Feel = probe::FEEL
    .derive("fade-probe")
    .part(Part::Key, &FADE_KEY)
    .part(Part::FocusRing, &FADE_RING);
const _: () = assert!(FADE_FEEL.fits());

/// A hover look whose inner shadows (layers 1 and 2) are a mirrored pair.
static SPLIT_HOVER: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::RaiseHoverHi)),
    Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::ShadowLift)),
    Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::ShadowInsetDark)),
];

/// [`FADE_KEY`] with [`SPLIT_HOVER`] as its hover look, whose hover fade
/// takes layer 1 only: the fade splits the pair.
static SPLIT_FADE_KEY: Recipe = Recipe {
    states: {
        let mut states = FADE_KEY.states;
        states[State::Hover as usize].layers = SPLIT_HOVER;
        states
    },
    motion: [
        FADE_KEY.motion[0],
        FADE_KEY.motion[1],
        Transition {
            ms: 200,
            curve: Curve::Linear,
            sweep: Sweep::Fade(0b010),
        },
        FADE_KEY.motion[3],
        FADE_KEY.motion[4],
    ],
    ..FADE_KEY
};

static SPLIT_FADE_FEEL: Feel = FADE_FEEL
    .derive("split-fade-probe")
    .part(Part::Key, &SPLIT_FADE_KEY);
const _: () = assert!(SPLIT_FADE_FEEL.fits());

/// [`FADE_KEY`] with a pressed ink of its own, so a press's release changes
/// the ink and eases it (F-579). Hover keeps the idle ink and its layer fade.
static PRESS_INK_KEY: Recipe = Recipe {
    states: {
        let mut states = FADE_KEY.states;
        states[State::Pressed as usize].ink = Token::AccentInk;
        states
    },
    ..FADE_KEY
};

static PRESS_INK_FEEL: Feel = FADE_FEEL
    .derive("press-ink-probe")
    .part(Part::Key, &PRESS_INK_KEY);
const _: () = assert!(PRESS_INK_FEEL.fits());

/// A tinted key as Soft Rubber draws Buy and Sell (F-579): hover and press
/// change the ink, hover and press-in are instant, the release eases the
/// scale back and the ink.
static TINT_KEY: Recipe = Recipe {
    states: {
        let mut states = PRESS_INK_KEY.states;
        // Distinct from the idle, pressed and selected inks.
        states[State::Hover as usize].ink = Token::Text;
        states
    },
    motion: [
        Transition::INSTANT,
        FADE_KEY.motion[1],
        Transition::INSTANT,
        FADE_KEY.motion[3],
        Transition::INSTANT,
    ],
    ..FADE_KEY
};

static TINT_FEEL: Feel = FADE_FEEL.derive("tint-probe").part(Part::Key, &TINT_KEY);
const _: () = assert!(TINT_FEEL.fits());

/// Five layers, the key's cap, as Soft Rubber's tinted keys draw at rest and
/// on hover: with a four-glyph label and the focus ring, a cross-fade's two
/// labels fill the control's reserve exactly (F-579).
const FIVE_LAYERS: &[Layer] = &[
    Layer::Outer(Shade::new(4.0, 5.0, 6.0, Token::ShadowDrop)),
    Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::ShadowLift)),
    Layer::Face(Fill::Flat(Token::RaiseHi)),
    Layer::Inner(Shade::new(1.0, 1.0, 2.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.0, -1.0, 2.0, Token::ShadowLift)),
];

static TINT5_KEY: Recipe = Recipe {
    states: {
        let mut states = TINT_KEY.states;
        states[State::Idle as usize].layers = FIVE_LAYERS;
        states[State::Hover as usize].layers = FIVE_LAYERS;
        states
    },
    ..TINT_KEY
};

/// The tinted five-layer key in the neutral finish; the probe's primary key
/// (one ink in every state) to rebind to mid-ease.
static TINT5_FEEL: Feel = TINT_FEEL
    .derive("tint5-probe")
    .with(Part::Key, Finish::Neutral, &TINT5_KEY)
    .with(
        Part::Key,
        Finish::Primary,
        probe::FEEL.recipe(Part::Key, Finish::Primary),
    );
const _: () = assert!(TINT5_FEEL.fits());

/// A primary key with a hover ink of its own (neither the neutral key's
/// idle `TextStrong` nor its hover `Text`) and the neutral key's idle ink: a
/// rebind mid-hover-ease to it leaves the cross-fade's pair stale, and a
/// pointer leaving then heads back to the pair's `under` ink.
static REBIND_SAME_IDLE_KEY: Recipe = Recipe {
    states: {
        let mut states = TINT_KEY.states;
        states[State::Hover as usize].ink = Token::Muted;
        states
    },
    ..TINT_KEY
};

/// A primary key whose idle and hover inks both differ from the neutral
/// key's: a pointer leaving after a rebind mid-ease is a third ink.
static REBIND_NEW_IDLE_KEY: Recipe = Recipe {
    states: {
        let mut states = TINT_KEY.states;
        states[State::Idle as usize].ink = Token::MutedDim;
        states[State::Hover as usize].ink = Token::Muted;
        states
    },
    ..TINT_KEY
};

static REBIND_SAME_IDLE_FEEL: Feel = TINT_FEEL.derive("rebind-same-idle-probe").with(
    Part::Key,
    Finish::Primary,
    &REBIND_SAME_IDLE_KEY,
);
const _: () = assert!(REBIND_SAME_IDLE_FEEL.fits());

static REBIND_NEW_IDLE_FEEL: Feel = TINT_FEEL.derive("rebind-new-idle-probe").with(
    Part::Key,
    Finish::Primary,
    &REBIND_NEW_IDLE_KEY,
);
const _: () = assert!(REBIND_NEW_IDLE_FEEL.fits());

/// A tinted key whose hover draws no label (`Clear` ink).
static HOVER_CLEAR_KEY: Recipe = Recipe {
    states: {
        let mut states = TINT_KEY.states;
        states[State::Hover as usize].ink = Token::Clear;
        states
    },
    ..TINT_KEY
};

static HOVER_CLEAR_FEEL: Feel = TINT_FEEL
    .derive("hover-clear-probe")
    .part(Part::Key, &HOVER_CLEAR_KEY);
const _: () = assert!(HOVER_CLEAR_FEEL.fits());

/// Soft Rubber's two-ink key: hover and pressed share one ink, idle has
/// another; the release eases the scale over 300 ms, longer than the ink.
static TWO_INK_KEY: Recipe = Recipe {
    states: {
        let mut states = FADE_KEY.states;
        states[State::Hover as usize].ink = Token::Text;
        states[State::Pressed as usize].ink = Token::Text;
        states
    },
    motion: [
        Transition::INSTANT,
        Transition {
            ms: 300,
            curve: Curve::Linear,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        FADE_KEY.motion[3],
        Transition::INSTANT,
    ],
    ..FADE_KEY
};

static TWO_INK_FEEL: Feel = FADE_FEEL
    .derive("two-ink-probe")
    .part(Part::Key, &TWO_INK_KEY);
const _: () = assert!(TWO_INK_FEEL.fits());

/// A hover motion that names `Sweep::Ink`, with one ink at rest and on hover:
/// the label's ink has one owner, `Motion::Ink`, so this hover eases nothing.
static HOVER_SWEEP_INK_KEY: Recipe = Recipe {
    motion: [
        Transition::INSTANT,
        FADE_KEY.motion[1],
        Transition {
            ms: 140,
            curve: Curve::Linear,
            sweep: Sweep::Ink,
        },
        FADE_KEY.motion[3],
        Transition::INSTANT,
    ],
    ..FADE_KEY
};

static HOVER_SWEEP_INK_FEEL: Feel = FADE_FEEL
    .derive("hover-sweep-ink-probe")
    .part(Part::Key, &HOVER_SWEEP_INK_KEY);
const _: () = assert!(HOVER_SWEEP_INK_FEEL.fits());

static BOUNDARY_600_KEY: Recipe = Recipe {
    motion: [
        Transition::INSTANT,
        Transition {
            ms: MOTION_MS,
            curve: Curve::Ease,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static BOUNDARY_600_FEEL: Feel = probe::FEEL
    .derive("boundary-600")
    .part(Part::Key, &BOUNDARY_600_KEY);
const _: () = assert!(BOUNDARY_600_FEEL.fits());

static OVER_601_KEY: Recipe = Recipe {
    motion: [
        Transition::INSTANT,
        Transition {
            ms: MOTION_MS + 1,
            curve: Curve::Ease,
            sweep: Sweep::Scale,
        },
        Transition::INSTANT,
        Transition::INSTANT,
        Transition::INSTANT,
    ],
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static OVER_601_FEEL: Feel = probe::FEEL
    .derive("over-601")
    .part(Part::Key, &OVER_601_KEY);

static BAD_SCALE_KEY: Recipe = Recipe {
    press: Press {
        scale: 0.0,
        dy: 0.0,
    },
    ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static BAD_SCALE_FEEL: Feel = probe::FEEL
    .derive("bad-scale")
    .part(Part::Key, &BAD_SCALE_KEY);

// ---------------------------------------------------------------------------
// 1. Cue / Cues bitset & Interaction cue matrix
// ---------------------------------------------------------------------------

#[test]
fn cue_bitset_and_interaction_event_matrix() {
    assert_eq!(CUES, 13);
    assert_eq!(Cue::ALL.len(), CUES);
    let mut all = Cues::EMPTY;
    for (i, &cue) in Cue::ALL.iter().enumerate() {
        assert_eq!(cue as usize, i);
        assert_eq!(cue.bit(), 1u16 << i);
        assert!(!all.contains(cue));
        all |= cue;
        assert!(all.contains(cue));
    }
    assert_eq!(all.bits(), (1u16 << CUES) - 1);
    let pair = Cue::PressIn | Cue::HoverIn;
    assert!(pair.contains(Cue::PressIn));
    assert!(pair.contains(Cue::HoverIn));
    assert!(!pair.contains(Cue::Release));
    assert!(pair.intersects(Cues::of(Cue::HoverIn)));
    assert!(!pair.intersects(Cues::of(Cue::Activate)));
    assert!(Cues::EMPTY.is_empty());

    let size = Size::new(100.0, 40.0);
    let inside = Point::new(50.0, 20.0);
    let outside = Point::new(150.0, 20.0);

    // Enabled hover -> press -> release + activate -> leave.
    let mut i = Interaction::default();
    let r = i.event(&Event::Enter, true, size);
    assert_eq!(r.cues, Cues::of(Cue::HoverIn));
    assert!(r.changed);

    let r = i.event(
        &Event::Down {
            button: Pointer::Primary,
            at: inside,
            modifiers: Modifiers::NONE,
        },
        true,
        size,
    );
    assert_eq!(r.cues, Cues::of(Cue::PressIn));
    assert!(r.capture && r.changed);

    let r = i.event(
        &Event::Up {
            button: Pointer::Primary,
            at: inside,
            modifiers: Modifiers::NONE,
        },
        true,
        size,
    );
    assert_eq!(r.cues, Cue::Release | Cue::Activate);
    assert!(r.activate && r.changed);

    let r = i.event(&Event::Leave, true, size);
    assert_eq!(r.cues, Cues::of(Cue::HoverOut));

    // Drag-out releases + hovers out WITHOUT activating.
    let _ = i.event(
        &Event::Down {
            button: Pointer::Primary,
            at: inside,
            modifiers: Modifiers::NONE,
        },
        true,
        size,
    );
    let r = i.event(&Event::Move { at: outside }, true, size);
    assert_eq!(r.cues, Cue::Release | Cue::HoverOut);
    assert!(!r.activate);

    // FocusGained visible vs non-visible; Space press/release/activate; Enter activate.
    let mut k = Interaction::default();
    let r = k.event(
        &Event::FocusGained {
            by: kui_core::input::FocusCause::Pointer,
            visible: false,
        },
        true,
        size,
    );
    assert!(r.cues.is_empty());
    let r = k.event(
        &Event::FocusGained {
            by: kui_core::input::FocusCause::Keyboard,
            visible: true,
        },
        true,
        size,
    );
    assert_eq!(r.cues, Cues::of(Cue::FocusIn));

    let space = |pressed| Event::Key {
        key: Key::Named(NamedKey::Space),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: "",
        command: None,
    };
    assert_eq!(
        k.event(&space(true), true, size).cues,
        Cues::of(Cue::PressIn)
    );
    assert_eq!(
        k.event(&space(false), true, size).cues,
        Cue::Release | Cue::Activate
    );

    let enter = Event::Key {
        key: Key::Named(NamedKey::Enter),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: "",
        command: None,
    };
    assert_eq!(k.event(&enter, true, size).cues, Cues::of(Cue::Activate));

    // Disabled primary down emits Cue::Blocked (no HoverIn / PressIn).
    let mut d = Interaction::default();
    assert!(d.event(&Event::Enter, false, size).cues.is_empty());
    assert!(d.event(&Event::Leave, false, size).cues.is_empty());
    let r = d.event(
        &Event::Down {
            button: Pointer::Primary,
            at: inside,
            modifiers: Modifiers::NONE,
        },
        false,
        size,
    );
    assert_eq!(r.cues, Cues::of(Cue::Blocked));
    assert_eq!(r.handled, Handled::Yes);
    assert!(!r.capture && !r.activate);
}

// ---------------------------------------------------------------------------
// 2. Curve bridge & Feel::fits() MOTION_MS ceiling
// ---------------------------------------------------------------------------

#[test]
fn curve_bridge_and_fits_enforces_motion_ms_ceiling() {
    const { assert!(MOTION_MS == 600) };
    const { assert!(fidelity::MOTION) };

    let pairs = [
        (Curve::Linear, CoreCurve::Linear),
        (Curve::Ease, CoreCurve::EASE),
        (Curve::EaseOut, CoreCurve::EaseOut),
        (Curve::EaseInOut, CoreCurve::EaseInOut),
        (
            Curve::Bezier([0.22, 1.0, 0.36, 1.0]),
            CoreCurve::CubicBezier([0.22, 1.0, 0.36, 1.0]),
        ),
        (Curve::Snap, CoreCurve::Snap),
    ];
    for (w_curve, c_curve) in pairs {
        assert_eq!(w_curve.to_core(), c_curve);
        assert_eq!(CoreCurve::from(w_curve), c_curve);
        for step in 0..=10 {
            let t = step as f32 / 10.0;
            assert!((w_curve.to_core().sample(t) - c_curve.sample(t)).abs() < 1e-6);
        }
    }

    assert!(BOUNDARY_600_FEEL.fits(), "600 ms fits at exact ceiling");
    assert!(!OVER_601_FEEL.fits(), "601 ms must be rejected by fits()");
    assert!(
        !BAD_SCALE_FEEL.fits(),
        "non-positive press.scale must be rejected by fits()"
    );
}

#[test]
#[should_panic(expected = "MOTION_MS")]
fn button_pinned_recipe_over_motion_ms_panics() {
    let _ = Button::new(()).recipe(&OVER_601_KEY);
}

#[test]
#[should_panic(expected = "cap")]
fn sealed_feel_over_motion_ms_panics() {
    let _ = Look::sealed(&OVER_601_FEEL);
}

// ---------------------------------------------------------------------------
// 3. Instant PressIn snap + eased S-anim Release + sentinel duration comparison
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct SingleButton;

impl Component for SingleButton {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build()
            .sized(SizedBox::fixed(Size::new(100.0, 40.0)))
            .show(|ui| {
                ui.add(Button::new(()));
            });
    }
}

fn mount_single(feel: &'static Feel, t0: Instant) -> (Phases, RowMirror, NodeId) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, feel);
    let themes = theme.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(SingleButton));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    (phases, mirror, btn)
}

#[test]
fn press_snaps_instantly_and_release_eases_via_sanim_with_zero_segment_writes() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, btn) = mount_single(&LINEAR_240_FEEL, t0);
    let mut pending = Pending::new();
    let mut delta = FrameDelta::with_capacity(DELTA);
    let row0 = phases.nodes().node(btn).unwrap().rows().get(0).unwrap();
    let center = center_of(&phases, btn);

    // At rest: identity affine, 0 active animations, 0 frame demand.
    assert_eq!(
        mirror.get(row0).affine,
        [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]
    );
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());

    // PressIn: w-design ruling 9 — first press frame immediately snaps scale = 0.92 around (50, 20).
    let v_press = send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(center, t0), down(center, t0)],
        t0,
    );
    assert_eq!(v_press.lane(PAINT), 1);
    assert_eq!(v_press.lane(PROPS), 1);
    assert_eq!(phases.active_animations(), 0, "PressIn snaps immediately");
    let aff = mirror.get(row0).affine;
    assert!((aff[0][0] - 0.92).abs() < 1e-5, "scale_x={}", aff[0][0]);
    assert!((aff[1][1] - 0.92).abs() < 1e-5, "scale_y={}", aff[1][1]);
    assert!((aff[2][0] - 50.0 * 0.08).abs() < 1e-4, "tx={}", aff[2][0]);
    assert!((aff[2][1] - 20.0 * 0.08).abs() < 1e-4, "ty={}", aff[2][1]);

    // Release at t_rel: Paint flips to Hover once; S-anim track drives 240 ms linear return.
    let t_rel = t0 + Duration::from_millis(20);
    let v_rel = send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(center, t_rel)],
        t_rel,
    );
    assert_eq!(v_rel.lane(PAINT), 1);
    assert_eq!(v_rel.lane(PROPS), 1);
    assert_eq!(phases.active_animations(), 1);
    assert_eq!(phases.pending_class(), DemandClass::Decorative);
    assert!(phases.wants_frame());

    // Mid-flight samples at 25%, 50%, 75%: ZERO Paint, ZERO segment writes, 1 Props row write!
    for (ms, expected_t) in [(60_u64, 0.75_f32), (120, 0.50), (180, 0.25)] {
        let t = into_motion(t_rel, ms);
        let v = sample_frame(&mut phases, &mut delta, &mut mirror, t);
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PAINT), 0, "no Paint during scale ease at {ms}ms");
        assert_eq!(v.lane(PROPS), 1, "exactly 1 Props visit at {ms}ms");
        assert!(delta.segments().is_empty(), "0 segment writes for scale");
        assert_eq!(delta.rows().len(), 1, "1 row write (72 B) per tick");
        let a = mirror.get(row0).affine;
        let want_s = 1.0 + (0.92 - 1.0) * expected_t;
        assert!(
            (a[0][0] - want_s).abs() < 1e-4,
            "ms={ms} got={} want={want_s}",
            a[0][0]
        );
        // R3: row(0) eases centered scale ONLY (zero `press.dy` face jump on release).
        assert!(
            (a[2][1] - 20.0 * (1.0 - want_s)).abs() < 1e-3,
            "ms={ms} ty={} expected pure scale-centering {}",
            a[2][1],
            20.0 * (1.0 - want_s)
        );
    }

    // Settle at t_rel + 240ms: exact identity written once, animation retired,
    // and one same-frame Paint returns resting records to ungrouped origin_row (`P1`).
    let origin = phases
        .nodes()
        .node(btn)
        .unwrap()
        .origin_row()
        .unwrap()
        .index();
    let t_end = into_motion(t_rel, 240);
    let v_end = sample_frame(&mut phases, &mut delta, &mut mirror, t_end);
    assert_eq!(v_end.lane(PAINT), 1);
    assert_eq!(v_end.lane(PROPS), 1);
    assert_eq!(
        mirror.get(row0).affine,
        [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]
    );
    let settled_quads = segment_quads_of(&delta, btn);
    assert!(
        !settled_quads.is_empty() && settled_quads.iter().all(|q| q.row() == origin),
        "P1: settled control must return its records to ungrouped origin_row"
    );
    assert!(phases.recheck_paint().is_empty());
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);

    // Post-settle idle tick does literally zero work.
    let v_idle = sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t_end + Duration::from_millis(16),
    );
    assert_eq!(v_idle.nodes_visited(), 0);
    assert!(delta.is_empty());
}

#[test]
fn probe_feels_with_distinct_release_durations_settle_at_their_own_ms() {
    let t0 = Instant::now();
    let t_rel = t0 + Duration::from_millis(20);
    let mut delta = FrameDelta::with_capacity(DELTA);

    // Positive control: distinct probe durations (180 ms vs 360 ms) settle at their own ms.
    let (mut p_fast, mut m_fast, b_fast) = mount_single(&FAST_180_FEEL, t0);
    let (mut p_slow, mut m_slow, b_slow) = mount_single(&SLOW_360_FEEL, t0);
    let r_fast = p_fast.nodes().node(b_fast).unwrap().rows().get(0).unwrap();
    let r_slow = p_slow.nodes().node(b_slow).unwrap().rows().get(0).unwrap();
    let c_fast = center_of(&p_fast, b_fast);
    let c_slow = center_of(&p_slow, b_slow);
    let mut pend_f = Pending::new();
    let mut pend_s = Pending::new();
    send_and_sample(
        &mut p_fast,
        &mut pend_f,
        &mut delta,
        &mut m_fast,
        &[move_to(c_fast, t0), down(c_fast, t0)],
        t0,
    );
    send_and_sample(
        &mut p_slow,
        &mut pend_s,
        &mut delta,
        &mut m_slow,
        &[move_to(c_slow, t0), down(c_slow, t0)],
        t0,
    );
    send_and_sample(
        &mut p_fast,
        &mut pend_f,
        &mut delta,
        &mut m_fast,
        &[up(c_fast, t_rel)],
        t_rel,
    );
    send_and_sample(
        &mut p_slow,
        &mut pend_s,
        &mut delta,
        &mut m_slow,
        &[up(c_slow, t_rel)],
        t_rel,
    );

    let t_check = t_rel + Duration::from_millis(200);
    sample_frame(&mut p_fast, &mut delta, &mut m_fast, t_check);
    sample_frame(&mut p_slow, &mut delta, &mut m_slow, t_check);
    assert_eq!(
        p_fast.active_animations(),
        0,
        "180 ms probe settled by 200 ms"
    );
    assert_eq!(m_fast.get(r_fast).affine[0][0], 1.0);
    assert_eq!(
        p_slow.active_animations(),
        1,
        "360 ms probe still active at 200 ms"
    );
    assert!(m_slow.get(r_slow).affine[0][0] < 0.99);
}

// ---------------------------------------------------------------------------
// 4. Hover / Focus / Select / Ink fades + C0 retarget + cap safety
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ToggleState {
        checked: Local<bool>,
    }
}

fn flip_toggle(cx: &mut ActionCx<'_>, st: StateId<ToggleState>, (): (), (): ()) {
    cx.update(st, |s, marks| s.checked.edit(marks, |c| *c = !*c));
}

#[derive(PartialEq)]
struct FadeScreen {
    st: StateId<ToggleState>,
    style: StyleId,
}

impl Component for FadeScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let checked = *ui.read(&ui.state(self.st).checked);
        ui.build().column().gap(12.0).show(|ui| {
            ui.build()
                .sized(SizedBox::fixed(Size::new(100.0, 36.0)))
                .show(|ui| {
                    ui.add(Button::labeled("Go", self.style, ()));
                });
            ui.build()
                .sized(SizedBox::fixed(Size::new(100.0, 36.0)))
                .show(|ui| {
                    ui.add(Toggle::labeled(
                        checked,
                        "Arm",
                        self.style,
                        Action::new(self.st, (), flip_toggle),
                    ));
                });
        });
    }
}

fn mount_fade_screen(t0: Instant) -> (Phases, RowMirror, StateId<ToggleState>, NodeId, NodeId) {
    mount_fade_screen_in(t0, &FADE_FEEL)
}

/// One labelled key whose finish follows the state's flag: neutral, or
/// primary once the flag is set (a rebind the key gets no event for).
#[derive(PartialEq)]
struct InkScreen {
    st: StateId<ToggleState>,
    style: StyleId,
    label: &'static str,
}

impl Component for InkScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let primary = *ui.read(&ui.state(self.st).checked);
        let finish = if primary {
            Finish::Primary
        } else {
            Finish::Neutral
        };
        ui.build().column().gap(12.0).show(|ui| {
            ui.build()
                .sized(SizedBox::fixed(Size::new(120.0, 36.0)))
                .show(|ui| {
                    ui.add(Button::labeled(self.label, self.style, ()).finish(finish));
                });
        });
    }
}

fn mount_ink_screen(
    t0: Instant,
    feel: &'static Feel,
    label: &'static str,
) -> (Phases, RowMirror, StateId<ToggleState>, NodeId) {
    let (cfg, style) = text_cfg();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 160, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, feel);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| ToggleState {
            checked: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(InkScreen { st, style, label }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    (phases, mirror, st, btn)
}

fn mount_fade_screen_in(
    t0: Instant,
    feel: &'static Feel,
) -> (Phases, RowMirror, StateId<ToggleState>, NodeId, NodeId) {
    let (cfg, style) = text_cfg();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 160, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, feel);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| ToggleState {
            checked: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(FadeScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let tog = nodes_of::<ToggleBody<Action<ToggleState, (), ()>>>(&phases)[0];
    (phases, mirror, st, btn, tog)
}

#[test]
fn hover_and_focus_fades_retarget_c0_without_overflowing_caps() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen(t0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = phases.nodes().node(btn).unwrap().rows().get(1).unwrap();
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);

    // 1. HoverIn fades destination-state layer 0 on row(1) over 200 ms without exceeding Part::Key.cap().
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let seg_quads: usize = delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == btn.index())
        .flat_map(|s| delta.runs_of(s))
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .map(<[QuadRec]>::len)
        .sum();
    assert!(
        seg_quads <= Part::Key.cap() as usize,
        "destination-only layers <= cap"
    );
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    let first = LEAD.as_secs_f32() / 0.2;
    assert!(
        (mirror.get(btn_row1).opacity - first).abs() < 1e-5,
        "the HoverIn frame already shows one period of the fade"
    );

    // Mid-flight at 80 ms (40% of 200 ms linear): opacity == 0.4, Paint == 0!
    let t_mid = into_motion(t0, 80);
    let v_mid = sample_frame(&mut phases, &mut delta, &mut mirror, t_mid);
    assert_eq!(v_mid.lane(PAINT), 0);
    assert_eq!(v_mid.lane(PROPS), 1);
    assert!((mirror.get(btn_row1).opacity - 0.4).abs() < 1e-4);

    // Mid-flight HoverOut retarget on the next frame: it starts at t_mid, C0
    // continuous from the drawn 0.4 -> 1.0 over 200 ms, one period in!
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t_mid)],
        t_mid + LEAD,
    );
    let op_retarget = mirror.get(btn_row1).opacity;
    assert!(
        (op_retarget - (0.4 + 0.6 * first)).abs() < 1e-4,
        "C0 retarget must start at the drawn 0.4, got {op_retarget}"
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t_mid + Duration::from_millis(100),
    );
    assert!(
        (mirror.get(btn_row1).opacity - 0.7).abs() < 1e-4,
        "halfway from 0.4 to 1.0 is 0.7, got {}",
        mirror.get(btn_row1).opacity
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t_mid + Duration::from_millis(200),
    );
    assert!((mirror.get(btn_row1).opacity - 1.0).abs() < 1e-5);
    assert_eq!(phases.active_animations(), 0);

    // 2. FocusIn via Tab fades focus ring on row(1) over 160 ms EaseOut.
    let t_tab = t_mid + Duration::from_millis(250);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &tab(t_tab),
        t_tab,
    );
    assert_eq!(phases.focused(), Some(btn));
    assert_eq!(phases.active_animations(), 1);
    let ring = mirror.get(btn_row1).opacity;
    assert!(ring > 0.0 && ring < 0.2, "one period of the ring: {ring}");
    let v_ring = sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t_tab, 80));
    assert_eq!(v_ring.lane(PAINT), 0);
    assert!(mirror.get(btn_row1).opacity > 0.65 && mirror.get(btn_row1).opacity < 1.0);
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        into_motion(t_tab, 160),
    );
    assert!((mirror.get(btn_row1).opacity - 1.0).abs() < 1e-5);
    assert_eq!(phases.active_animations(), 0);
}

/// A fade that takes one layer of a mirrored inner pair draws the pair as
/// two records, the faded one on the fade row and the other on the chassis
/// row: one record rides one row, so a pair split by the fade mask must not
/// be merged.
#[test]
fn a_fade_that_splits_a_mirrored_pair_draws_two_inset_records() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &SPLIT_FADE_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let fade_row = phases
        .nodes()
        .node(btn)
        .unwrap()
        .rows()
        .get(1)
        .unwrap()
        .index();
    let btn_c = center_of(&phases, btn);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let quads: Vec<QuadRec> = delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == btn.index())
        .flat_map(|s| delta.runs_of(s))
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect();
    let insets: Vec<&QuadRec> = quads
        .iter()
        .filter(|q| q.variant() == Some(QuadVariant::InsetShadow))
        .collect();
    assert_eq!(insets.len(), 2, "the split pair is two records: {insets:?}");
    assert!(insets.iter().all(|q| !q.is_inset_pair()));
    // Layer 0, the face, is not faded: it rides the chassis row.
    let chassis_row = quads
        .iter()
        .find(|q| q.variant() == Some(QuadVariant::Rect))
        .expect("the face")
        .row();
    assert_ne!(chassis_row, fade_row);
    let lift = insets
        .iter()
        .find(|q| q.inset_offset() == [1.5, 1.5])
        .expect("the faded lift");
    let shade = insets
        .iter()
        .find(|q| q.inset_offset() == [-1.5, -1.5])
        .expect("the shade");
    assert_eq!(lift.row(), fade_row, "layer 1 fades");
    assert_eq!(shade.row(), chassis_row, "layer 2 stays on the chassis");
}

#[test]
fn toggle_select_flips_ink_and_latched_hover_does_zero_work() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, st, _btn, tog) = mount_fade_screen(t0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let tog_row1 = phases.nodes().node(tog).unwrap().rows().get(1).unwrap();
    let tog_c = center_of(&phases, tog);
    let away = Point::new(220.0, 140.0);

    // Toggle click activates (Select): its ink flips in the click's own frame
    // (F-579: only a release eases ink, and a select is not a release), and
    // once latched (`Selected`), hovering it starts ZERO animations & runs ZERO Paint!
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t0), down(tog_c, t0)],
        t0,
    );
    let t_up = t0 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(tog_c, t_up)],
        t_up,
    );
    let click = segment_glyphs_of(&delta, tog);
    assert!(
        !click.is_empty() && click.iter().all(|g| g.row() != tog_row1.index()),
        "the select flips the label's ink in place, off row(1)"
    );
    let checked = {
        let lease = phases.lease();
        *lease.state(st).unwrap().checked.get(&lease)
    };
    assert!(checked);
    assert_eq!(
        toggle_state(
            phases
                .body::<ToggleBody<Action<ToggleState, (), ()>>>(tog)
                .unwrap()
                .interaction(),
            true,
            true
        ),
        State::Selected
    );
    // No ink fade: at +70 ms the label's row is still fully opaque.
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t_up, 70));
    assert!((mirror.get(tog_row1).opacity - 1.0).abs() < 1e-6);
    // Settle the release (150ms) by +160 ms.
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t_up + Duration::from_millis(160),
    );
    assert_eq!(phases.active_animations(), 0);

    // Hovering out and back over a latched Toggle runs 0 Paint, 0 Props, 0 animations!
    let t_hov = t_up + Duration::from_millis(200);
    let v_out = send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t_hov)],
        t_hov,
    );
    let v_in = send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t_hov + Duration::from_millis(10))],
        t_hov + Duration::from_millis(10),
    );
    assert_eq!(v_out.lane(PAINT), 0);
    assert_eq!(v_in.lane(PAINT), 0);
    assert_eq!(v_out.lane(PROPS), 0);
    assert_eq!(v_in.lane(PROPS), 0);
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(phases.paint_stats().over_reserve, 0);
}

// ---------------------------------------------------------------------------
// 5. Mute::MOTION & MotionMode::Off override live AND Look::sealed subtrees
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct PolicyScreen;

impl Component for PolicyScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(100.0, 36.0));
        ui.build().column().gap(8.0).show(|ui| {
            // 0: live ambient button
            ui.build().sized(fixed).show(|ui| {
                ui.add(Button::new(()));
            });
            // 1: sealed button (unmuted)
            ui.look(Look::sealed(&LINEAR_240_FEEL), |ui| {
                ui.build().sized(fixed).show(|ui| {
                    ui.add(Button::new(()));
                });
            });
            // 2: sealed button with Mute::MOTION
            ui.look(Look::sealed(&LINEAR_240_FEEL).mute(Mute::MOTION), |ui| {
                ui.build().sized(fixed).show(|ui| {
                    ui.add(Button::new(()));
                });
            });
        });
    }
}

#[test]
fn mute_motion_and_motion_mode_off_override_live_and_sealed_subtrees() {
    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(240, 320, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let themes = theme.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(PolicyScreen));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 3);
    let row0 = |id| phases.nodes().node(id).unwrap().rows().get(0).unwrap();
    let (r0, r1, r2) = (row0(btns[0]), row0(btns[1]), row0(btns[2]));
    let [c0, c1, c2] = [0, 1, 2].map(|i| center_of(&phases, btns[i]));
    let id_aff = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

    assert_eq!(themes.motion(&phases.lease()), MotionMode::Full);

    // 1. Muted sealed button (btns[2]): PressIn snaps, Release flips instantly (0 tracks).
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c2, t0), down(c2, t0)],
        t0,
    );
    assert!((mirror.get(r2).affine[0][0] - 0.92).abs() < 1e-5);
    let t1 = t0 + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(c2, t1)],
        t1,
    );
    assert_eq!(
        phases.active_animations(),
        0,
        "Mute::MOTION skips release ease"
    );
    assert_eq!(mirror.get(r2).affine[0][0], 1.0);

    // 2. MotionMode::Calm still lets one-shot transitions play on live & sealed buttons.
    themes.set_motion(&mut phases.lease(), MotionMode::Calm);
    assert_eq!(themes.motion(&phases.lease()), MotionMode::Calm);
    let t2 = t1 + Duration::from_millis(10);
    for c in [c0, c1] {
        send_and_sample(
            &mut phases,
            &mut pending,
            &mut delta,
            &mut mirror,
            &[move_to(c, t2), down(c, t2), up(c, t2)],
            t2,
        );
    }
    assert_eq!(
        phases.active_animations(),
        2,
        "both live & sealed animate in Calm"
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t2 + Duration::from_millis(60),
    );
    assert!(mirror.get(r0).affine[0][0] < 0.99 && mirror.get(r1).affine[0][0] < 0.99);

    // 3. Switching to MotionMode::Off mid-flight snaps BOTH live & sealed immediately to identity!
    themes.set_motion(&mut phases.lease(), MotionMode::Off);
    assert_eq!(themes.motion(&phases.lease()), MotionMode::Off);
    let t3 = t2 + Duration::from_millis(70);
    sample_frame(&mut phases, &mut delta, &mut mirror, t3);
    assert_eq!(mirror.get(r0).affine[0][0], 1.0);
    assert_eq!(mirror.get(r1).affine[0][0], 1.0);
    assert_eq!(phases.active_animations(), 0);

    // R2: returning to MotionMode::Full + running a FULL frame must NOT resurrect stale press_t!
    themes.set_motion(&mut phases.lease(), MotionMode::Full);
    delta.reset();
    phases.frame_sampled(true, t3 + Duration::from_millis(5), &mut delta);
    mirror.apply(&delta);
    assert_eq!(
        mirror.get(r0).affine,
        id_aff,
        "R2: btns[0] identity after Off -> Full"
    );
    assert_eq!(
        mirror.get(r1).affine,
        id_aff,
        "R2: btns[1] identity after Off -> Full"
    );
    themes.set_motion(&mut phases.lease(), MotionMode::Off);

    // 4. New press & release on sealed button under MotionMode::Off: 0 animations!
    let t4 = t3 + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c1, t4), down(c1, t4)],
        t4,
    );
    assert!((mirror.get(r1).affine[0][0] - 0.92).abs() < 1e-5);
    let t5 = t4 + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(c1, t5)],
        t5,
    );
    assert_eq!(
        phases.active_animations(),
        0,
        "MotionMode::Off overrides Look::sealed (§2.4)"
    );
    assert_eq!(mirror.get(r1).affine[0][0], 1.0);
    assert!(!phases.wants_frame());
}

// ---------------------------------------------------------------------------
// 6. 1,000 mounted controls at rest & after settle: 0 visits, 0 writes
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct ThousandBoard;

impl Component for ThousandBoard {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().column().gap(2.0).show(|ui| {
            for row in 0..25 {
                ui.build().row().gap(2.0).key(row).show(|ui| {
                    for col in 0..40 {
                        let id = row * 40 + col;
                        ui.add(Button::new(()).key(id));
                    }
                });
            }
        });
    }
}

#[test]
fn thousand_controls_at_rest_and_after_settle_do_zero_work() {
    let t0 = Instant::now();
    let cfg = Config {
        nodes: 2_048,
        rows: 4_096,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(2_048, 2_048, 1.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let themes = theme.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(ThousandBoard));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 1_000);

    // Steady rest frame on 1,000 controls: 0 visits, 0 row writes, 0 segment writes!
    let v_rest = sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(16),
    );
    assert_eq!(v_rest.nodes_visited(), 0);
    assert!(delta.is_empty());
    assert!(!phases.wants_frame());

    // Click 1 button out of 1,000 -> release -> mid-flight visits ONLY that 1 node!
    let target = btns[42];
    let pt = center_of(&phases, target);
    let t1 = t0 + Duration::from_millis(32);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(pt, t1), down(pt, t1)],
        t1,
    );
    let t2 = t1 + Duration::from_millis(16);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(pt, t2)],
        t2,
    );

    let v_mid = sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t2 + Duration::from_millis(120),
    );
    assert_eq!(
        v_mid.nodes_visited(),
        1,
        "only the 1 animating control runs"
    );
    assert_eq!(v_mid.lane(PROPS), 1);
    assert_eq!(v_mid.lane(PAINT), 0);
    assert_eq!(delta.rows().len(), 1);
    assert!(delta.segments().is_empty());

    // Settle and verify zero steady work afterward.
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t2 + Duration::from_millis(240),
    );
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
    let v_after = sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t2 + Duration::from_millis(260),
    );
    assert_eq!(v_after.nodes_visited(), 0);
    assert!(delta.is_empty());
}

// ---------------------------------------------------------------------------
// 7. Batch 6 Review Regressions: R1, R3, P1, R6, and R8
// ---------------------------------------------------------------------------

fn segment_quads_of(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s))
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn segment_glyphs_of(delta: &FrameDelta, node: NodeId) -> Vec<GlyphRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s))
        .filter_map(|r| delta.run_records::<GlyphRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn row1_index(phases: &Phases, id: NodeId) -> u32 {
    phases
        .nodes()
        .node(id)
        .unwrap()
        .rows()
        .get(1)
        .unwrap()
        .index()
}

fn origin_index(phases: &Phases, id: NodeId) -> u32 {
    phases
        .nodes()
        .node(id)
        .unwrap()
        .origin_row()
        .unwrap()
        .index()
}

/// The label's glyphs a frame recorded, split into those fading in on
/// `row(1)` and the rest.
fn split_row1(delta: &FrameDelta, node: NodeId, row1: u32) -> (Vec<GlyphRec>, Vec<GlyphRec>) {
    segment_glyphs_of(delta, node)
        .into_iter()
        .partition(|g| g.row() == row1)
}

/// F-579 (owner, 2026-12-01): a tinted key's ink takes the motion of its
/// cause, as Soft Rubber's Buy and Sell keys need. A hover or a release eases
/// it as a cross-fade (the label it leaves stays under the fading-in one, so
/// the label never thins); a press-in flips it in its own frame.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one key through hover, press, release and hover-out"
)]
fn a_tinted_keys_ink_cross_fades_on_hover_and_release_and_flips_on_press() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &TINT_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_orig = origin_index(&phases, btn);
    let row1 = phases.nodes().node(btn).unwrap().rows().get(1).unwrap();
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);

    // Hover: the hover ink fades in over the idle label, which stays under it.
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let (hover_in, under) = split_row1(&delta, btn, btn_row1);
    assert!(
        !hover_in.is_empty(),
        "hover: the hover ink fades in on row(1)"
    );
    assert_eq!(
        under.len(),
        hover_in.len(),
        "hover: the idle label stays under it"
    );
    assert!(
        under.iter().all(|g| g.color() != hover_in[0].color()),
        "hover: two inks"
    );
    let hover_ink = hover_in[0].color();
    let idle_ink = under[0].color();
    assert_eq!(phases.active_animations(), 1, "hover: one ink track");
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t0, 70));
    assert!(
        (mirror.get(row1).opacity - 0.5).abs() < 1e-3,
        "hover: mid-ease"
    );
    let t_rest = t0 + Duration::from_millis(160);
    sample_frame(&mut phases, &mut delta, &mut mirror, t_rest);
    assert_eq!(phases.active_animations(), 0);
    let rest = segment_glyphs_of(&delta, btn);
    assert!(
        !rest.is_empty()
            && rest
                .iter()
                .all(|g| g.row() == btn_orig && g.color() == hover_ink)
    );

    // Press-in: the pressed ink lands in the press's own frame; no ink track.
    let t1 = t_rest + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[down(btn_c, t1)],
        t1,
    );
    let pressed = segment_glyphs_of(&delta, btn);
    assert!(
        !pressed.is_empty() && pressed.iter().all(|g| g.row() != btn_row1),
        "press-in: the label keeps its row"
    );
    let pressed_ink = pressed[0].color();
    assert!(pressed_ink != hover_ink, "press-in: the pressed ink");
    assert_eq!(phases.active_animations(), 0, "press-in: no ink track");

    // Release: the hover ink fades in over the pressed label.
    let t2 = t1 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(btn_c, t2)],
        t2,
    );
    let (back, under) = split_row1(&delta, btn, btn_row1);
    assert!(!back.is_empty() && back.iter().all(|g| g.color() == hover_ink));
    assert_eq!(
        under.len(),
        back.len(),
        "release: the pressed label stays under it"
    );
    assert!(under.iter().all(|g| g.color() == pressed_ink));
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t2, 70));
    assert!(
        (mirror.get(row1).opacity - 0.5).abs() < 1e-3,
        "release: mid-ease"
    );

    // A hover-out during that ease, to a third ink, starts a fresh cross-fade
    // from the ink that shows most (the hover ink: row(1) is at 0.5): the idle
    // ink fades in over the hover label. The release's scale keeps running.
    let t3 = t2 + Duration::from_millis(80);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t3)],
        t3,
    );
    let (out_in, under) = split_row1(&delta, btn, btn_row1);
    assert!(!out_in.is_empty() && out_in.iter().all(|g| g.color() == idle_ink));
    assert!(!under.is_empty() && under.iter().all(|g| g.color() == hover_ink));
    assert_eq!(
        phases.active_animations(),
        2,
        "hover-out: the scale and the ink"
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t3 + Duration::from_millis(200),
    );
    assert_eq!(phases.active_animations(), 0);
    let settled = segment_glyphs_of(&delta, btn);
    assert!(
        !settled.is_empty()
            && settled
                .iter()
                .all(|g| g.row() == btn_orig && g.color() == idle_ink)
    );
    assert_eq!(
        phases.paint_stats().over_reserve,
        0,
        "a cross-fade drew past the reserve"
    );
    assert_eq!(
        phases.paint_stats().chunk_moves,
        0,
        "a cross-fade moved the chunk"
    );
}

/// F-579: a pointer that crosses a tinted key inside its hover ease turns
/// the cross-fade back. The hover label stays on `row(1)` over the idle one
/// and `row(1)`'s opacity heads back to 0.0 from where it was (C0), so the
/// label never jumps; a hover back in heads it to 1.0 again. Settled back at
/// 0.0, the label rests on `origin_row` in the idle ink and `row(1)` is
/// opaque again, as a fresh mount has it.
#[test]
fn a_hover_that_reverses_mid_ease_turns_the_cross_fade_back_without_a_jump() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &TINT_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_orig = origin_index(&phases, btn);
    let row1 = phases.nodes().node(btn).unwrap().rows().get(1).unwrap();
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let opacity = |mirror: &RowMirror| mirror.get(row1).opacity;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let (hover_in, under) = split_row1(&delta, btn, btn_row1);
    assert!(!hover_in.is_empty() && under.len() == hover_in.len());
    let (hover_ink, idle_ink) = (hover_in[0].color(), under[0].color());
    assert!(hover_ink != idle_ink);
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t0, 42));
    let v1 = opacity(&mirror);
    assert!(v1 > 0.2 && v1 < 0.4, "in: a third of the way, {v1}");

    // Out mid-ease: the same two labels, the track turned back from where it was.
    let f1 = into_motion(t0, 50);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, f1)],
        f1,
    );
    let v2 = opacity(&mirror);
    // C0: the frame shows the turned track's first step back, within a frame of `v1`.
    assert!((v2 - v1).abs() < 0.1, "out: no jump, {v1} -> {v2}");
    let (over, under) = split_row1(&delta, btn, btn_row1);
    assert!(
        !over.is_empty() && under.len() == over.len(),
        "out: both labels drawn"
    );
    assert!(
        over.iter().all(|g| g.color() == hover_ink),
        "out: the hover label stays over"
    );
    assert!(
        under.iter().all(|g| g.color() == idle_ink),
        "out: the idle label stays under"
    );
    assert_eq!(
        phases.active_animations(),
        1,
        "out: the one ink track, turned"
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        f1 + Duration::from_millis(20),
    );
    let v3 = opacity(&mirror);
    assert!(v3 < v2, "out: heading back to the idle ink, {v2} -> {v3}");

    // In again: the track heads to 1.0 again from where it was.
    let f4 = f1 + Duration::from_millis(30);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, f4)],
        f4,
    );
    let v4 = opacity(&mirror);
    assert!((v4 - v3).abs() < 0.15, "in again: no jump, {v3} -> {v4}");
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        f4 + Duration::from_millis(20),
    );
    assert!(opacity(&mirror) > v4, "in again: heading to the hover ink");

    // Out again, and let it settle back at 0.0: the idle label at rest.
    let f6 = f4 + Duration::from_millis(30);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, f6)],
        f6,
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        f6 + Duration::from_millis(300),
    );
    assert_eq!(phases.active_animations(), 0);
    let rest = segment_glyphs_of(&delta, btn);
    assert!(
        !rest.is_empty()
            && rest
                .iter()
                .all(|g| g.row() == btn_orig && g.color() == idle_ink),
        "settled: the idle label on origin_row"
    );
    assert!(
        (opacity(&mirror) - 1.0).abs() < 1e-6,
        "settled: row(1) opaque again"
    );
}

/// F-579 (review): a cross-fade draws the label twice, so a labelled control
/// reserves two glyph runs. A five-layer tinted key with a four-glyph label
/// and its focus ring (the reserve's fullest Paint) hovers, presses,
/// releases and leaves with no Paint past its reserve and no chunk move.
#[test]
fn a_long_tinted_label_cross_fades_within_its_reserve() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn) = mount_ink_screen(t0, &TINT5_FEEL, "Sell");
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &tab(t0),
        t0,
    );
    assert_eq!(phases.focused(), Some(btn));
    let t1 = t0 + ms(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, t1);
    let t2 = t1 + ms(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t2)],
        t2,
    );
    let (over, under) = split_row1(&delta, btn, btn_row1);
    assert_eq!(
        over.len(),
        4,
        "hover: the four-glyph label fades in on row(1)"
    );
    assert_eq!(under.len(), 4, "hover: and stays under it");
    for (off, input) in [
        (60, down(btn_c, t2 + ms(60))),
        (80, up(btn_c, t2 + ms(80))),
        (120, move_to(away, t2 + ms(120))),
    ] {
        let t = t2 + ms(off);
        send_and_sample(
            &mut phases,
            &mut pending,
            &mut delta,
            &mut mirror,
            &[input],
            t,
        );
    }
    sample_frame(&mut phases, &mut delta, &mut mirror, t2 + ms(500));
    assert_eq!(phases.active_animations(), 0);
    let stats = phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "a cross-fade drew past the reserve");
    assert_eq!(stats.chunk_moves, 0, "a cross-fade moved the key's chunk");
}

/// F-579 (review): a cross-fade turned back to 0.0 can settle while the
/// release scale still eases. That frame writes `row(1)` opaque and must
/// take the turned-away label off it in the same frame, so the key shows
/// its hover ink, never the idle ink at full opacity until the scale ends.
#[test]
fn a_fade_turned_back_under_a_running_release_scale_leaves_row1_in_its_settle_frame() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &TWO_INK_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let row1 = phases.nodes().node(btn).unwrap().rows().get(1).unwrap();
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0), down(btn_c, t0)],
        t0,
    );
    let pressed = segment_glyphs_of(&delta, btn);
    assert!(!pressed.is_empty());
    let hover_ink = pressed[0].color();
    let t1 = t0 + ms(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(btn_c, t1)],
        t1,
    );
    // Out: the idle ink starts to fade in over the hover label.
    let t2 = t1 + ms(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t2)],
        t2,
    );
    let (idle_in, _) = split_row1(&delta, btn, btn_row1);
    assert!(
        !idle_in.is_empty() && idle_in[0].color() != hover_ink,
        "out: the idle ink eases in"
    );
    // Back in: the cross-fade turns back to 0.0 and settles in ~140 ms, while
    // the release scale runs to t1 + 300 ms.
    let t3 = t2 + ms(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t3)],
        t3,
    );
    sample_frame(&mut phases, &mut delta, &mut mirror, t1 + ms(220));
    assert_eq!(
        phases.active_animations(),
        1,
        "the release scale still eases"
    );
    let settled = segment_glyphs_of(&delta, btn);
    assert!(!settled.is_empty(), "the settle frame repaints the label");
    assert!(
        settled
            .iter()
            .all(|g| g.row() != btn_row1 && g.color() == hover_ink),
        "the label leaves row(1), in the hover ink"
    );
    assert!(
        (mirror.get(row1).opacity - 1.0).abs() < 1e-6,
        "row(1) opaque again"
    );
}

/// F-579 (review): the label's ink has one owner, `Motion::Ink`. A hover
/// motion that names `Sweep::Ink`, with one ink at rest and on hover, arms
/// no ink fade: the label stays drawn, off `row(1)`, and no track starts.
#[test]
fn a_hover_sweep_ink_never_arms_an_ink_fade() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &HOVER_SWEEP_INK_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_c = center_of(&phases, btn);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let glyphs = segment_glyphs_of(&delta, btn);
    assert!(!glyphs.is_empty(), "hover: the label is drawn");
    assert!(
        glyphs.iter().all(|g| g.row() != btn_row1),
        "hover: off row(1)"
    );
    assert_eq!(phases.active_animations(), 0, "hover: no ink track");
}

/// F-579 (review): a rebind mid-ease (here the finish, with no event to the
/// key) leaves the live ink outside the cross-fade's pair. Paint then draws
/// the live ink alone, at once, never the stale pair until the ease ends.
#[test]
fn a_rebind_mid_ease_draws_the_live_ink_at_once() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, st, btn) = mount_ink_screen(t0, &TINT5_FEEL, "Sell");
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_c = center_of(&phases, btn);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    let (hover_in, _) = split_row1(&delta, btn, btn_row1);
    assert!(!hover_in.is_empty(), "hover: the ink eases");
    let t1 = t0 + ms(40);
    phases
        .lease()
        .update(st, |s, marks| s.checked.edit(marks, |c| *c = true));
    sample_frame(&mut phases, &mut delta, &mut mirror, t1);
    let rebound = segment_glyphs_of(&delta, btn);
    assert!(!rebound.is_empty(), "rebind: the key repaints");
    assert!(
        rebound.iter().all(|g| g.row() != btn_row1),
        "rebind: one label, off row(1)"
    );
    assert!(
        rebound.iter().all(|g| g.color() != hover_in[0].color()),
        "rebind: not the old pair's ink"
    );
    sample_frame(&mut phases, &mut delta, &mut mirror, t1 + ms(300));
    assert_eq!(phases.active_animations(), 0);
    // Moving the pointer off repaints the rebound key at rest, in its ink.
    let away = Point::new(220.0, 140.0);
    let t2 = t1 + ms(320);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t2)],
        t2,
    );
    let rest = segment_glyphs_of(&delta, btn);
    assert!(!rest.is_empty());
    assert!(
        rebound.iter().all(|g| g.color() == rest[0].color()),
        "rebind: the primary ink, as at rest"
    );
}

/// F-579 (review): a change to a third ink early in a cross-fade starts the
/// fresh one from the ink that shows most. Released with a pressed ink, the
/// key eases to its hover ink; leaving 30 ms in (row(1) under half way), the
/// label still shows mostly the pressed ink, so the idle ink fades in over a
/// pressed-ink label, not over the hover ink it never really showed.
#[test]
fn a_third_ink_early_in_a_cross_fade_starts_from_the_ink_that_shows_most() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &TINT_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let row1 = phases.nodes().node(btn).unwrap().rows().get(1).unwrap();
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0), down(btn_c, t0)],
        t0,
    );
    let pressed_ink = segment_glyphs_of(&delta, btn)[0].color();
    let t1 = t0 + ms(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(btn_c, t1)],
        t1,
    );
    let (hover_in, _) = split_row1(&delta, btn, btn_row1);
    assert!(!hover_in.is_empty() && hover_in[0].color() != pressed_ink);
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t1, 30));
    assert!(mirror.get(row1).opacity < 0.5, "release: under half way");
    let t2 = t1 + ms(40);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t2)],
        t2,
    );
    let (idle_in, under) = split_row1(&delta, btn, btn_row1);
    assert!(
        !idle_in.is_empty() && under.len() == idle_in.len(),
        "out: a fresh cross-fade"
    );
    assert!(
        idle_in
            .iter()
            .all(|g| g.color() != pressed_ink && g.color() != hover_in[0].color())
    );
    assert!(
        under.iter().all(|g| g.color() == pressed_ink),
        "out: from the pressed ink, which shows most"
    );
}

/// F-579 (second review): after a rebind mid-ease, the next eased ink
/// change starts from the ink the label shows (the live ink, drawn alone),
/// never from the stale pair. Hovered, the neutral key eases to its hover
/// ink; 40 ms in it is rebound to a primary key with a hover ink of its own;
/// the pointer leaves 20 ms later, inside the ease. With the idle ink shared
/// (the leave heads to the pair's `under` ink) and with a new idle ink (a
/// third ink), the label cross-fades from the rebound hover ink and the
/// stale hover ink never shows again.
#[test]
fn a_change_after_a_rebind_mid_ease_starts_from_the_live_ink() {
    for feel in [&REBIND_SAME_IDLE_FEEL, &REBIND_NEW_IDLE_FEEL] {
        let t0 = Instant::now();
        let (mut phases, mut mirror, st, btn) = mount_ink_screen(t0, feel, "Sell");
        let mut delta = FrameDelta::with_capacity(DELTA);
        let mut pending = Pending::new();
        let btn_row1 = row1_index(&phases, btn);
        let btn_c = center_of(&phases, btn);
        let away = Point::new(220.0, 140.0);
        let ms = Duration::from_millis;

        send_and_sample(
            &mut phases,
            &mut pending,
            &mut delta,
            &mut mirror,
            &[move_to(btn_c, t0)],
            t0,
        );
        let (hover_in, _) = split_row1(&delta, btn, btn_row1);
        assert!(!hover_in.is_empty(), "hover: the ink eases");
        let stale = hover_in[0].color();
        let t1 = t0 + ms(40);
        phases
            .lease()
            .update(st, |s, marks| s.checked.edit(marks, |c| *c = true));
        sample_frame(&mut phases, &mut delta, &mut mirror, t1);
        let rebound = segment_glyphs_of(&delta, btn);
        assert!(!rebound.is_empty(), "rebind: the key repaints");
        assert!(rebound.iter().all(|g| g.row() != btn_row1));
        let live = rebound[0].color();
        assert_ne!(live, stale, "rebind: a hover ink of its own");
        let t2 = t1 + ms(20);
        send_and_sample(
            &mut phases,
            &mut pending,
            &mut delta,
            &mut mirror,
            &[move_to(away, t2)],
            t2,
        );
        let (idle_in, under) = split_row1(&delta, btn, btn_row1);
        assert!(
            !idle_in.is_empty() && under.len() == idle_in.len(),
            "out: a cross-fade of two labels"
        );
        assert!(
            under.iter().all(|g| g.color() == live),
            "out: from the rebound hover ink the label showed"
        );
        assert!(
            idle_in
                .iter()
                .all(|g| g.color() != live && g.color() != stale),
            "out: to the primary idle ink"
        );
        sample_frame(&mut phases, &mut delta, &mut mirror, t2 + ms(300));
        assert_eq!(phases.active_animations(), 0);
        let rest = segment_glyphs_of(&delta, btn);
        assert!(!rest.is_empty(), "settle: the key repaints at rest");
        assert!(
            rest.iter()
                .all(|g| g.row() != btn_row1 && g.color() == idle_in[0].color()),
            "out: the ink that faded in is the primary idle ink"
        );
    }
}

/// F-579 (second review): a third ink that lands before a frame has sampled
/// the running cross-fade starts from the ink the label still shows, its
/// `under` ink. A pressed key is let go and the pointer leaves in the same
/// frame (a quick flick off): the release would ease from the pressed ink to
/// the hover ink, which never showed, so the leave cross-fades from the
/// pressed ink to the idle ink.
#[test]
fn a_third_ink_before_the_cross_fades_first_frame_starts_from_its_under_ink() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &TINT_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0), down(btn_c, t0)],
        t0,
    );
    let pressed_ink = segment_glyphs_of(&delta, btn)[0].color();
    let t1 = t0 + ms(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(btn_c, t1), move_to(away, t1)],
        t1,
    );
    let (idle_in, under) = split_row1(&delta, btn, btn_row1);
    assert!(
        !idle_in.is_empty() && under.len() == idle_in.len(),
        "flick off: a cross-fade of two labels"
    );
    assert!(
        under.iter().all(|g| g.color() == pressed_ink),
        "flick off: from the pressed ink the label showed"
    );
    assert!(idle_in.iter().all(|g| g.color() != pressed_ink));
    sample_frame(&mut phases, &mut delta, &mut mirror, t1 + ms(300));
    assert_eq!(phases.active_animations(), 0);
    let rest = segment_glyphs_of(&delta, btn);
    assert!(!rest.is_empty(), "settle: the key repaints at rest");
    assert!(
        rest.iter()
            .all(|g| g.row() != btn_row1 && g.color() == idle_in[0].color()),
        "flick off: the ink that faded in is the idle ink"
    );
}

/// F-579 (final check): an eased change to a `Clear` ink (no label) flips:
/// the label goes in the change's own frame, never lingering at full
/// opacity for the ease and then dropping. The change back from `Clear`
/// flips too.
#[test]
fn an_ink_change_to_or_from_clear_flips() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, _tog) = mount_fade_screen_in(t0, &HOVER_CLEAR_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let btn_row1 = row1_index(&phases, btn);
    let btn_c = center_of(&phases, btn);
    let away = Point::new(220.0, 140.0);
    let ms = Duration::from_millis;

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    assert!(
        segment_glyphs_of(&delta, btn).is_empty(),
        "hover: no label at once"
    );
    assert_eq!(phases.active_animations(), 0, "hover: no ink track");
    let t1 = t0 + ms(40);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t1)],
        t1,
    );
    let back = segment_glyphs_of(&delta, btn);
    assert!(!back.is_empty(), "out: the label at once");
    assert!(back.iter().all(|g| g.row() != btn_row1), "out: off row(1)");
    assert_eq!(phases.active_animations(), 0, "out: no ink track");
}

fn enter_down(t: Instant) -> Input {
    Input::Key {
        key: Key::Named(NamedKey::Enter),
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(t),
    }
}

/// F-579: a select flips the ink in its own frame and drops an ink ease
/// still running. Enter selects a focused toggle with no press, while the
/// hover's ease is mid-way: the label leaves `row(1)` at once, in the
/// selected ink, and `row(1)` is opaque again.
#[test]
fn a_select_during_a_hover_ink_ease_flips_and_drops_the_ease() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, _btn, tog) = mount_fade_screen_in(t0, &TINT_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let tog_row1 = row1_index(&phases, tog);
    let row1 = phases.nodes().node(tog).unwrap().rows().get(1).unwrap();
    let tog_c = center_of(&phases, tog);

    // Focus the toggle by keyboard and let the ring's fade settle.
    let ta = t0;
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[tab(ta)[0], tab(ta)[1], tab(ta)[0], tab(ta)[1]],
        ta,
    );
    assert_eq!(phases.focused(), Some(tog));
    let tb = ta + Duration::from_millis(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, tb);
    assert_eq!(phases.active_animations(), 0);

    // Hover starts the toggle's ink ease.
    let t1 = tb + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t1)],
        t1,
    );
    let (hover_in, _) = split_row1(&delta, tog, tog_row1);
    assert!(!hover_in.is_empty(), "hover: the ink eases");
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t1, 50));
    assert!(mirror.get(row1).opacity < 0.9, "mid-ease");

    // Enter selects it: the ink flips and the ease is dropped.
    let t2 = t1 + Duration::from_millis(60);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[enter_down(t2)],
        t2,
    );
    let selected = segment_glyphs_of(&delta, tog);
    assert!(
        !selected.is_empty() && selected.iter().all(|g| g.row() != tog_row1),
        "select: the label leaves row(1)"
    );
    assert!(
        selected.iter().all(|g| g.color() != hover_in[0].color()),
        "select: the selected ink"
    );
    assert!(
        (mirror.get(row1).opacity - 1.0).abs() < 1e-6,
        "select: row(1) is opaque again"
    );
    assert_eq!(phases.active_animations(), 0, "select: the ease is gone");
}

/// R1 (blocking): once a fade settles, `fade_mask` / `ring_fade` / `ink_fade`
/// are cleared so a subsequent unrelated focus-in fade puts ONLY the focus
/// ring on `row(1)` — never blinking the label or a previously-faded layer!
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one scenario: a settled ink ease, a select, a hover fade, then focus"
)]
fn settled_fade_clears_routing_flags_so_later_focus_never_blinks_label_or_layer() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, btn, tog) = mount_fade_screen_in(t0, &PRESS_INK_FEEL);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();

    let (btn_row1, tog_row1) = (row1_index(&phases, btn), row1_index(&phases, tog));
    let (btn_orig, tog_orig) = (origin_index(&phases, btn), origin_index(&phases, tog));
    let (btn_c, tog_c) = (center_of(&phases, btn), center_of(&phases, tog));
    let away = Point::new(220.0, 140.0);

    // Part A — Labelled Button with a pressed ink: the release eases the ink on
    // row(1) as a cross-fade (the label it leaves stays under it, off row(1), in
    // the pressed ink) -> settle -> returns to origin_row; then the pointer leaves.
    let ta = t0;
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, ta), down(btn_c, ta)],
        ta,
    );
    let tb = ta + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(btn_c, tb)],
        tb,
    );
    let (fading_in, left) = split_row1(&delta, btn, btn_row1);
    assert!(!fading_in.is_empty(), "the new ink fades in on row(1)");
    assert_eq!(
        left.len(),
        fading_in.len(),
        "the label it leaves stays under it"
    );
    assert!(
        left.iter().all(|g| g.color() != fading_in[0].color()),
        "in the ink it leaves"
    );
    let tc = tb + Duration::from_millis(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, tc);
    assert_eq!(phases.active_animations(), 0);
    let btn_ink_settled = segment_glyphs_of(&delta, btn);
    assert!(!btn_ink_settled.is_empty() && btn_ink_settled.iter().all(|g| g.row() == btn_orig));
    let td = tc + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, td)],
        td,
    );
    let te = td + Duration::from_millis(260);
    sample_frame(&mut phases, &mut delta, &mut mirror, te);
    assert_eq!(phases.active_animations(), 0);

    // Part A2 — Labelled Toggle: a click selects it, and a select flips the ink
    // in place (F-579): the label never rides row(1); it settles on origin_row.
    // It runs last so its click leaves focus on the toggle for the Tabs below.
    let t1 = te + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t1), down(tog_c, t1)],
        t1,
    );
    let t1b = t1 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(tog_c, t1b)],
        t1b,
    );
    let tog_glyphs_click = segment_glyphs_of(&delta, tog);
    assert!(!tog_glyphs_click.is_empty() && tog_glyphs_click.iter().all(|g| g.row() != tog_row1));
    let t2 = t1b + Duration::from_millis(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, t2);
    assert_eq!(phases.active_animations(), 0);
    let tog_settled = segment_glyphs_of(&delta, tog);
    assert!(!tog_settled.is_empty() && tog_settled.iter().all(|g| g.row() == tog_orig));

    // Part B — Button: hover fade -> settle -> hover out -> settle -> returns to origin_row.
    let t3 = t2 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(btn_c, t3)],
        t3,
    );
    assert!(
        segment_quads_of(&delta, btn)
            .iter()
            .any(|q| q.row() == btn_row1)
    );
    let t4 = t3 + Duration::from_millis(250);
    sample_frame(&mut phases, &mut delta, &mut mirror, t4);
    assert_eq!(phases.active_animations(), 0);
    let btn_settled = segment_quads_of(&delta, btn);
    assert!(!btn_settled.is_empty() && btn_settled.iter().all(|q| q.row() == btn_orig));
    let t4b = t4 + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t4b)],
        t4b,
    );
    let t5 = t4 + Duration::from_millis(260);
    sample_frame(&mut phases, &mut delta, &mut mirror, t5);
    assert_eq!(phases.active_animations(), 0);

    // Tab to Button then Toggle: ONLY the 1 focus ring quad rides row(1); label stays off row(1).
    let t6 = t5 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &tab(t6),
        t6,
    );
    assert_eq!(phases.focused(), Some(btn));
    assert_eq!(
        segment_quads_of(&delta, btn)
            .iter()
            .filter(|q| q.row() == btn_row1)
            .count(),
        1
    );
    let t7 = t6 + Duration::from_millis(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, t7);
    let t8 = t7 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &tab(t8),
        t8,
    );
    assert_eq!(phases.focused(), Some(tog));
    assert_eq!(
        segment_quads_of(&delta, tog)
            .iter()
            .filter(|q| q.row() == tog_row1)
            .count(),
        1
    );
    let tog_glyphs_focus = segment_glyphs_of(&delta, tog);
    assert!(!tog_glyphs_focus.is_empty() && tog_glyphs_focus.iter().all(|g| g.row() != tog_row1));
}

/// R3: `press.dy` stays strictly in `Paint` (label/pip), while `row(0)` eases
/// scale only — so clicking a `Toggle` into `State::Selected` shifts its pip
/// by exactly `1 * press.dy` (never `2 * press.dy`), and a `scale == 1.0, dy != 0`
/// feel (CNC Trough style) starts zero affine release tracks.
#[test]
fn toggle_select_shifts_pip_by_one_dy_only_and_scale_one_feel_skips_press_track() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, _st, _btn, tog) = mount_fade_screen(t0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();

    // Measure resting pip y from full replay before click.
    delta.reset();
    phases.frame_sampled(true, t0, &mut delta);
    let rest_quads = segment_quads_of(&delta, tog);
    let rest_pip_y = rest_quads.last().expect("toggle pip quad").rect[1];

    // Press and release Toggle -> becomes State::Selected (`press.dy = 2.0`, `press.scale = 0.92`).
    let tog_c = center_of(&phases, tog);
    let tog_row0 = phases.nodes().node(tog).unwrap().rows().get(0).unwrap();
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t0), down(tog_c, t0)],
        t0,
    );
    let t_up = t0 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(tog_c, t_up)],
        t_up,
    );

    let sel_quads = segment_quads_of(&delta, tog);
    let sel_pip_y = sel_quads.last().expect("selected pip quad").rect[1];
    assert!(
        ((sel_pip_y - rest_pip_y) - SENTINEL_PRESS.dy).abs() < 1e-4,
        "Paint shifts selected pip by exactly 1 * press.dy: rest={rest_pip_y} sel={sel_pip_y}"
    );
    let aff = mirror.get(tog_row0).affine;
    let s = aff[0][0];
    let half_h = 0.5 * phases.rect(tog).unwrap()[3];
    assert!(
        (aff[2][1] - half_h * (1.0 - s)).abs() < 1e-4,
        "R3: row(0) ty must contain ONLY scale-centering {}, not extra press.dy (got {})",
        half_h * (1.0 - s),
        aff[2][1]
    );

    // Scale == 1.0, dy == 0.5 feel (CNC Trough style): zero CH_PRESS tracks on release!
    static DY_ONLY_KEY: Recipe = Recipe {
        press: Press {
            scale: 1.0,
            dy: 0.5,
        },
        motion: [
            Transition::INSTANT,
            Transition {
                ms: 110,
                curve: Curve::Ease,
                sweep: Sweep::Scale,
            },
            Transition::INSTANT,
            Transition::INSTANT,
            Transition::INSTANT,
        ],
        ..*probe::FEEL.recipe(Part::Key, Finish::Neutral)
    };
    static DY_ONLY_FEEL: Feel = probe::FEEL.derive("dy-only").part(Part::Key, &DY_ONLY_KEY);

    let (mut p2, mut m2, b2) = mount_single(&DY_ONLY_FEEL, t0);
    let c2 = center_of(&p2, b2);
    let mut pend2 = Pending::new();
    send_and_sample(
        &mut p2,
        &mut pend2,
        &mut delta,
        &mut m2,
        &[move_to(c2, t0), down(c2, t0), up(c2, t0)],
        t0,
    );
    assert_eq!(
        p2.active_animations(),
        0,
        "R3: scale == 1.0 feel must not register a no-op CH_PRESS track"
    );
}

/// P1: resting buttons and toggles record ungrouped onto `origin_row`;
/// pressing a latched (`Selected`) toggle whose visual state does not change
/// still dirties `Paint` to switch onto `row(0)` before `Props` applies scale;
/// and repaints after settle return cleanly to `origin_row`.
#[test]
fn resting_controls_record_on_origin_row_and_selected_toggle_groups_on_press() {
    let t0 = Instant::now();
    let (mut phases, mut mirror, st, btn, tog) = mount_fade_screen(t0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();

    let btn_origin = phases
        .nodes()
        .node(btn)
        .unwrap()
        .origin_row()
        .unwrap()
        .index();
    let tog_origin = phases
        .nodes()
        .node(tog)
        .unwrap()
        .origin_row()
        .unwrap()
        .index();
    let tog_row0 = phases.nodes().node(tog).unwrap().rows().get(0).unwrap();

    // 1. Resting controls record straight onto origin_row (0 cx.group overhead).
    delta.reset();
    phases.frame_sampled(true, t0, &mut delta);
    let btn_quads = segment_quads_of(&delta, btn);
    let tog_quads = segment_quads_of(&delta, tog);
    assert!(!btn_quads.is_empty() && btn_quads.iter().all(|q| q.row() == btn_origin));
    assert!(!tog_quads.is_empty() && tog_quads.iter().all(|q| q.row() == tog_origin));

    // 2. Latch Toggle programmatically (checked = true) and settle on origin_row.
    {
        let mut lease = phases.lease();
        lease.update(st, |s, marks| s.checked.set(marks, true));
    }
    let t1 = t0 + Duration::from_millis(16);
    sample_frame(&mut phases, &mut delta, &mut mirror, t1);
    let latched_quads = segment_quads_of(&delta, tog);
    assert!(
        latched_quads.iter().all(|q| q.row() == tog_origin),
        "resting selected toggle still records ungrouped on origin_row"
    );

    // 3. Press the already-Selected toggle: visual state stays State::Selected
    // (`out.changed == false`), yet P1 dirties Paint so records move onto row(0)!
    let tog_c = center_of(&phases, tog);
    let t2 = t1 + Duration::from_millis(16);
    let v_press = send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(tog_c, t2), down(tog_c, t2)],
        t2,
    );
    assert_eq!(
        v_press.lane(PAINT),
        1,
        "P1: pressing a selected toggle must repaint to enter row(0) grouping"
    );
    let pressed_quads = segment_quads_of(&delta, tog);
    assert!(
        pressed_quads.iter().all(|q| q.row() == tog_row0.index()),
        "pressed selected toggle groups onto row(0)"
    );
    assert!((mirror.get(tog_row0).affine[0][0] - 0.92).abs() < 1e-5);

    // 4. Drag off and settle -> returns cleanly to ungrouped origin_row (`incremental == fresh`).
    let away = Point::new(220.0, 140.0);
    let t3 = t2 + Duration::from_millis(16);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(away, t3), up(away, t3)],
        t3,
    );
    let t4 = t3 + Duration::from_millis(200);
    sample_frame(&mut phases, &mut delta, &mut mirror, t4);
    let settled_quads = segment_quads_of(&delta, tog);
    assert!(
        !settled_quads.is_empty() && settled_quads.iter().all(|q| q.row() == tog_origin),
        "P1: settled selected toggle after drag-out returns to ungrouped origin_row"
    );
    assert!(phases.recheck_paint().is_empty());
}

/// R6: switching the window feel while a key is held down keeps zero `Props`
/// `Scope` edges (so warm presses never allocate), retains the `PressIn`
/// scale across the hold, and eases C0-continuously back to `1.0` on release
/// with no scale step to the new feel's depth (nor a spurious jump when
/// switching from a `scale == 1.0` feel to a scaling feel mid-hold).
#[test]
fn held_key_releases_c0_continuously_across_feel_switch() {
    static DEEP_PRESS_KEY: Recipe = Recipe {
        press: Press {
            scale: 0.85,
            dy: 2.0,
        },
        ..LINEAR_240_KEY
    };
    static DEEP_PRESS_FEEL: Feel = probe::FEEL
        .derive("deep-press")
        .part(Part::Key, &DEEP_PRESS_KEY);

    static FLAT_PRESS_KEY: Recipe = Recipe {
        press: Press {
            scale: 1.0,
            dy: 0.5,
        },
        ..LINEAR_240_KEY
    };
    static FLAT_PRESS_FEEL: Feel = probe::FEEL
        .derive("flat-press")
        .part(Part::Key, &FLAT_PRESS_KEY);

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let (themes, deep_id, flat_id) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let deep_id = themes.add_feel(&mut lease, &DEEP_PRESS_FEEL);
        let flat_id = themes.add_feel(&mut lease, &FLAT_PRESS_FEEL);
        (themes, deep_id, flat_id)
    };
    let mut phases = unrooted.root(themes.root(SingleButton));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();

    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let row0 = phases.nodes().node(btn).unwrap().rows().get(0).unwrap();
    let c = center_of(&phases, btn);

    // 1. Hold key down under LINEAR_240_FEEL (`scale = 0.92`).
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c, t0), down(c, t0)],
        t0,
    );
    assert!((mirror.get(row0).affine[0][0] - 0.92).abs() < 1e-5);

    // Switch to DEEP_PRESS_FEEL (`scale = 0.85`) while held -> 0 Props edges, row0 stays 0.92.
    assert!(themes.set_feel(&mut phases.lease(), deep_id));
    let t1 = t0 + Duration::from_millis(16);
    let v_switch = sample_frame(&mut phases, &mut delta, &mut mirror, t1);
    assert_eq!(v_switch.lane(PROPS), 0);
    assert!((mirror.get(row0).affine[0][0] - 0.92).abs() < 1e-5);

    // Release -> starts C0-continuously at 0.92 (no jump to 0.85!) and eases linearly to 1.0.
    let t_rel = t1 + Duration::from_millis(10);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(c, t_rel)],
        t_rel,
    );
    let first = 0.92 + 0.08 * LEAD.as_secs_f32() / 0.24;
    assert!(
        (mirror.get(row0).affine[0][0] - first).abs() < 1e-5,
        "R6: release must start from 0.92, not step to the new feel's 0.85 (got {})",
        mirror.get(row0).affine[0][0]
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        into_motion(t_rel, 120),
    );
    assert!((mirror.get(row0).affine[0][0] - 0.96).abs() < 1e-4);
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        into_motion(t_rel, 240),
    );
    assert_eq!(phases.active_animations(), 0);
    assert!((mirror.get(row0).affine[0][0] - 1.0).abs() < 1e-5);

    // 2. Press under FLAT_PRESS_FEEL (`scale = 1.0`), switch to DEEP_PRESS_FEEL
    //    mid-hold, then release -> no spurious jump to 0.85 and 0 tracks!
    assert!(themes.set_feel(&mut phases.lease(), flat_id));
    let t2 = t_rel + Duration::from_millis(260);
    sample_frame(&mut phases, &mut delta, &mut mirror, t2);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[down(c, t2)],
        t2,
    );
    assert!(themes.set_feel(&mut phases.lease(), deep_id));
    let t3 = t2 + Duration::from_millis(16);
    sample_frame(&mut phases, &mut delta, &mut mirror, t3);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(c, t3 + Duration::from_millis(10))],
        t3 + Duration::from_millis(10),
    );
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(mirror.get(row0).affine[0][0], 1.0);
}

/// WFX2 review B1 and S4: a switch to the still twin of the feel mid-release
/// (same recipes, same idle ambient table, so no cell changes) rests the
/// ease on its next frame, as `Still` asks (design §4.3): the switch runs one
/// `Props` pass in which the button reads the feel's stillness again.
#[test]
fn a_switch_to_the_still_twin_mid_release_rests_the_ease_on_its_next_frame() {
    static LINEAR_240_STILL: Feel = LINEAR_240_FEEL.derive("linear-240-still").still();
    const _: () = assert!(LINEAR_240_STILL.fits() && LINEAR_240_STILL.idles());

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let (themes, still_id) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let still_id = themes.add_feel(&mut lease, &LINEAR_240_STILL);
        (themes, still_id)
    };
    let mut phases = unrooted.root(themes.root(SingleButton));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();
    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let row0 = phases.nodes().node(btn).unwrap().rows().get(0).unwrap();
    let c = center_of(&phases, btn);

    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c, t0), down(c, t0)],
        t0,
    );
    let t_rel = t0 + Duration::from_millis(20);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[up(c, t_rel)],
        t_rel,
    );
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t_rel, 60));
    assert!(
        (mirror.get(row0).affine[0][0] - 0.94).abs() < 1e-4,
        "mid-release under the moving feel"
    );

    assert!(themes.set_feel(&mut phases.lease(), still_id));
    let v = sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        into_motion(t_rel, 120),
    );
    assert!(v.lane(PROPS) >= 1, "the still switch runs Props");
    assert_eq!(
        mirror.get(row0).affine,
        [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]],
        "the still twin rests the ease at once"
    );
}

/// R8: unmounting a control mid-transition immediately drops its S-anim tracks
/// and clears frame demand (`active_animations() == 0`, `!wants_frame()`).
#[test]
fn unmount_mid_transition_clears_animations_and_frame_demand() {
    kui_core::state! {
        struct ShowState {
            show: Local<bool>,
        }
    }

    #[derive(PartialEq)]
    struct DynamicScreen(StateId<ShowState>);

    impl Component for DynamicScreen {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            if *ui.read(&ui.state(self.0).show) {
                ui.build()
                    .sized(SizedBox::fixed(Size::new(100.0, 40.0)))
                    .show(|ui| {
                        ui.add(Button::new(()));
                    });
            }
        }
    }

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| ShowState {
            show: cx.local(true),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(DynamicScreen(st)));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();

    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let c = center_of(&phases, btn);

    // Start 240 ms release ease, advance 60 ms mid-flight.
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c, t0), down(c, t0), up(c, t0)],
        t0,
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(60),
    );
    assert_eq!(phases.active_animations(), 1);
    assert!(phases.wants_frame());

    // Unmount the animating button mid-flight!
    {
        let mut lease = phases.lease();
        lease.update(st, |s, marks| s.show.set(marks, false));
    }
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(80),
    );
    assert!(nodes_of::<ButtonBody<()>>(&phases).is_empty());
    assert_eq!(
        phases.active_animations(),
        0,
        "R8: unmounting mid-transition must drop all tracks"
    );
    assert!(
        !phases.wants_frame(),
        "R8: window must go idle immediately after unmounting animating control"
    );
}

/// R8: switching scheme and feel mid-transition preserves smooth completion,
/// and multiple controls animating concurrently settle independently.
#[test]
fn mid_transition_theme_switch_and_concurrent_controls_settle_cleanly() {
    #[derive(PartialEq)]
    struct ThreeButtons;

    impl Component for ThreeButtons {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(80.0, 36.0));
            ui.build().row().gap(8.0).show(|ui| {
                ui.build().sized(fixed).key(0).show(|ui| {
                    ui.add(Button::new(()));
                });
                ui.build().sized(fixed).key(1).show(|ui| {
                    ui.add(Button::new(()));
                });
                ui.build().sized(fixed).key(2).show(|ui| {
                    ui.add(Button::new(()));
                });
            });
        }
    }

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(640, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let (themes, alt_feel, alt_scheme) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let alt_feel = themes.add_feel(&mut lease, &FAST_180_FEEL);
        let alt_scheme = themes.add_scheme(
            &mut lease,
            probe::SCHEME
                .derive("alt")
                .with(Token::Bg, Srgb::hex(0x18_1c_24)),
        );
        (themes, alt_feel, alt_scheme)
    };
    let mut phases = unrooted.root(themes.root(ThreeButtons));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();

    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btns = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(btns.len(), 3);
    let r0s: Vec<_> = btns
        .iter()
        .map(|&id| phases.nodes().node(id).unwrap().rows().get(0).unwrap())
        .collect();
    let cs: Vec<_> = btns.iter().map(|&b| center_of(&phases, b)).collect();

    // Launch staggered 240 ms releases on all 3 buttons at t0, t0+40ms, t0+80ms.
    for (i, &c) in cs.iter().enumerate() {
        let t = t0 + Duration::from_millis((i as u64) * 40);
        send_and_sample(
            &mut phases,
            &mut pending,
            &mut delta,
            &mut mirror,
            &[move_to(c, t), down(c, t), up(c, t)],
            t,
        );
    }
    assert_eq!(
        phases.active_animations(),
        3,
        "R8: all 3 controls animate concurrently"
    );

    // Switch both scheme and feel mid-flight at t0 + 120 ms!
    {
        let mut lease = phases.lease();
        assert!(themes.set_scheme(&mut lease, alt_scheme));
        assert!(themes.set_feel(&mut lease, alt_feel));
    }
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(120),
    );
    assert_eq!(phases.active_animations(), 3);
    for &r in &r0s {
        assert!(mirror.get(r).affine[0][0] < 0.99);
    }

    // Button 0 settles at t0+240ms while buttons 1 & 2 remain in flight.
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t0, 250));
    assert_eq!(phases.active_animations(), 2);
    assert_eq!(mirror.get(r0s[0]).affine[0][0], 1.0);
    // Button 1 started at t0+40ms -> 210/240 elapsed at t0+250ms -> scale = 0.99.
    assert!((mirror.get(r0s[1]).affine[0][0] - 0.99).abs() < 1e-4);
    assert!(mirror.get(r0s[2]).affine[0][0] < 0.98);

    // Button 1 settles by t0+290ms; button 2 settles by t0+330ms.
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t0, 290));
    assert_eq!(phases.active_animations(), 1);
    sample_frame(&mut phases, &mut delta, &mut mirror, into_motion(t0, 330));
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());
    for &r in &r0s {
        assert_eq!(mirror.get(r).affine, [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]]);
    }
}

/// N2: disabling a control mid-release and re-enabling it before the underlying
/// `CH_PRESS` track expires must never pop back to a stale half-pressed scale
/// on a subsequent hover/repaint.
#[test]
fn disable_and_reenable_mid_release_never_pops_stale_press_scale() {
    kui_core::state! {
        struct EnableState {
            enabled: Local<bool>,
        }
    }

    #[derive(PartialEq)]
    struct EnableScreen(StateId<EnableState>);

    impl Component for EnableScreen {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            let enabled = *ui.read(&ui.state(self.0).enabled);
            ui.build()
                .sized(SizedBox::fixed(Size::new(100.0, 40.0)))
                .show(|ui| {
                    ui.add(Button::new(()).enabled(enabled));
                });
        }
    }

    let t0 = Instant::now();
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 2.0);
    let theme = kui_widgets::Theme::new(probe::SCHEME, probe::PALETTE, &LINEAR_240_FEEL);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| EnableState {
            enabled: cx.local(true),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(EnableScreen(st)));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut mirror = RowMirror::default();
    let mut pending = Pending::new();

    phases.frame_sampled(true, t0, &mut delta);
    mirror.apply(&delta);
    let btn = nodes_of::<ButtonBody<()>>(&phases)[0];
    let row0 = phases.nodes().node(btn).unwrap().rows().get(0).unwrap();
    let orig = origin_index(&phases, btn);
    let c = center_of(&phases, btn);
    let away = Point::new(180.0, 100.0);
    let id_aff = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

    // Click and advance 40 ms into the 240 ms release ease.
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c, t0), down(c, t0), up(c, t0), move_to(away, t0)],
        t0,
    );
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(40),
    );
    assert!(mirror.get(row0).affine[0][0] < 0.99);

    // Disable at +50 ms -> snaps to identity and returns to origin_row.
    phases
        .lease()
        .update(st, |s, marks| s.enabled.set(marks, false));
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(50),
    );
    assert_eq!(mirror.get(row0).affine, id_aff);

    // Re-enable at +70 ms (still well before 240 ms!) and hover at +90 ms:
    // row(0) must stay identity and quads must stay ungrouped on origin_row!
    phases
        .lease()
        .update(st, |s, marks| s.enabled.set(marks, true));
    sample_frame(
        &mut phases,
        &mut delta,
        &mut mirror,
        t0 + Duration::from_millis(70),
    );
    assert_eq!(mirror.get(row0).affine, id_aff);

    let t_hov = t0 + Duration::from_millis(90);
    send_and_sample(
        &mut phases,
        &mut pending,
        &mut delta,
        &mut mirror,
        &[move_to(c, t_hov)],
        t_hov,
    );
    assert_eq!(
        mirror.get(row0).affine,
        id_aff,
        "N2: re-enabled button must never pop to stale mid-release press scale"
    );
    let quads = segment_quads_of(&delta, btn);
    assert!(
        !quads.is_empty() && quads.iter().all(|q| q.row() == orig),
        "N2: re-enabled hovered button stays ungrouped on origin_row"
    );
}

fn assert_control_matches_fresh(
    label: &str,
    inc: &Phases,
    inc_mirror: &RowMirror,
    inc_id: NodeId,
    fresh: &Phases,
    fresh_mirror: &RowMirror,
    fresh_id: NodeId,
) {
    let inc_seg = inc.stored_segment(inc_id).expect("inc segment");
    let fresh_seg = fresh.stored_segment(fresh_id).expect("fresh segment");
    assert_eq!(
        inc_seg, fresh_seg,
        "N5: {label} stored segment bytes must match fresh"
    );
    for k in [0_usize, 1] {
        let ir = inc.nodes().node(inc_id).unwrap().rows().get(k).unwrap();
        let fr = fresh.nodes().node(fresh_id).unwrap().rows().get(k).unwrap();
        assert_eq!(
            inc_mirror.get(ir),
            fresh_mirror.get(fr),
            "N5: {label} row({k}) must match fresh"
        );
    }
}

/// N5: after real sampled press/release easing and sampled hover/ink fading
/// settle, the incremental controls' stored segment bytes and both chassis
/// rows (`row(0)` and `row(1)`) match a freshly mounted window byte-for-byte.
#[test]
fn sampled_release_and_fade_settle_match_freshly_mounted_control_bytes_and_rows() {
    let t0 = Instant::now();
    let (mut inc, mut inc_mirror, _st, inc_btn, inc_tog) = mount_fade_screen(t0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut pending = Pending::new();
    let (btn_c, tog_c, away) = (
        center_of(&inc, inc_btn),
        center_of(&inc, inc_tog),
        Point::new(220.0, 140.0),
    );
    let ms = Duration::from_millis;

    // 1. Sampled hover fade + press/release ease on Button -> settle.
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[move_to(btn_c, t0)],
        t0,
    );
    for off in [80, 220] {
        sample_frame(&mut inc, &mut delta, &mut inc_mirror, t0 + ms(off));
    }
    let (t1, t2) = (t0 + ms(240), t0 + ms(260));
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[down(btn_c, t1)],
        t1,
    );
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[up(btn_c, t2)],
        t2,
    );
    for off in [75, 180] {
        sample_frame(&mut inc, &mut delta, &mut inc_mirror, t2 + ms(off));
    }

    // 2. Sampled Toggle click (release scale ease + ink fade) -> settle -> hover away.
    let (t3, t4) = (t2 + ms(200), t2 + ms(220));
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[move_to(tog_c, t3), down(tog_c, t3)],
        t3,
    );
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[up(tog_c, t4)],
        t4,
    );
    for off in [70, 180] {
        sample_frame(&mut inc, &mut delta, &mut inc_mirror, t4 + ms(off));
    }
    let t5 = t4 + ms(200);
    send_and_sample(
        &mut inc,
        &mut pending,
        &mut delta,
        &mut inc_mirror,
        &[move_to(away, t5)],
        t5,
    );
    sample_frame(&mut inc, &mut delta, &mut inc_mirror, t5 + ms(250));
    assert_eq!(inc.active_animations(), 0);
    assert!(!inc.wants_frame());

    // 3. Fresh window in the exact same resting state (btn Idle, tog Selected).
    let (mut fresh, mut fresh_mirror, fresh_st, fresh_btn, fresh_tog) = mount_fade_screen(t0);
    fresh
        .lease()
        .update(fresh_st, |s, marks| s.checked.set(marks, true));
    sample_frame(&mut fresh, &mut delta, &mut fresh_mirror, t0 + ms(16));
    assert_eq!(fresh.active_animations(), 0);

    // 4. Compare stored segment bytes AND both chassis rows (row(0), row(1)).
    assert_control_matches_fresh(
        "button",
        &inc,
        &inc_mirror,
        inc_btn,
        &fresh,
        &fresh_mirror,
        fresh_btn,
    );
    assert_control_matches_fresh(
        "toggle",
        &inc,
        &inc_mirror,
        inc_tog,
        &fresh,
        &fresh_mirror,
        fresh_tog,
    );
}
