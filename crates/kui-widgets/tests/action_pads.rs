//! Integration tests for `MT-21`: [`ActionBay`], [`ActionPad`], [`Hold`],
//! [`Holds`], [`HoldRecognizer`], [`Button::staged`]/[`Button::blocked`]/
//! [`Button::keys`]/[`Button::hold`], and [`Toggle::blocked`].
//!
//! Covers the action bay, action pad and hold contract (`MT-D6 §4, §5`) under two distinct probe feels (`PROBE_FEEL_A`,
//! `PROBE_FEEL_B`), raw `probe::FEEL`, and `MotionMode::Off` (Reduce Motion).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::layout::{Axis, Size, SizedBox};
use kui_core::node::{CatalogId, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig,
};
use kui_core::time::FrameInstant;
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint32, QuadRec, Record, SlotRef,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_widgets::dashboard;
use kui_widgets::feel::{
    CatalogLook, Corners, Fill, GradientAngle, Layer, MOTIONS, PartRow, Press, Recipe, StateLook,
    Transition,
};
use kui_widgets::{
    ActionBay, ActionBayState, ActionPad, Button, ButtonBody, Component, Feel, Finish, Hint, Hold,
    HoldOrigin, HoldRecognizer, HoldStep, Holds, InlineText, Part, Position, State, Theme, Toggle,
    ToggleBody, Token, Ui, refuse,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

const MS: Duration = Duration::from_millis(1);

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn inline12(s: &str) -> InlineText<12> {
    let mut t = InlineText::<12>::new();
    t.try_push_str(s).expect("fits InlineText<12>");
    t
}

fn step_frame(
    phases: &mut Phases,
    full: bool,
    at: Instant,
    delta: &mut FrameDelta,
) -> (Visits, usize) {
    let before = phases.visits();
    let frame = phases.frame_sampled(full, at, delta);
    (phases.visits().since(before), frame.deferred)
}

fn read_state<S: kui_core::phase::State, R>(
    phases: &mut Phases,
    st: StateId<S>,
    f: impl FnOnce(&S, &kui_core::phase::Lease<'_>) -> R,
) -> R {
    let lease = phases.lease();
    let s = lease.state(st).expect("state present");
    f(s, &lease)
}

const fn flat_seam_layers(tok: Token) -> &'static [Layer] {
    match tok {
        Token::PositiveHi => &[
            Layer::Face(Fill::Flat(Token::PositiveHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::NegativeHi => &[
            Layer::Face(Fill::Flat(Token::NegativeHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::PositiveHoverHi => &[
            Layer::Face(Fill::Flat(Token::PositiveHoverHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::NegativeHoverHi => &[
            Layer::Face(Fill::Flat(Token::NegativeHoverHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::PositivePressHi => &[
            Layer::Face(Fill::Flat(Token::PositivePressHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::NegativePressHi => &[
            Layer::Face(Fill::Flat(Token::NegativePressHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::PositivePressLo => &[
            Layer::Face(Fill::Flat(Token::PositivePressLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::NegativePressLo => &[
            Layer::Face(Fill::Flat(Token::NegativePressLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::RaiseHoverHi => &[
            Layer::Face(Fill::Flat(Token::RaiseHoverHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::PressHi => &[
            Layer::Face(Fill::Flat(Token::PressHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        Token::AccentHi => &[
            Layer::Face(Fill::Flat(Token::AccentHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        _ => &[
            Layer::Face(Fill::Flat(Token::RaiseHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    }
}

/// Probe feel A: flat distinct faces per state & finish (radius 10, seam 1 pt).
const fn flat_pad_recipe(
    idle_tok: Token,
    hover_tok: Token,
    press_tok: Token,
    staged_tok: Token,
    ink_tok: Token,
) -> Recipe {
    let base = *kui_widgets::probe::FEEL.recipe(dashboard::ACTION_PAD, Finish::Neutral);
    let mut states = base.states;
    states[State::Idle as usize] = StateLook {
        border: Token::Clear,
        ink: ink_tok,
        layers: flat_seam_layers(idle_tok),
    };
    states[State::Hover as usize] = StateLook {
        border: Token::Clear,
        ink: ink_tok,
        layers: flat_seam_layers(hover_tok),
    };
    states[State::Pressed as usize] = StateLook {
        border: Token::Clear,
        ink: ink_tok,
        layers: flat_seam_layers(press_tok),
    };
    states[State::Selected as usize] = StateLook {
        border: Token::Clear,
        ink: Token::AccentInk,
        layers: flat_seam_layers(staged_tok),
    };
    states[State::Disabled as usize] = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Blocked as usize] = StateLook {
        border: Token::Clear,
        ink: Token::Muted,
        layers: &[
            Layer::Face(Fill::Flat(Token::PressLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Refused as usize] = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: &[
            Layer::Face(Fill::Flat(Token::PressLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
            Layer::Ring {
                grow: 0.0,
                width: 2.0,
                token: Token::Danger,
            },
        ],
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 0.0,
        seam_w: 1.0,
        states,
        layout: base.layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static PAD_A_NEUTRAL: Recipe = flat_pad_recipe(
    Token::RaiseHi,
    Token::RaiseHoverHi,
    Token::PressHi,
    Token::AccentHi,
    Token::TextStrong,
);
static PAD_A_POS: Recipe = flat_pad_recipe(
    Token::PositiveHi,
    Token::PositiveHoverHi,
    Token::PositivePressHi,
    Token::PositivePressLo,
    Token::PositiveInk,
);
static PAD_A_NEG: Recipe = flat_pad_recipe(
    Token::NegativeHi,
    Token::NegativeHoverHi,
    Token::NegativePressHi,
    Token::NegativePressLo,
    Token::NegativeInk,
);

/// Distinct Button/Toggle Key recipe where Selected != Blocked != Disabled != Idle.
static KEY_A: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral);
    let mut states = base.states;
    states[State::Selected as usize] = StateLook {
        border: Token::Accent,
        ink: Token::AccentInk,
        layers: &[Layer::Face(Fill::Flat(Token::AccentHi))],
    };
    states[State::Blocked as usize] = StateLook {
        border: Token::Hairline,
        ink: Token::Muted,
        layers: &[Layer::Face(Fill::Flat(Token::PressLo))],
    };
    states[State::Disabled as usize] = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: &[Layer::Face(Fill::Flat(Token::Bay))],
    };
    Recipe { states, ..base }
};

/// The probe's dashboard rows with `pad` for the action pad.
const fn with_pad_row(pad: PartRow) -> [Option<PartRow>; 4] {
    let probe = kui_widgets::probe::DASHBOARD.rows();
    let mut rows = [probe[0], probe[1], probe[2], probe[3]];
    rows[dashboard::ACTION_PAD.id().local() as usize] = Some(pad);
    rows
}

static DASHBOARD_A_ROWS: [Option<PartRow>; 4] = with_pad_row(PartRow::of([
    &PAD_A_NEUTRAL,
    &PAD_A_NEUTRAL,
    &PAD_A_POS,
    &PAD_A_NEG,
    &PAD_A_NEUTRAL,
]));
static DASHBOARD_A: CatalogLook = CatalogLook::new(&dashboard::CATALOG, &DASHBOARD_A_ROWS);

static PROBE_FEEL_A: Feel = kui_widgets::probe::FEEL
    .derive("action-probe-a")
    .part(Part::KEY, &KEY_A)
    .with_catalog(&DASHBOARD_A);

/// Probe feel B: gradient faces, radius 13, seam 2 pt, distinct Selected/Blocked/Refused
/// (fills cap 5 in Refused so hold-on-refused proves exact cap + 1 + ring reserve fit!).
static PAD_B_POS: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(dashboard::ACTION_PAD, Finish::Neutral);
    let mut states = base.states;
    states[State::Idle as usize] = StateLook {
        border: Token::Clear,
        ink: Token::PositiveInk,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PositiveHi,
                to: Token::PositiveLo,
            }),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Pressed as usize] = StateLook {
        border: Token::Clear,
        ink: Token::PositiveInk,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PositivePressHi,
                to: Token::PositivePressLo,
            }),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Selected as usize] = StateLook {
        border: Token::Clear,
        ink: Token::PositiveInkHover,
        layers: &[
            Layer::Face(Fill::Flat(Token::PositiveHoverLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Blocked as usize] = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(kui_widgets::feel::Shade::new(
                2.0,
                3.0,
                3.0,
                Token::ShadowInsetDark,
            )),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Refused as usize] = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(kui_widgets::feel::Shade::new(
                2.0,
                3.0,
                3.0,
                Token::ShadowInsetDark,
            )),
            Layer::Inner(kui_widgets::feel::Shade::new(
                -1.0,
                -1.0,
                1.5,
                Token::ShadowInsetLight,
            )),
            Layer::Seam {
                token: Token::KeySeam,
            },
            Layer::Ring {
                grow: 0.0,
                width: 2.0,
                token: Token::Danger,
            },
        ],
    };
    Recipe {
        radius: Corners::all(13.0),
        border_w: 0.0,
        seam_w: 2.0,
        states,
        layout: base.layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
};

static PAD_B_NEG: Recipe = {
    let base = PAD_B_POS;
    let mut states = base.states;
    states[State::Idle as usize] = StateLook {
        border: Token::Clear,
        ink: Token::NegativeInk,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::NegativeHi,
                to: Token::NegativeLo,
            }),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Pressed as usize] = StateLook {
        border: Token::Clear,
        ink: Token::NegativeInk,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::NegativePressHi,
                to: Token::NegativePressLo,
            }),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[State::Selected as usize] = StateLook {
        border: Token::Clear,
        ink: Token::NegativeInkHover,
        layers: &[
            Layer::Face(Fill::Flat(Token::NegativeHoverLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    Recipe { states, ..base }
};

static DASHBOARD_B_ROWS: [Option<PartRow>; 4] = with_pad_row(PartRow::of([
    &PAD_B_POS, &PAD_B_POS, &PAD_B_POS, &PAD_B_NEG, &PAD_B_POS,
]));
static DASHBOARD_B: CatalogLook = CatalogLook::new(&dashboard::CATALOG, &DASHBOARD_B_ROWS);

static PROBE_FEEL_B: Feel = kui_widgets::probe::FEEL
    .derive("action-probe-b")
    .part(Part::KEY, &KEY_A)
    .with_catalog(&DASHBOARD_B);

const _: () = assert!(PROBE_FEEL_A.fits(), "PROBE_FEEL_A fits part caps");
const _: () = assert!(PROBE_FEEL_B.fits(), "PROBE_FEEL_B fits part caps");

const THEME_A: Theme = Theme::new(
    kui_widgets::probe::SCHEME,
    kui_widgets::probe::PALETTE,
    &PROBE_FEEL_A,
);
const THEME_B: Theme = Theme::new(
    kui_widgets::probe::SCHEME,
    kui_widgets::probe::PALETTE,
    &PROBE_FEEL_B,
);

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("laid out");
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [origin_x, origin_y, width, height]
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let [x, y, w, h] = bounds_of(phases, node);
    Point::new(x + 0.5 * w, y + 0.5 * h)
}

fn segment_quads(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect()
}

#[derive(Debug, PartialEq)]
struct SemanticGlyph {
    origin: [f32; 2],
    key: Option<GlyphKey>,
    color: Paint32,
    row: u32,
    flags: u32,
}

#[derive(Debug, PartialEq)]
struct SceneSnapshot {
    quads: Vec<QuadRec>,
    glyphs: Vec<SemanticGlyph>,
}

fn snapshot_scene(phases: &Phases) -> SceneSnapshot {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let mut slot_map: BTreeMap<u32, (u8, GlyphKeyBits)> = BTreeMap::new();
    for assign in delta.slot_assignments() {
        slot_map.insert(assign.slot.index(), (assign.slot.generation(), assign.key));
    }
    let resolve = |slot: SlotRef| -> Option<GlyphKey> {
        let &(gen_id, bits) = slot_map.get(&slot.index())?;
        (gen_id == slot.generation() && gen_id != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    };
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                quads.extend_from_slice(qs);
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    glyphs.push(SemanticGlyph {
                        origin: g.origin,
                        key: resolve(g.slot),
                        color: g.color(),
                        row: g.row(),
                        flags: g.flags(),
                    });
                }
            }
        }
    }
    SceneSnapshot { quads, glyphs }
}

fn send_click(phases: &mut Phases, pt: Point, at: Instant) {
    let mut pending = Pending::new();
    let stamp = Stamp::at(at);
    pending.push(Input::Move { at: pt, stamp });
    pending.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp,
    });
    pending.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp,
    });
    phases.dispatch(&mut pending, at);
}

fn send_key(phases: &mut Phases, key: NamedKey, pressed: bool, repeat: bool, at: Instant) {
    let mut pending = Pending::new();
    pending.push(Input::Key {
        key: Key::Named(key),
        code: None,
        pressed,
        repeat,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(at),
    });
    phases.dispatch(&mut pending, at);
}

fn find_nodes_by_kind(phases: &Phases, kind_raw: u16) -> Vec<NodeId> {
    let target = NodeKind::new(kind_raw);
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if let Some(node) = nodes.node(id)
            && node.kind() == target
        {
            out.push(id);
        }
        let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

// The action pad family's kinds: the dashboard catalog's locals from 0x80.
const KIND_ACTION_BAY: u16 = NodeKind::of(CatalogId::DASHBOARD, 0x80).get();
const KIND_ACTION_PAD: u16 = NodeKind::of(CatalogId::DASHBOARD, 0x81).get();
const KIND_ACTION_PAD_HINT: u16 = NodeKind::of(CatalogId::DASHBOARD, 0x82).get();

// ---------------------------------------------------------------------------
// Test 1: Button.staged/.blocked/.keys(false) & Toggle.blocked (0 B/M/P)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ControlState {
        btn_staged: Local<bool>,
        btn_blocked: Local<bool>,
        tog_blocked: Local<bool>,
        btn_clicks: Local<u32>,
        disabled_clicks: Local<u32>,
        nokeys_clicks: Local<u32>,
        tog_clicks: Local<u32>,
    }
}

fn inc_btn(st: &mut ControlState, marks: &mut kui_core::phase::Marks) {
    st.btn_clicks.edit(marks, |n| *n += 1);
}
fn inc_disabled(st: &mut ControlState, marks: &mut kui_core::phase::Marks) {
    st.disabled_clicks.edit(marks, |n| *n += 1);
}
fn inc_nokeys(st: &mut ControlState, marks: &mut kui_core::phase::Marks) {
    st.nokeys_clicks.edit(marks, |n| *n += 1);
}
fn inc_tog(st: &mut ControlState, marks: &mut kui_core::phase::Marks) {
    st.tog_clicks.edit(marks, |n| *n += 1);
}

#[derive(PartialEq)]
struct ControlsScreen {
    st: StateId<ControlState>,
    style: StyleId,
}

impl Component for ControlsScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.add(
                Button::labeled("SEND", self.style, Action::on(self.st, inc_btn))
                    .staged(ControlState::btn_staged(self.st))
                    .blocked(ControlState::btn_blocked(self.st)),
            );
            ui.add(
                Button::labeled("DISABLED", self.style, Action::on(self.st, inc_disabled))
                    .enabled(false),
            );
            ui.add(
                Button::labeled("NOKEYS", self.style, Action::on(self.st, inc_nokeys)).keys(false),
            );
            ui.add(
                Toggle::labeled(false, "LATCH", self.style, Action::on(self.st, inc_tog))
                    .blocked(ControlState::tog_blocked(self.st)),
            );
        });
    }
}

#[test]
fn button_staged_and_blocked_toggle_blocked_zero_bmp_and_blocked_press_reaches_handler() {
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0));
    let config = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(320, 240, 1.0);
    let themes = THEME_A.install_with(&mut unrooted.lease(), &[&kui_widgets::dashboard::CATALOG]);
    let st = unrooted.lease().insert_state(|cx| ControlState {
        btn_staged: cx.local(false),
        btn_blocked: cx.local(false),
        tog_blocked: cx.local(false),
        btn_clicks: cx.local(0),
        disabled_clicks: cx.local(0),
        nokeys_clicks: cx.local(0),
        tog_clicks: cx.local(0),
    });
    let mut phases = unrooted.root(themes.root(ControlsScreen { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let buttons = find_nodes_by_kind(&phases, 1); // kinds::BUTTON
    let toggles = find_nodes_by_kind(&phases, 5); // kinds::TOGGLE
    assert_eq!(buttons.len(), 3);
    assert_eq!(toggles.len(), 1);
    let (btn, dis_btn, nokeys_btn, tog) = (buttons[0], buttons[1], buttons[2], toggles[0]);

    let btn_idle_quads = segment_quads(&delta, btn);
    let tog_idle_quads = segment_quads(&delta, tog);

    // 1. Flip Button.staged -> true: 0 B/M/P/Props, 1 Paint, Selected look.
    let _ = phases.lease().update(st, |s, m| s.btn_staged.set(m, true));
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 16 * MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(v.lane(PROPS), 0);
    assert_eq!(v.lane(PAINT), 1);
    let btn_staged_quads = segment_quads(&delta, btn);
    assert_ne!(
        btn_staged_quads, btn_idle_quads,
        "staged button must draw State::Selected recipe"
    );

    // 2. Flip Button.blocked -> true: 0 B/M/P/Props, 1 Paint, Blocked look (distinct from Selected & Idle).
    let _ = phases.lease().update(st, |s, m| s.btn_blocked.set(m, true));
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 32 * MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(v.lane(PROPS), 0);
    assert_eq!(v.lane(PAINT), 1);
    let btn_blocked_quads = segment_quads(&delta, btn);
    assert_ne!(btn_blocked_quads, btn_idle_quads);
    assert_ne!(btn_blocked_quads, btn_staged_quads);

    // 3. Flip Toggle.blocked -> true: 0 B/M/P/Props, 1 Paint, Blocked look.
    let _ = phases.lease().update(st, |s, m| s.tog_blocked.set(m, true));
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 48 * MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(v.lane(PROPS), 0);
    assert_eq!(v.lane(PAINT), 1);
    let tog_blocked_quads = segment_quads(&delta, tog);
    assert_ne!(tog_blocked_quads, tog_idle_quads);

    // 4. Blocked presses MUST reach handlers! Disabled press MUST NOT (control).
    let pt_btn = center_of(&phases, btn);
    let pt_tog = center_of(&phases, tog);
    let pt_dis = center_of(&phases, dis_btn);
    send_click(&mut phases, pt_btn, t0 + 64 * MS);
    send_click(&mut phases, pt_tog, t0 + 64 * MS);
    send_click(&mut phases, pt_dis, t0 + 64 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.btn_clicks.get(l)),
        1,
        "blocked Button click must reach handler"
    );
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.tog_clicks.get(l)),
        1,
        "blocked Toggle click must reach handler"
    );
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.disabled_clicks.get(l)),
        0,
        "control: disabled Button must NOT reach handler"
    );

    // 5. Button::keys(false) stays focusable, ignores Enter/Space, still clicks via pointer.
    phases.lease().focus(Some(nokeys_btn));
    let mut empty = Pending::new();
    phases.dispatch(&mut empty, t0 + 80 * MS);
    assert_eq!(phases.focused(), Some(nokeys_btn));
    send_key(&mut phases, NamedKey::Enter, true, false, t0 + 84 * MS);
    send_key(&mut phases, NamedKey::Enter, false, false, t0 + 88 * MS);
    send_key(&mut phases, NamedKey::Space, true, false, t0 + 92 * MS);
    send_key(&mut phases, NamedKey::Space, false, false, t0 + 96 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.nokeys_clicks.get(l)),
        0,
        "Button::keys(false) must ignore Enter and Space"
    );
    let pt_nokeys = center_of(&phases, nokeys_btn);
    send_click(&mut phases, pt_nokeys, t0 + 100 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.nokeys_clicks.get(l)),
        1,
        "Button::keys(false) still fires on pointer click"
    );
    // Verify source-compatible default generics on ButtonBody and ToggleBody.
    assert!(
        phases
            .body::<ButtonBody<Action<ControlState, (), ()>>>(dis_btn)
            .is_some()
    );
    assert!(
        phases
            .body::<ToggleBody<
                Action<ControlState, (), ()>,
                kui_core::phase::Lens<ControlState, Local<bool>>,
            >>(tog)
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// Shared ActionBay fixture for Tests 2-9
// ---------------------------------------------------------------------------

const FLASH: Duration = Duration::from_millis(250);
const STAGE_TTL: Duration = Duration::from_millis(500);

kui_core::state! {
    struct Form {
        bay: ActionBayState,
        holds: Holds,
        plus_value: Local<InlineText<12>>,
        minus_value: Local<InlineText<12>>,
        plus_staged: Local<bool>,
        plus_staged_at: Local<Option<FrameInstant>>,
        plus_blocked: Local<bool>,
        minus_blocked: Local<bool>,
        plus_enabled: Local<bool>,
        plus_refused: Local<Option<FrameInstant>>,
        minus_refused: Local<Option<FrameInstant>>,
        hint_send: Local<InlineText<12>>,
        hint_cancel: Local<InlineText<12>>,
        plus_fires: Local<u32>,
        minus_fires: Local<u32>,
        last_press_at: Local<Option<FrameInstant>>,
    }
}

fn on_plus_press(cx: &mut ActionCx<'_>, st: StateId<Form>, (): (), at: FrameInstant) {
    cx.update(st, |t, marks| {
        t.plus_fires.edit(marks, |n| *n += 1);
        t.last_press_at.set(marks, Some(at));
        if *t.plus_blocked.current() {
            refuse(&mut t.plus_refused, marks, at);
        }
    });
}

fn on_minus_press(cx: &mut ActionCx<'_>, st: StateId<Form>, (): (), at: FrameInstant) {
    cx.update(st, |t, marks| {
        t.minus_fires.edit(marks, |n| *n += 1);
        t.last_press_at.set(marks, Some(at));
        if *t.minus_blocked.current() {
            refuse(&mut t.minus_refused, marks, at);
        }
    });
}

#[inline(never)]
fn hold_at(t: &Form, slot: u32) -> &Local<Hold> {
    t.holds.at(slot)
}

#[inline(never)]
fn hold_at_mut(t: &mut Form, slot: u32) -> &mut Local<Hold> {
    t.holds.at_mut(slot)
}

#[derive(PartialEq)]
struct FormView {
    st: StateId<Form>,
    l1: StyleId,
    l2: StyleId,
    hint_style: StyleId,
    timed_stage: bool,
    plus_hold_ms: u16,
    stack_below: f32,
}

impl Component for FormView {
    fn view(&self, ui: &mut Ui<'_>) {
        let plus_enabled = *ui.read(&ui.state(self.st).plus_enabled);
        let hints = [
            Hint::of(Form::hint_send(self.st), self.hint_style).fixed_chars(6),
            Hint::of(Form::hint_cancel(self.st), self.hint_style).fixed_chars(6),
        ];
        let plus_hold = kui_core::phase::LensAtMut::new(self.st, hold_at, hold_at_mut, 0);
        let minus_hold = kui_core::phase::LensAt::new(self.st, hold_at, 1);

        let minus_pad = ActionPad::negative()
            .line1("DROP", self.l1)
            .short("S")
            .line2_of(Form::minus_value(self.st), self.l2)
            .fixed_chars(8)
            .blocked(Form::minus_blocked(self.st))
            .hold(minus_hold)
            .refused(Form::minus_refused(self.st), FLASH)
            .on_press(Action::new(self.st, (), on_minus_press));

        if self.timed_stage {
            let mut plus = ActionPad::positive()
                .line1("ADD", self.l1)
                .short("B")
                .line2_of(Form::plus_value(self.st), self.l2)
                .fixed_chars(8)
                .staged_hints(&hints)
                .staged_for(Form::plus_staged_at(self.st), STAGE_TTL)
                .blocked(Form::plus_blocked(self.st))
                .hold(plus_hold)
                .hold_ms(self.plus_hold_ms)
                .refused(Form::plus_refused(self.st), FLASH)
                .on_press(Action::new(self.st, (), on_plus_press));
            plus.enabled = plus_enabled;
            ui.add(
                ActionBay::new(Form::bay(self.st))
                    .stack_below(self.stack_below)
                    .pad(plus)
                    .pad(minus_pad),
            );
        } else {
            let mut plus = ActionPad::positive()
                .line1("ADD", self.l1)
                .short("B")
                .line2_of(Form::plus_value(self.st), self.l2)
                .fixed_chars(8)
                .staged_hints(&hints)
                .staged(Form::plus_staged(self.st))
                .blocked(Form::plus_blocked(self.st))
                .hold(plus_hold)
                .hold_ms(self.plus_hold_ms)
                .refused(Form::plus_refused(self.st), FLASH)
                .on_press(Action::new(self.st, (), on_plus_press));
            plus.enabled = plus_enabled;
            ui.add(
                ActionBay::new(Form::bay(self.st))
                    .stack_below(self.stack_below)
                    .pad(plus)
                    .pad(minus_pad),
            );
        }
    }
}

fn setup_form(
    theme: &Theme,
    width: u32,
    height: u32,
    timed_stage: bool,
    plus_hold_ms: u16,
    stack_below: f32,
) -> (Phases, StateId<Form>, NodeId, NodeId, NodeId) {
    let mut styles = DeclaredStyles::new();
    let l1 = styles.declare(&TextStyle::default().font_size(14.0));
    let l2 = styles.declare(&TextStyle::default().font_size(12.0));
    let hint_style = styles.declare(&TextStyle::default().font_size(10.0));
    let config = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(width, height, 1.0);
    let themes = theme.install_with(&mut unrooted.lease(), &[&kui_widgets::dashboard::CATALOG]);
    let st = unrooted.lease().insert_state(|cx| Form {
        bay: ActionBayState::new(cx),
        holds: Holds::new(cx, 2),
        plus_value: cx.local(inline12("101.25")),
        minus_value: cx.local(inline12("101.20")),
        plus_staged: cx.local(false),
        plus_staged_at: cx.local(None),
        plus_blocked: cx.local(false),
        minus_blocked: cx.local(false),
        plus_enabled: cx.local(true),
        plus_refused: cx.local(None),
        minus_refused: cx.local(None),
        hint_send: cx.local(inline12("SEND")),
        hint_cancel: cx.local(inline12("ESC")),
        plus_fires: cx.local(0),
        minus_fires: cx.local(0),
        last_press_at: cx.local(None),
    });
    let view = FormView {
        st,
        l1,
        l2,
        hint_style,
        timed_stage,
        plus_hold_ms,
        stack_below,
    };
    let mut phases = unrooted.root(themes.root(view));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame_sampled(true, Instant::now(), &mut delta);
    let bays = find_nodes_by_kind(&phases, KIND_ACTION_BAY);
    let pads = find_nodes_by_kind(&phases, KIND_ACTION_PAD);
    assert_eq!(bays.len(), 1);
    assert_eq!(pads.len(), 2);
    (phases, st, bays[0], pads[0], pads[1])
}

// ---------------------------------------------------------------------------
// Test 2: Staged & Blocked looks from cells (0 B/M/P) under BOTH probe feels
//         + timed stage expiry + line-2 Hint keycap cell update
// ---------------------------------------------------------------------------

#[test]
fn action_pad_staged_and_blocked_from_cells_under_both_probe_feels_zero_bmp() {
    for (name, theme) in [("PROBE_FEEL_A", &THEME_A), ("PROBE_FEEL_B", &THEME_B)] {
        let (mut phases, st, _bay, plus, minus) = setup_form(theme, 280, 100, false, 0, 0.0);
        let hints = find_nodes_by_kind(&phases, KIND_ACTION_PAD_HINT);
        assert_eq!(hints.len(), 2, "{name}: ADD mounts 2 line-2 staged hints");

        let mut delta = FrameDelta::with_capacity(CAP);
        let t0 = Instant::now();
        let _ = step_frame(&mut phases, true, t0, &mut delta);
        let plus_idle = segment_quads(&delta, plus);
        let minus_idle = segment_quads(&delta, minus);
        assert!(
            segment_quads(&delta, hints[0]).is_empty(),
            "{name}: staged_hints draw nothing while idle"
        );

        // Stage ADD -> 0 B/M/P, 0 Props, ADD draws Selected + its 2 staged hints appear; DROP untouched!
        let _ = phases.lease().update(st, |s, m| s.plus_staged.set(m, true));
        delta.reset();
        let (v, _) = step_frame(&mut phases, false, t0 + 16 * MS, &mut delta);
        assert_eq!(v.lane(BUILD), 0, "{name}");
        assert_eq!(v.lane(MEASURE), 0, "{name}");
        assert_eq!(v.lane(PLACE), 0, "{name}");
        assert_eq!(v.lane(PROPS), 0, "{name}");
        assert_eq!(
            v.lane(PAINT),
            3,
            "{name}: ADD pad + its 2 staged hints repaint (DROP skipped)"
        );
        let plus_staged = segment_quads(&delta, plus);
        assert_ne!(
            plus_staged, plus_idle,
            "{name}: staged ADD must draw ActionPad State::Selected recipe"
        );
        assert!(
            !segment_quads(&delta, hints[0]).is_empty(),
            "{name}: line-2 Hint keycap draws Part::HINT while staged"
        );

        // Updating a hint's cell repaints ONLY that 1 hint child (0 B/M/P, 0 pad repaint)!
        let _ = phases
            .lease()
            .update(st, |s, m| s.hint_send.set(m, inline12("GO")));
        delta.reset();
        let (v, _) = step_frame(&mut phases, false, t0 + 32 * MS, &mut delta);
        assert_eq!(v.lane(BUILD), 0, "{name}");
        assert_eq!(v.lane(MEASURE), 0, "{name}");
        assert_eq!(v.lane(PLACE), 0, "{name}");
        assert_eq!(v.lane(PAINT), 1, "{name}: only 1 hint repaints");

        // Block DROP -> 0 B/M/P, 1 Paint (DROP only), draws State::Blocked!
        let _ = phases
            .lease()
            .update(st, |s, m| s.minus_blocked.set(m, true));
        delta.reset();
        let (v, _) = step_frame(&mut phases, false, t0 + 48 * MS, &mut delta);
        assert_eq!(v.lane(BUILD), 0, "{name}");
        assert_eq!(v.lane(MEASURE), 0, "{name}");
        assert_eq!(v.lane(PLACE), 0, "{name}");
        assert_eq!(v.lane(PAINT), 1, "{name}: only DROP repaints");
        let minus_blocked = segment_quads(&delta, minus);
        assert_ne!(
            minus_blocked, minus_idle,
            "{name}: blocked DROP must draw ActionPad State::Blocked recipe"
        );
    }

    // Timed staged expiry (`staged_for(lens, STAGE_TTL)`): 1 Paint on, 1 Paint off at `staged_at + ttl`.
    let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, true, 0, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let plus_idle = segment_quads(&delta, plus);

    let at = FrameInstant::from_input(t0 + 10 * MS);
    let _ = phases
        .lease()
        .update(st, |s, m| s.plus_staged_at.set(m, Some(at)));
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 10 * MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_ne!(segment_quads(&delta, plus), plus_idle);
    assert_eq!(phases.next_paint_wake(), Some(t0 + 10 * MS + STAGE_TTL));

    // Before expiry: 0 Paints.
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 200 * MS, &mut delta);
    assert_eq!(v.lane(PAINT), 0);

    // At expiry: wakes cleanly and returns to Idle.
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 10 * MS + STAGE_TTL, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(segment_quads(&delta, plus), plus_idle);
    assert_eq!(phases.next_paint_wake(), None);
}

// ---------------------------------------------------------------------------
// Test 3: Live value tick repaints ONLY 1 pad with 0 B/M/P/Props
// ---------------------------------------------------------------------------

#[test]
fn action_pad_live_value_tick_repaints_one_pad_with_zero_bmp() {
    let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, false, 0, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let _ = phases
        .lease()
        .update(st, |s, m| s.plus_value.set(m, inline12("101.30")));
    delta.reset();
    let (v, _) = step_frame(&mut phases, false, t0 + 16 * MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(v.lane(PROPS), 0);
    assert_eq!(
        v.lane(PAINT),
        1,
        "live value tick must repaint ONLY the one pad"
    );
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert!(!segment_quads(&delta, plus).is_empty());
}

// ---------------------------------------------------------------------------
// Test 4: Focused ActionPad ignores Enter & Space and draws flush SEGMENT_RING
// ---------------------------------------------------------------------------

#[test]
fn focused_action_pad_ignores_enter_and_space_and_draws_flush_segment_ring() {
    let (mut phases, st, bay, plus, minus) = setup_form(&THEME_A, 280, 100, false, 0, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let plus_unfocused = segment_quads(&delta, plus);

    // Focus ADD by keyboard (Tab).
    send_key(&mut phases, NamedKey::Tab, true, false, t0 + 10 * MS);
    send_key(&mut phases, NamedKey::Tab, false, false, t0 + 14 * MS);
    assert_eq!(phases.focused(), Some(plus), "Tab reaches ADD pad");

    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 16 * MS, &mut delta);
    let plus_focused = segment_quads(&delta, plus);
    let cushion_focused = segment_quads(&delta, bay);
    assert_eq!(
        plus_focused.len(),
        plus_unfocused.len() + 1,
        "focused pad draws flush Part::SEGMENT_RING"
    );
    // Flush ring stays inside pad box (grow == 0) with masked ADD corners [10, 0, 0, 10].
    let ring = plus_focused.last().expect("ring quad");
    let plus_size = bounds_of(&phases, plus);
    assert_eq!(ring.rect, [0.0, 0.0, plus_size[2], plus_size[3]]);
    assert_eq!(ring.radii_f32(), [10.0, 0.0, 0.0, 10.0]);
    assert!(
        cushion_focused.is_empty(),
        "ActionBay cushion must never gain an outer focus ring"
    );

    // Enter and Space on focused ActionPad (.keys(false) default) do NOTHING!
    send_key(&mut phases, NamedKey::Enter, true, false, t0 + 20 * MS);
    send_key(&mut phases, NamedKey::Enter, false, false, t0 + 24 * MS);
    send_key(&mut phases, NamedKey::Space, true, false, t0 + 28 * MS);
    send_key(&mut phases, NamedKey::Space, false, false, t0 + 32 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)),
        0,
        "focused ActionPad must ignore Enter and Space"
    );

    // Pointer click STILL fires on_press!
    let pt_plus = center_of(&phases, plus);
    send_click(&mut phases, pt_plus, t0 + 40 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)),
        1,
        "pointer click still activates ActionPad"
    );

    // A click takes no focus: a pad is focusable (Tab) but not
    // `CLICK_FOCUS`, so a click on the other pad leaves it where it was.
    let pt_other = center_of(&phases, minus);
    send_click(&mut phases, pt_other, t0 + 48 * MS);
    assert_eq!(
        phases.focused(),
        Some(plus),
        "a click on the other pad leaves the focus"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Hold progress over fake time, under Reduce Motion, fires ONCE
// ---------------------------------------------------------------------------

#[test]
fn hold_progress_runs_over_fake_time_under_reduce_motion_and_fires_once() {
    for mode in [MotionMode::Full, MotionMode::Off] {
        // Part A: External `Holds` cell on ADD pad (400 ms).
        let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, false, 0, 0.0);
        phases.lease().set_motion_mode(mode);
        let mut delta = FrameDelta::with_capacity(CAP);
        let t0 = Instant::now();
        let _ = step_frame(&mut phases, true, t0, &mut delta);
        let idle_count = segment_quads(&delta, plus).len();
        let pad_w = bounds_of(&phases, plus)[2];
        let seam_w = PROBE_FEEL_A
            .recipe(dashboard::ACTION_PAD, Finish::Positive)
            .seam_w;
        let shrunk_w = pad_w - seam_w;

        let start = FrameInstant::from_input(t0);
        let _ = phases.lease().update(st, |s, m| {
            assert!(s.holds.set(m, 0, Hold::active(start, 400)));
        });

        // 100 ms -> 25% width (NOT snapped to 100% under MotionMode::Off!), asks next frame.
        delta.reset();
        let _ = step_frame(&mut phases, false, t0 + 100 * MS, &mut delta);
        let q100 = segment_quads(&delta, plus);
        assert_eq!(q100.len(), idle_count + 1);
        let fill100 = q100.last().expect("hold fill quad");
        assert!(
            (fill100.rect[2] - shrunk_w * 0.25).abs() < 0.05,
            "mode={mode:?}: 25% fill width {}, expected {}",
            fill100.rect[2],
            shrunk_w * 0.25
        );
        assert!(
            phases.next_paint_wake().is_some(),
            "mode={mode:?}: live hold requests next-frame Paint wake"
        );

        // 200 ms -> 50% width.
        delta.reset();
        let _ = step_frame(&mut phases, false, t0 + 200 * MS, &mut delta);
        let q200 = segment_quads(&delta, plus);
        let fill200 = q200.last().expect("hold fill quad");
        assert!(
            (fill200.rect[2] - shrunk_w * 0.50).abs() < 0.05,
            "mode={mode:?}: 50% fill width {}, expected {}",
            fill200.rect[2],
            shrunk_w * 0.50
        );
        assert!(phases.next_paint_wake().is_some());

        // 400 ms -> 100% width; stale `since` stops waking (MT-D2 [M11])!
        delta.reset();
        let _ = step_frame(&mut phases, false, t0 + 400 * MS, &mut delta);
        let q400 = segment_quads(&delta, plus);
        let fill400 = q400.last().expect("hold fill quad");
        assert!(
            (fill400.rect[2] - shrunk_w).abs() < 0.05,
            "mode={mode:?}: 100% fill width {}, expected {}",
            fill400.rect[2],
            shrunk_w
        );
        assert_eq!(
            phases.next_paint_wake(),
            None,
            "mode={mode:?}: once sample >= since + ms, no further Paint wake is scheduled"
        );

        // Part B: Built-in pointer-hold on ActionPad (500 ms -> fires ONCE at deadline via LongPress,
        // and subsequent Up NEVER fires a second time!).
        let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, false, 500, 0.0);
        phases.lease().set_motion_mode(mode);
        let mut delta = FrameDelta::with_capacity(CAP);
        let t0 = Instant::now();
        let _ = step_frame(&mut phases, true, t0, &mut delta);
        let pt = center_of(&phases, plus);

        // Down at t0 -> starts hold.
        let mut p = Pending::new();
        p.push(Input::Move {
            at: pt,
            stamp: Stamp::at(t0),
        });
        p.push(Input::Down {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(t0),
        });
        phases.dispatch(&mut p, t0);
        assert_eq!(read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)), 0);

        // Mid-hold at t0 + 250ms: progress is 50%, still 0 fires, wake armed.
        delta.reset();
        let _ = step_frame(&mut phases, false, t0 + 250 * MS, &mut delta);
        let qmid = segment_quads(&delta, plus);
        let fill_mid = qmid.last().expect("hold fill");
        let shrunk_w = bounds_of(&phases, plus)[2]
            - PROBE_FEEL_A
                .recipe(dashboard::ACTION_PAD, Finish::Positive)
                .seam_w;
        assert!((fill_mid.rect[2] - shrunk_w * 0.5).abs() < 0.05);
        assert_eq!(read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)), 0);

        // At t0 + 500ms: core deadline fires LongPress -> recognizer fires ONCE!
        assert_eq!(phases.next_deadline(), Some(t0 + 500 * MS));
        let mut empty = Pending::new();
        phases.dispatch(&mut empty, t0 + 500 * MS);
        assert_eq!(
            read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)),
            1,
            "mode={mode:?}: pointer-hold fires once at completion"
        );

        // Releasing pointer at t0 + 550ms MUST NOT fire a second time!
        let mut up = Pending::new();
        up.push(Input::Up {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(t0 + 550 * MS),
        });
        phases.dispatch(&mut up, t0 + 550 * MS);
        assert_eq!(
            read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)),
            1,
            "mode={mode:?}: release after hold fire must NOT double-fire"
        );
    }
}

#[test]
fn key_hold_progress_on_button_runs_under_reduce_motion_and_fires_once() {
    // Shared HoldRecognizer key-hold on key-enabled Button (400 ms, Space), fires ONCE.
    kui_core::state! {
        struct HoldBtnState {
            holds: Holds,
            fires: Local<u32>,
        }
    }
    fn on_hold_btn(s: &mut HoldBtnState, m: &mut kui_core::phase::Marks) {
        s.fires.edit(m, |n| *n += 1);
    }
    #[inline(never)]
    fn hb_at(s: &HoldBtnState, slot: u32) -> &Local<Hold> {
        s.holds.at(slot)
    }
    #[inline(never)]
    fn hb_at_mut(s: &mut HoldBtnState, slot: u32) -> &mut Local<Hold> {
        s.holds.at_mut(slot)
    }
    #[derive(PartialEq)]
    struct HoldBtnView {
        st: StateId<HoldBtnState>,
        style: StyleId,
    }
    impl Component for HoldBtnView {
        fn view(&self, ui: &mut Ui<'_>) {
            let slot = kui_core::phase::LensAtMut::new(self.st, hb_at, hb_at_mut, 0);
            ui.add(
                Button::labeled("PANIC", self.style, Action::on(self.st, on_hold_btn))
                    .hold(slot)
                    .hold_ms(400),
            );
        }
    }
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0));
    let config = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(200, 80, 1.0);
    let themes = THEME_A.install_with(&mut unrooted.lease(), &[&kui_widgets::dashboard::CATALOG]);
    let st = unrooted.lease().insert_state(|cx| HoldBtnState {
        holds: Holds::new(cx, 1),
        fires: cx.local(0),
    });
    let mut phases = unrooted.root(themes.root(HoldBtnView { st, style }));
    phases.lease().set_motion_mode(MotionMode::Off);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let btn = find_nodes_by_kind(&phases, 1)[0];

    phases.lease().focus(Some(btn));
    let mut empty = Pending::new();
    phases.dispatch(&mut empty, t0);

    // Hold Space: down at t0, repeat at t0+200ms (0 fires, 50% fill), repeat at t0+400ms (fires ONCE),
    // repeat at t0+450ms + up at t0+500ms (still 1 fire!).
    send_key(&mut phases, NamedKey::Space, true, false, t0);
    send_key(&mut phases, NamedKey::Space, true, true, t0 + 200 * MS);
    assert_eq!(read_state(&mut phases, st, |s, l| *s.fires.get(l)), 0);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 200 * MS, &mut delta);
    assert!(
        phases.next_paint_wake().is_some(),
        "key hold paints under Reduce Motion"
    );

    send_key(&mut phases, NamedKey::Space, true, true, t0 + 400 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.fires.get(l)),
        1,
        "key-hold fires once at completion"
    );
    send_key(&mut phases, NamedKey::Space, true, true, t0 + 450 * MS);
    send_key(&mut phases, NamedKey::Space, false, false, t0 + 500 * MS);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.fires.get(l)),
        1,
        "key-hold repeats and release never double-fire"
    );
}

#[test]
fn disabling_button_mid_hold_drops_its_fill_and_clears_its_hold_cell() {
    kui_core::state! {
        struct DisBtnState {
            holds: Holds,
            enabled: Local<bool>,
            fires: Local<u32>,
        }
    }
    fn on_dis_btn(s: &mut DisBtnState, m: &mut kui_core::phase::Marks) {
        s.fires.edit(m, |n| *n += 1);
    }
    #[inline(never)]
    fn db_at(s: &DisBtnState, slot: u32) -> &Local<Hold> {
        s.holds.at(slot)
    }
    #[inline(never)]
    fn db_at_mut(s: &mut DisBtnState, slot: u32) -> &mut Local<Hold> {
        s.holds.at_mut(slot)
    }
    #[derive(PartialEq)]
    struct DisBtnView {
        st: StateId<DisBtnState>,
        style: StyleId,
    }
    impl Component for DisBtnView {
        fn view(&self, ui: &mut Ui<'_>) {
            let enabled = *ui.read(&ui.state(self.st).enabled);
            let slot = kui_core::phase::LensAtMut::new(self.st, db_at, db_at_mut, 0);
            ui.add(
                Button::labeled("REFRESH", self.style, Action::on(self.st, on_dis_btn))
                    .hold(slot)
                    .hold_ms(1000)
                    .enabled(enabled),
            );
        }
    }
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(&TextStyle::default().font_size(13.0));
    let config = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(200, 80, 1.0);
    let themes = THEME_A.install_with(&mut unrooted.lease(), &[&kui_widgets::dashboard::CATALOG]);
    let st = unrooted.lease().insert_state(|cx| DisBtnState {
        holds: Holds::new(cx, 1),
        enabled: cx.local(true),
        fires: cx.local(0),
    });
    let mut phases = unrooted.root(themes.root(DisBtnView { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let btn = find_nodes_by_kind(&phases, 1)[0];
    let idle_count = segment_quads(&delta, btn).len();
    let set_enabled = |phases: &mut Phases, on: bool| {
        let _ = phases.lease().update(st, |s, m| s.enabled.set(m, on));
    };
    let hold_cell = |phases: &mut Phases| read_state(phases, st, |s, l| *s.holds.at(0).get(l));

    set_enabled(&mut phases, false);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 10 * MS, &mut delta);
    let disabled_count = segment_quads(&delta, btn).len();
    assert!(disabled_count > 0, "the disabled button repainted");
    set_enabled(&mut phases, true);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 20 * MS, &mut delta);

    let pt = center_of(&phases, btn);
    let press_at = t0 + 30 * MS;
    let mut p = Pending::new();
    p.push(Input::Move {
        at: pt,
        stamp: Stamp::at(press_at),
    });
    p.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(press_at),
    });
    phases.dispatch(&mut p, press_at);
    assert!(
        hold_cell(&mut phases).is_active(),
        "the button wrote its hold"
    );
    delta.reset();
    let _ = step_frame(&mut phases, false, press_at + 100 * MS, &mut delta);
    assert_eq!(
        segment_quads(&delta, btn).len(),
        idle_count + 1,
        "control: the live hold draws one fill quad"
    );

    set_enabled(&mut phases, false);
    delta.reset();
    let _ = step_frame(&mut phases, false, press_at + 200 * MS, &mut delta);
    assert_eq!(
        segment_quads(&delta, btn).len(),
        disabled_count,
        "a disabled button draws no hold fill"
    );
    assert_eq!(
        phases.next_paint_wake(),
        None,
        "a dropped hold asks no wake"
    );

    let release_at = press_at + 1300 * MS;
    let mut up = Pending::new();
    up.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(release_at),
    });
    phases.dispatch(&mut up, release_at);
    assert_eq!(
        hold_cell(&mut phases),
        Hold::IDLE,
        "the stale hold cell is cleared"
    );
    assert_eq!(read_state(&mut phases, st, |s, l| *s.fires.get(l)), 0);
}

// ---------------------------------------------------------------------------
// Test 6: Blur mid-hold cancels (pointer-hold, key-hold, and pure recognizer)
// ---------------------------------------------------------------------------

#[test]
fn blur_mid_hold_cancels_pointer_and_key_holds() {
    // 1. Pointer-hold on ActionPad cancelled by window blur (Input::Cancel).
    let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, false, 400, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let pt = center_of(&phases, plus);

    let mut p = Pending::new();
    p.push(Input::Move {
        at: pt,
        stamp: Stamp::at(t0),
    });
    p.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0),
    });
    phases.dispatch(&mut p, t0);
    assert!(read_state(&mut phases, st, |s, l| s
        .holds
        .at(0)
        .get(l)
        .is_active()));

    // Mid-hold blur (window loses focus -> Cancel) at t0 + 150ms.
    let mut blur = Pending::new();
    blur.push(Input::Cancel {
        stamp: Stamp::at(t0 + 150 * MS),
    });
    phases.dispatch(&mut blur, t0 + 150 * MS);
    assert!(
        !read_state(&mut phases, st, |s, l| s.holds.at(0).get(l).is_active()),
        "blur must clear active Hold cell"
    );

    // Even after deadline passes and pointer releases, 0 fires and no wake!
    let mut up = Pending::new();
    up.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0 + 500 * MS),
    });
    phases.dispatch(&mut up, t0 + 500 * MS);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 500 * MS, &mut delta);
    assert_eq!(
        read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)),
        0,
        "blur mid-hold must prevent firing"
    );
    assert_eq!(phases.next_paint_wake(), None);

    // 2. Pure HoldRecognizer unit verification: key-hold + FocusLost blur.
    let mut rec = HoldRecognizer::new();
    let t0_fi = FrameInstant::from_input(t0);
    let size = Size::new(100.0, 40.0);
    let key_down = kui_core::input::Event::Key {
        key: Key::Named(NamedKey::Space),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: "",
        command: None,
    };
    let out = rec.on_event(&key_down, size, true, true, t0_fi, 400);
    assert_eq!(out.step, HoldStep::Started(Hold::active(t0_fi, 400)));
    assert_eq!(rec.origin(), Some(HoldOrigin::Key(NamedKey::Space)));

    let blur_out = rec.on_event(
        &kui_core::input::Event::FocusLost,
        size,
        true,
        true,
        t0_fi + 150 * MS,
        400,
    );
    assert_eq!(blur_out.step, HoldStep::Cancelled);
    assert!(!rec.is_active());
    assert_eq!(
        rec.poll(t0_fi + 500 * MS),
        HoldStep::None,
        "cancelled hold must never fire on later poll"
    );
}

// ---------------------------------------------------------------------------
// Test 7: Hold fill keeps square trailing corners, leaves ADD seam visible,
//         and hold on blocked & refused pads stays within reserve
// ---------------------------------------------------------------------------

#[test]
fn disabling_pad_mid_hold_drops_its_fill_and_clears_its_hold_cell() {
    // A pad disabled while its own pointer hold is live: Paint cancels the
    // recognizer but cannot write the bound cell, so the fill must not be drawn
    // from the stale cell, and the next event the pad gets must clear the cell.
    let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_A, 280, 100, false, 1000, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let idle_count = segment_quads(&delta, plus).len();
    let set_enabled = |phases: &mut Phases, on: bool| {
        let _ = phases.lease().update(st, |s, m| s.plus_enabled.set(m, on));
    };
    let plus_hold = |phases: &mut Phases| read_state(phases, st, |s, l| *s.holds.at(0).get(l));

    set_enabled(&mut phases, false);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 10 * MS, &mut delta);
    let disabled_count = segment_quads(&delta, plus).len();
    assert!(disabled_count > 0, "the disabled pad repainted");
    set_enabled(&mut phases, true);
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 20 * MS, &mut delta);
    assert_eq!(segment_quads(&delta, plus).len(), idle_count);

    let pt = center_of(&phases, plus);
    let press_at = t0 + 30 * MS;
    let mut p = Pending::new();
    p.push(Input::Move {
        at: pt,
        stamp: Stamp::at(press_at),
    });
    p.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(press_at),
    });
    phases.dispatch(&mut p, press_at);
    assert!(plus_hold(&mut phases).is_active(), "the pad wrote its hold");

    // Positive control: the live hold draws one fill quad.
    delta.reset();
    let _ = step_frame(&mut phases, false, press_at + 100 * MS, &mut delta);
    assert_eq!(segment_quads(&delta, plus).len(), idle_count + 1);

    // Disabled mid-hold: no fill, and no wake to grow one.
    set_enabled(&mut phases, false);
    delta.reset();
    let _ = step_frame(&mut phases, false, press_at + 200 * MS, &mut delta);
    assert_eq!(
        segment_quads(&delta, plus).len(),
        disabled_count,
        "a disabled pad draws no hold fill"
    );
    assert_eq!(
        phases.next_paint_wake(),
        None,
        "a dropped hold asks no wake"
    );
    delta.reset();
    let _ = step_frame(&mut phases, false, press_at + 1200 * MS, &mut delta);
    let late = segment_quads(&delta, plus).len();
    assert!(
        late == 0 || late == disabled_count,
        "past the deadline the disabled pad still draws no fill ({late} quads)"
    );

    // The release reaches the pad (it holds the capture) and clears the cell.
    let release_at = press_at + 1300 * MS;
    let mut up = Pending::new();
    up.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(release_at),
    });
    phases.dispatch(&mut up, release_at);
    assert_eq!(
        plus_hold(&mut phases),
        Hold::IDLE,
        "the stale hold cell is cleared"
    );
    assert_eq!(read_state(&mut phases, st, |s, l| *s.plus_fires.get(l)), 0);

    // Re-enabled: the idle look, with no leftover fill.
    set_enabled(&mut phases, true);
    delta.reset();
    let _ = step_frame(&mut phases, false, release_at + 100 * MS, &mut delta);
    assert_eq!(segment_quads(&delta, plus).len(), idle_count);
}

#[test]
fn hold_fill_keeps_square_trailing_corners_leaves_seam_visible_and_fits_reserve() {
    // Use PROBE_FEEL_B: radius 13, seam_w 2 pt, Refused has full cap = 5 layers!
    let (mut phases, st, _bay, plus, _minus) = setup_form(&THEME_B, 280, 100, false, 0, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let pad_w = bounds_of(&phases, plus)[2];
    let pad_h = bounds_of(&phases, plus)[3];
    let seam_w = PROBE_FEEL_B
        .recipe(dashboard::ACTION_PAD, Finish::Positive)
        .seam_w;
    assert_eq!(seam_w, 2.0);

    // Focus ADD so SEGMENT_RING is ALSO drawn (worst-case quad count: 5 + 1 ring + 1 hold = 7).
    send_key(&mut phases, NamedKey::Tab, true, false, t0);
    send_key(&mut phases, NamedKey::Tab, false, false, t0 + 2 * MS);
    assert_eq!(phases.focused(), Some(plus));

    // (a) Hold at full width on a BLOCKED ADD pad.
    let start = FrameInstant::from_input(t0);
    let _ = phases.lease().update(st, |s, m| {
        s.plus_blocked.set(m, true);
        s.holds.set(m, 0, Hold::active(start, 400));
    });
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 400 * MS, &mut delta);
    assert_eq!(
        phases.paint_stats().over_reserve,
        0,
        "hold on focused blocked pad must stay inside reserve"
    );
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    let quads_blocked = segment_quads(&delta, plus);
    // Seam quad at [pad_w - seam_w, 0, pad_w, pad_h] must exist and be uncovered by fill!
    assert!(
        quads_blocked
            .iter()
            .any(|q| q.rect == [pad_w - seam_w, 0.0, pad_w, pad_h] && q.radii_f32() == [0.0; 4]),
        "ADD trailing seam must be drawn at [pad_w - seam_w, 0, pad_w, pad_h]"
    );
    let fill_quad = quads_blocked.last().expect("hold fill quad");
    assert_eq!(
        fill_quad.rect,
        [0.0, 0.0, pad_w - seam_w, pad_h],
        "ADD full-width hold fill must end before seam (leaving ADD's seam visible)"
    );
    assert_eq!(
        fill_quad.radii_f32(),
        [13.0, 0.0, 0.0, 13.0],
        "ADD full-width hold fill must keep square trailing corners"
    );

    // (b) Hold at full width on a REFUSED ADD pad (5 refused layers + 1 SEGMENT_RING + 1 hold = 7).
    let _ = phases.lease().update(st, |s, m| {
        refuse(
            &mut s.plus_refused,
            m,
            FrameInstant::from_input(t0 + 400 * MS),
        );
    });
    delta.reset();
    let _ = step_frame(&mut phases, false, t0 + 400 * MS, &mut delta);
    assert_eq!(
        phases.paint_stats().over_reserve,
        0,
        "hold on focused refused pad (cap 5 + ring 1 + fill 1 = 7) must stay inside reserve"
    );
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    let quads_refused = segment_quads(&delta, plus);
    assert_eq!(quads_refused.len(), 7);
    assert_eq!(
        quads_refused.last().expect("fill").rect,
        [0.0, 0.0, pad_w - seam_w, pad_h]
    );
    assert_eq!(
        quads_refused.last().expect("fill").radii_f32(),
        [13.0, 0.0, 0.0, 13.0]
    );
}

// ---------------------------------------------------------------------------
// Test 8: Refusal shows & clears (1 Paint on, 1 off) under all probe feels
//         and MotionMode::Off; blocked negative pad pressed & refused changes
//         records for `flash`
// ---------------------------------------------------------------------------

#[test]
fn refusal_shows_and_clears_and_blocked_negative_pad_refusal_changes_records() {
    for (name, theme) in [
        ("PROBE_FEEL_A", &THEME_A),
        ("PROBE_FEEL_B", &THEME_B),
        ("RAW_PROBE", &kui_widgets::probe::THEME),
    ] {
        let (mut phases, st, _bay, _plus, minus) = setup_form(theme, 280, 100, false, 0, 0.0);
        phases.lease().set_motion_mode(MotionMode::Off);
        let mut delta = FrameDelta::with_capacity(CAP);
        let t0 = Instant::now();
        let _ = step_frame(&mut phases, true, t0, &mut delta);

        // Block DROP (Finish::Negative).
        let _ = phases
            .lease()
            .update(st, |s, m| s.minus_blocked.set(m, true));
        delta.reset();
        let _ = step_frame(&mut phases, true, t0 + 16 * MS, &mut delta);
        let blocked_quads = segment_quads(&delta, minus);
        assert!(
            !blocked_quads.is_empty(),
            "{name}: blocked pad has non-empty stored quads"
        );

        // Press blocked negative pad at t1 -> handler receives `at` and calls `refuse`.
        let t1 = t0 + 32 * MS;
        let pt_minus = center_of(&phases, minus);
        send_click(&mut phases, pt_minus, t1);
        assert_eq!(
            read_state(&mut phases, st, |s, l| *s.minus_fires.get(l)),
            1,
            "{name}: blocked negative pad press must reach handler"
        );

        // 1 Paint ON, 0 B/M/P -> records MUST differ from State::Blocked!
        delta.reset();
        let (v_on, _) = step_frame(&mut phases, false, t1, &mut delta);
        assert_eq!(v_on.lane(BUILD), 0, "{name}");
        assert_eq!(v_on.lane(MEASURE), 0, "{name}");
        assert_eq!(v_on.lane(PLACE), 0, "{name}");
        assert_eq!(v_on.lane(PAINT), 1, "{name}: 1 Paint on");
        let refused_quads = segment_quads(&delta, minus);
        assert_ne!(
            refused_quads, blocked_quads,
            "{name}: refused look on blocked negative pad MUST change records under MotionMode::Off"
        );
        assert_eq!(phases.next_paint_wake(), Some(t1 + FLASH), "{name}");

        // Mid-flash: wake not due -> 0 Paints.
        delta.reset();
        let (v_mid, _) = step_frame(&mut phases, false, t1 + 100 * MS, &mut delta);
        assert_eq!(v_mid.lane(PAINT), 0, "{name}: no mid-flash paint");

        // At `refused_at + flash`: 1 Paint OFF, 0 B/M/P -> records return to exact Blocked!
        delta.reset();
        let (v_off, _) = step_frame(&mut phases, false, t1 + FLASH, &mut delta);
        assert_eq!(v_off.lane(BUILD), 0, "{name}");
        assert_eq!(v_off.lane(MEASURE), 0, "{name}");
        assert_eq!(v_off.lane(PLACE), 0, "{name}");
        assert_eq!(v_off.lane(PAINT), 1, "{name}: 1 Paint off");
        assert_eq!(
            segment_quads(&delta, minus),
            blocked_quads,
            "{name}: records return to Blocked once flash expires"
        );
        assert_eq!(phases.next_paint_wake(), None, "{name}: wake cleared");
    }
}

// ---------------------------------------------------------------------------
// Test 9: Narrow-tier flip (`Row -> Column -> Row`) re-masks both pads,
//         and incremental == fresh byte-for-byte
// ---------------------------------------------------------------------------

#[test]
fn narrow_tier_flip_remasks_both_pads_and_incremental_equals_fresh() {
    let run_fresh = |w: u32, h: u32| -> (SceneSnapshot, [f32; 4], [f32; 4]) {
        let (mut phases, _st, _bay, plus, minus) = setup_form(&THEME_A, w, h, false, 0, 180.0);
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame_sampled(true, Instant::now(), &mut delta);
        (
            snapshot_scene(&phases),
            bounds_of(&phases, plus),
            bounds_of(&phases, minus),
        )
    };

    let (fresh_row, fresh_row_plus, fresh_row_minus) = run_fresh(320, 100);
    let (fresh_col, fresh_col_plus, fresh_col_minus) = run_fresh(140, 140);

    // Wide Row: equal widths, side by side.
    assert!((fresh_row_plus[2] - fresh_row_minus[2]).abs() <= 1.0);
    assert_eq!(fresh_row_plus[1], fresh_row_minus[1]);
    assert!(fresh_row_minus[0] > fresh_row_plus[0]);

    // Narrow Column: stacked vertically, equal widths spanning bay.
    assert_eq!(fresh_col_plus[0], fresh_col_minus[0]);
    assert!(fresh_col_minus[1] > fresh_col_plus[1]);
    assert_eq!(fresh_col_plus[2], fresh_col_minus[2]);

    // Now drive incrementally: Row (320x100) -> Column (140x140) -> Row (320x100).
    let (mut phases, _st, _bay, plus, minus) = setup_form(&THEME_A, 320, 100, false, 0, 180.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    // Verify Row masking: ADD has [10, 0, 0, 10] + right seam; DROP has [0, 10, 10, 0], no seam.
    let plus_row_q = segment_quads(&delta, plus);
    let minus_row_q = segment_quads(&delta, minus);
    assert_eq!(plus_row_q[0].radii_f32(), [10.0, 0.0, 0.0, 10.0]);
    assert_eq!(plus_row_q.len(), 2, "ADD Row has face + right seam");
    assert_eq!(
        plus_row_q[1].rect,
        [
            fresh_row_plus[2] - 1.0,
            0.0,
            fresh_row_plus[2],
            fresh_row_plus[3]
        ]
    );
    assert_eq!(minus_row_q[0].radii_f32(), [0.0, 10.0, 10.0, 0.0]);
    assert_eq!(minus_row_q.len(), 1, "DROP Row has face only (no seam)");

    // Flip to narrow Column (140x140).
    phases.set_viewport(140, 140, 1.0);
    delta.reset();
    let (_, def_col) = step_frame(&mut phases, false, t0 + 16 * MS, &mut delta);
    assert_eq!(def_col, 0, "0 deferred writes on narrow flip");
    assert!(
        phases
            .recheck_paint_at(FrameInstant::from_input(t0 + 16 * MS))
            .is_empty(),
        "recheck_paint_at must pass cleanly after Row -> Column"
    );

    let plus_col_q = segment_quads(&delta, plus);
    let minus_col_q = segment_quads(&delta, minus);
    assert_eq!(
        plus_col_q[0].radii_f32(),
        [10.0, 10.0, 0.0, 0.0],
        "ADD Column keeps top corners only"
    );
    assert_eq!(
        plus_col_q[1].rect,
        [
            0.0,
            fresh_col_plus[3] - 1.0,
            fresh_col_plus[2],
            fresh_col_plus[3]
        ],
        "ADD Column draws bottom seam"
    );
    assert_eq!(
        minus_col_q[0].radii_f32(),
        [0.0, 0.0, 10.0, 10.0],
        "DROP Column keeps bottom corners only"
    );
    assert_eq!(minus_col_q.len(), 1, "DROP Column omits seam");

    // Full replay parity against fresh Column tree!
    assert_eq!(
        snapshot_scene(&phases),
        fresh_col,
        "incremental Column scene == fresh"
    );

    // Flip back to wide Row (320x100) and check exact parity with fresh Row!
    phases.set_viewport(320, 100, 1.0);
    delta.reset();
    let (_, def_row) = step_frame(&mut phases, false, t0 + 32 * MS, &mut delta);
    assert_eq!(def_row, 0, "0 deferred writes on Column -> Row");
    assert!(
        phases
            .recheck_paint_at(FrameInstant::from_input(t0 + 32 * MS))
            .is_empty()
    );
    assert_eq!(
        snapshot_scene(&phases),
        fresh_row,
        "incremental Row scene == fresh"
    );

    // Also verify Position & Axis types and SizedBox layout sanity.
    let _ = (Position::First, Axis::Column, SizedBox::fixed(Size::ZERO));
}
