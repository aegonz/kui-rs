//! Behavioral, theming, layout, refusal, and incremental-vs-fresh tests for
//! `MT-22a` ([`Chip`], [`Led`], [`ChipValue`], [`Readout`], [`ReadoutRow`],
//! `State::Refused` as a Paint fact).
//!
//! Tests run under two distinct probe feels (`PROBE_FEEL_A`, `PROBE_FEEL_B`),
//! raw `probe::FEEL`, and both `MotionMode::Full` and `MotionMode::Off`.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Flex, Size, SizedBox};
use kui_core::node::{NodeId, NodeKind};
use kui_core::phase::{
    BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::time::FrameInstant;
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint32, QuadRec, Record, SlotRef,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextOverflow, TextShaping, TextStyle,
};
use kui_widgets::chip::{Chip, ChipValue, Led, chip_word_ink};
use kui_widgets::exec::refuse;
use kui_widgets::feel::{
    CornerRadii, Corners, Feel, Fill, Finish, Layer, Layout, MOTIONS, Part, Press, Recipe, Shade,
    State, StateLook, Transition,
};
use kui_widgets::readout::{Readout, ReadoutRow};
use kui_widgets::{Component, InlineText, Look, Text, Theme, Token, Tone, Ui};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

const MS: Duration = Duration::from_millis(1);
const FLASH: Duration = Duration::from_millis(240);

const KIND_LED: u16 = 20;
const KIND_CHIP: u16 = 21;
const KIND_READOUT: u16 = 22;
const KIND_READOUT_ROW: u16 = 24;

const LINK_WORDS: &[&str] = &["OK", "STALE", "RECONNECTING", "DOWN"];
const ORDER_WORDS: &[&str] = &["SENDING", "ACCEPTED", "REJECTED"];

// ---------------------------------------------------------------------------
// Two distinct probe feels with per-finish Chip/Led/Readout recipes
// ---------------------------------------------------------------------------

static CHIP_LAYOUT_A: Layout = Layout {
    insets: EdgeInsets {
        top: 3.0,
        right: 6.0,
        bottom: 3.0,
        left: 6.0,
    },
    min: Size::new(20.0, 18.0),
};

static CHIP_LAYOUT_B: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 10.0,
        bottom: 4.0,
        left: 10.0,
    },
    min: Size::new(26.0, 22.0),
};

static LED_LAYOUT_A: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

static LED_LAYOUT_B: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(10.0, 10.0),
};

static READOUT_LAYOUT_A: Layout = Layout {
    insets: EdgeInsets::all(10.0),
    min: Size::ZERO,
};

static READOUT_LAYOUT_B: Layout = Layout {
    insets: EdgeInsets::all(14.0),
    min: Size::ZERO,
};

const fn uniform_chip(
    radius: f32,
    border_w: f32,
    border: Token,
    ink: Token,
    layers: &'static [Layer],
    layout: &'static Layout,
) -> Recipe {
    Recipe::uniform(
        CornerRadii::all(radius),
        border_w,
        StateLook {
            border,
            ink,
            layers,
        },
        layout,
    )
}

// Probe A Chip recipes: Neutral has 1 quad & `TextStrong` ink (distinct from
// `Tone::Plain.ink() == Token::Text` and `Tone::Muted.ink() == Token::Muted`),
// while every toned finish has a distinct face token, distinct layers, and its
// own `*Ink` token (distinct from `Tone::ink()`).
static CHIP_A_NEUTRAL: Recipe = uniform_chip(
    6.0,
    1.0,
    Token::Hairline,
    Token::TextStrong,
    &[Layer::Face(Fill::Flat(Token::RaiseHi))],
    &CHIP_LAYOUT_A,
);
static CHIP_A_PRIMARY: Recipe = uniform_chip(
    6.0,
    1.0,
    Token::AccentRing,
    Token::AccentInk,
    &[
        Layer::Face(Fill::Flat(Token::AccentHi)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight)),
    ],
    &CHIP_LAYOUT_A,
);
static CHIP_A_POS: Recipe = uniform_chip(
    6.0,
    1.0,
    Token::Hairline,
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Flat(Token::PositiveHi)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PositiveSheen)),
    ],
    &CHIP_LAYOUT_A,
);
static CHIP_A_NEG: Recipe = uniform_chip(
    6.0,
    1.0,
    Token::Hairline,
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Flat(Token::NegativeHi)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::NegativeSheen)),
    ],
    &CHIP_LAYOUT_A,
);
static CHIP_A_WARN: Recipe = uniform_chip(
    6.0,
    1.0,
    Token::Hairline,
    Token::WarningInk,
    &[
        Layer::Face(Fill::Flat(Token::WarningHi)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::WarningSheen)),
    ],
    &CHIP_LAYOUT_A,
);

// Probe B Chip recipes: distinct radius (10 pt) and 3 layers on toned faces.
static CHIP_B_NEUTRAL: Recipe = uniform_chip(
    10.0,
    0.0,
    Token::Clear,
    Token::TextStrong,
    &[
        Layer::Outer(Shade::new(1.0, 2.0, 2.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::Slate)),
    ],
    &CHIP_LAYOUT_B,
);
static CHIP_B_PRIMARY: Recipe = uniform_chip(
    10.0,
    0.0,
    Token::Clear,
    Token::AccentInk,
    &[
        Layer::Outer(Shade::new(1.0, 2.0, 2.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::AccentLo)),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::PrimaryLight)),
    ],
    &CHIP_LAYOUT_B,
);
static CHIP_B_POS: Recipe = uniform_chip(
    10.0,
    0.0,
    Token::Clear,
    Token::PositiveInk,
    &[
        Layer::Outer(Shade::new(1.0, 2.0, 2.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::PositiveLo)),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::PositiveSheen)),
    ],
    &CHIP_LAYOUT_B,
);
static CHIP_B_NEG: Recipe = uniform_chip(
    10.0,
    0.0,
    Token::Clear,
    Token::NegativeInk,
    &[
        Layer::Outer(Shade::new(1.0, 2.0, 2.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::NegativeLo)),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::NegativeSheen)),
    ],
    &CHIP_LAYOUT_B,
);
static CHIP_B_WARN: Recipe = uniform_chip(
    10.0,
    0.0,
    Token::Clear,
    Token::WarningInk,
    &[
        Layer::Outer(Shade::new(1.0, 2.0, 2.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::WarningLo)),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::WarningSheen)),
    ],
    &CHIP_LAYOUT_B,
);

// Probe A & B LED recipes (distinct face + glow per finish).
const fn led_layers(face: Token, glow: Token) -> [Layer; 2] {
    [
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, glow)),
        Layer::Face(Fill::Flat(face)),
    ]
}

const fn led_recipe(
    radius: f32,
    ink: Token,
    layers: &'static [Layer],
    layout: &'static Layout,
) -> Recipe {
    Recipe::uniform(
        CornerRadii::all(radius),
        0.0,
        StateLook {
            border: Token::Clear,
            ink,
            layers,
        },
        layout,
    )
}

static LED_A_NEUTRAL_L: [Layer; 2] = led_layers(Token::Muted, Token::ShadowLift);
static LED_A_PRIMARY_L: [Layer; 2] = led_layers(Token::Accent, Token::AccentGlow);
static LED_A_POS_L: [Layer; 2] = led_layers(Token::Success, Token::SuccessGlow);
static LED_A_NEG_L: [Layer; 2] = led_layers(Token::Danger, Token::DangerGlow);
static LED_A_WARN_L: [Layer; 2] = led_layers(Token::Warning, Token::WarningGlow);

static LED_A_NEUTRAL: Recipe = led_recipe(4.0, Token::Muted, &LED_A_NEUTRAL_L, &LED_LAYOUT_A);
static LED_A_PRIMARY: Recipe = led_recipe(4.0, Token::Accent, &LED_A_PRIMARY_L, &LED_LAYOUT_A);
static LED_A_POS: Recipe = led_recipe(4.0, Token::Success, &LED_A_POS_L, &LED_LAYOUT_A);
static LED_A_NEG: Recipe = led_recipe(4.0, Token::Danger, &LED_A_NEG_L, &LED_LAYOUT_A);
static LED_A_WARN: Recipe = led_recipe(4.0, Token::Warning, &LED_A_WARN_L, &LED_LAYOUT_A);

static LED_B_NEUTRAL_L: [Layer; 2] = led_layers(Token::MutedDim, Token::ShadowLift);
static LED_B_PRIMARY_L: [Layer; 2] = led_layers(Token::AccentHi, Token::AccentGlow);
static LED_B_POS_L: [Layer; 2] = led_layers(Token::PositiveHi, Token::SuccessGlow);
static LED_B_NEG_L: [Layer; 2] = led_layers(Token::NegativeHi, Token::DangerGlow);
static LED_B_WARN_L: [Layer; 2] = led_layers(Token::WarningHi, Token::WarningGlow);

static LED_B_NEUTRAL: Recipe = led_recipe(5.0, Token::MutedDim, &LED_B_NEUTRAL_L, &LED_LAYOUT_B);
static LED_B_PRIMARY: Recipe = led_recipe(5.0, Token::AccentHi, &LED_B_PRIMARY_L, &LED_LAYOUT_B);
static LED_B_POS: Recipe = led_recipe(5.0, Token::PositiveHi, &LED_B_POS_L, &LED_LAYOUT_B);
static LED_B_NEG: Recipe = led_recipe(5.0, Token::NegativeHi, &LED_B_NEG_L, &LED_LAYOUT_B);
static LED_B_WARN: Recipe = led_recipe(5.0, Token::WarningHi, &LED_B_WARN_L, &LED_LAYOUT_B);

// Probe A & B Readout recipes: distinct Idle vs Refused across Neutral,
// Positive, and Negative finishes.
const fn readout_probe(
    radius: f32,
    idle: &'static [Layer],
    refused: &'static [Layer],
    layout: &'static Layout,
) -> Recipe {
    let normal = StateLook {
        border: Token::Clear,
        ink: Token::Text,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(radius),
        border_w: 0.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static READOUT_A_NEUTRAL: Recipe = readout_probe(
    8.0,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_A,
);
static READOUT_A_POS: Recipe = readout_probe(
    8.0,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_A,
);
static READOUT_A_NEG: Recipe = readout_probe(
    8.0,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_A,
);

static READOUT_B_NEUTRAL: Recipe = readout_probe(
    12.0,
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Ring {
            grow: 0.0,
            width: 3.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_B,
);
static READOUT_B_POS: Recipe = readout_probe(
    12.0,
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 3.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_B,
);
static READOUT_B_NEG: Recipe = readout_probe(
    12.0,
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Oled)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 3.0,
            token: Token::Danger,
        },
    ],
    &READOUT_LAYOUT_B,
);

static PROBE_FEEL_A: Feel = kui_widgets::probe::FEEL
    .derive("Probe A")
    .with(Part::Chip, Finish::Neutral, &CHIP_A_NEUTRAL)
    .with(Part::Chip, Finish::Primary, &CHIP_A_PRIMARY)
    .with(Part::Chip, Finish::Positive, &CHIP_A_POS)
    .with(Part::Chip, Finish::Negative, &CHIP_A_NEG)
    .with(Part::Chip, Finish::Warning, &CHIP_A_WARN)
    .with(Part::Led, Finish::Neutral, &LED_A_NEUTRAL)
    .with(Part::Led, Finish::Primary, &LED_A_PRIMARY)
    .with(Part::Led, Finish::Positive, &LED_A_POS)
    .with(Part::Led, Finish::Negative, &LED_A_NEG)
    .with(Part::Led, Finish::Warning, &LED_A_WARN)
    .with(Part::Readout, Finish::Neutral, &READOUT_A_NEUTRAL)
    .with(Part::Readout, Finish::Primary, &READOUT_A_NEUTRAL)
    .with(Part::Readout, Finish::Positive, &READOUT_A_POS)
    .with(Part::Readout, Finish::Negative, &READOUT_A_NEG)
    .with(Part::Readout, Finish::Warning, &READOUT_A_NEUTRAL);

static PROBE_FEEL_B: Feel = kui_widgets::probe::FEEL
    .derive("Probe B")
    .with(Part::Chip, Finish::Neutral, &CHIP_B_NEUTRAL)
    .with(Part::Chip, Finish::Primary, &CHIP_B_PRIMARY)
    .with(Part::Chip, Finish::Positive, &CHIP_B_POS)
    .with(Part::Chip, Finish::Negative, &CHIP_B_NEG)
    .with(Part::Chip, Finish::Warning, &CHIP_B_WARN)
    .with(Part::Led, Finish::Neutral, &LED_B_NEUTRAL)
    .with(Part::Led, Finish::Primary, &LED_B_PRIMARY)
    .with(Part::Led, Finish::Positive, &LED_B_POS)
    .with(Part::Led, Finish::Negative, &LED_B_NEG)
    .with(Part::Led, Finish::Warning, &LED_B_WARN)
    .with(Part::Readout, Finish::Neutral, &READOUT_B_NEUTRAL)
    .with(Part::Readout, Finish::Primary, &READOUT_B_NEUTRAL)
    .with(Part::Readout, Finish::Positive, &READOUT_B_POS)
    .with(Part::Readout, Finish::Negative, &READOUT_B_NEG)
    .with(Part::Readout, Finish::Warning, &READOUT_B_NEUTRAL);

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

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn make_styles() -> (DeclaredStyles, StyleId, StyleId, StyleId) {
    let mut styles = DeclaredStyles::new();
    let head = styles.declare(&TextStyle::default().font_size(14.0));
    let body = styles.declare(
        &TextStyle::default()
            .font_size(12.0)
            .shaping(TextShaping::Numeric),
    );
    let chip = styles.declare(&TextStyle::default().font_size(11.0));
    (styles, head, body, chip)
}

fn make_unrooted(w: u32, h: u32, styles: DeclaredStyles) -> kui_core::phase::Unrooted {
    let cfg = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(w, h, 1.0);
    unrooted
}

fn step_frame(phases: &mut Phases, full: bool, at: Instant, delta: &mut FrameDelta) -> Visits {
    delta.reset();
    let before = phases.visits();
    let _ = phases.frame_sampled(full, at, delta);
    phases.visits().since(before)
}

fn find_nodes(phases: &Phases, kind_raw: u16) -> Vec<NodeId> {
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

fn node_box(phases: &Phases, node: NodeId) -> [f32; 4] {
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

fn quads_for(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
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

fn glyphs_for(delta: &FrameDelta, node: NodeId) -> Vec<GlyphRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<GlyphRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn inline32(s: &str) -> InlineText<32> {
    let mut t = InlineText::<32>::new();
    t.try_push_str(s).expect("fits InlineText<32>");
    t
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

// ---------------------------------------------------------------------------
// Test 1: Chip pre-shapes all words, slots to widest word, 0 B/M/P per change
// ---------------------------------------------------------------------------

kui_core::state! {
    struct TwoChips {
        a: Local<ChipValue>,
        b: Local<ChipValue>,
    }
}

#[derive(PartialEq)]
struct TwoChipsView {
    st: StateId<TwoChips>,
    style: StyleId,
}

impl Component for TwoChipsView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(6.0), |ui| {
            ui.add(Chip::of(TwoChips::a(self.st), LINK_WORDS, self.style).led(true));
            ui.add(Chip::of(TwoChips::b(self.st), LINK_WORDS, self.style).led(true));
            ui.add(
                Chip::of(
                    ChipValue::new(0, Tone::Plain),
                    &["RECONNECTING"],
                    self.style,
                )
                .led(true),
            );
            ui.add(Chip::of(ChipValue::new(0, Tone::Plain), &["OK"], self.style).led(true));
        });
    }
}

#[test]
fn chip_preshapes_all_words_slots_to_widest_and_updates_paint_only() {
    let (styles, _, _, chip_style) = make_styles();
    let mut unrooted = make_unrooted(400, 200, styles);
    let themes = THEME_A.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| TwoChips {
        a: cx.local(ChipValue::new(0, Tone::Positive)),
        b: cx.local(ChipValue::new(0, Tone::Plain)),
    });
    let mut phases = unrooted.root(themes.root(TwoChipsView {
        st,
        style: chip_style,
    }));

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let chips = find_nodes(&phases, KIND_CHIP);
    assert_eq!(chips.len(), 4);
    let box_a = node_box(&phases, chips[0]);
    let box_widest = node_box(&phases, chips[2]);
    let box_narrowest = node_box(&phases, chips[3]);
    assert!(
        (box_a[2] - box_widest[2]).abs() < 1e-3,
        "4-word chip width {} must equal widest-word ('RECONNECTING') width {}",
        box_a[2],
        box_widest[2]
    );
    assert!(
        box_a[2] > box_narrowest[2] + 20.0,
        "4-word chip width {} must be strictly wider than 'OK'-only chip {}",
        box_a[2],
        box_narrowest[2]
    );

    // Every word was pre-shaped during cold mount Measure: flipping chip `a`
    // to NEVER-BEFORE-PAINTED words ("STALE", "RECONNECTING", "DOWN") must
    // perform 0 new shape invocations, 0 B/M/P, and repaint ONLY chip `a`.
    let shapes_after_mount = phases.text().expect("text").shape_invocations();
    let stats_before = phases.paint_stats();

    for (idx, (word, tone)) in [
        (1, Tone::Warning),
        (2, Tone::Accent),
        (3, Tone::Negative),
        (0, Tone::Muted),
    ]
    .into_iter()
    .enumerate()
    {
        phases.lease().update(st, |s, m| {
            s.a.set(m, ChipValue::new(word, tone));
        });
        let v = step_frame(&mut phases, false, t0 + MS * (idx as u32 + 1), &mut delta);
        assert_eq!(v.lane(BUILD), 0, "chip update must not Build");
        assert_eq!(v.lane(MEASURE), 0, "chip update must not Measure");
        assert_eq!(v.lane(PLACE), 0, "chip update must not Place");
        assert_eq!(v.lane(PROPS), 0, "chip update must not Props");
        assert_eq!(
            v.lane(PAINT),
            1,
            "one ChipValue write must repaint strictly one chip"
        );
        assert_eq!(
            node_box(&phases, chips[0]),
            box_a,
            "chip box must never change across words"
        );
    }

    let shapes_after_flips = phases.text().expect("text").shape_invocations();
    assert_eq!(
        shapes_after_flips, shapes_after_mount,
        "all static chip words must be pre-shaped at mount (0 shapes on first paint)"
    );
    let stats_after = phases.paint_stats();
    assert_eq!(stats_after.over_reserve - stats_before.over_reserve, 0);
    assert_eq!(stats_after.chunk_moves - stats_before.chunk_moves, 0);
    assert!(
        phases.next_paint_wake().is_none(),
        "steady chip/LED must schedule no wake"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Chip & Led Tone -> Finish & ink mapping under both probe feels
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ToneState {
        chip: Local<ChipValue>,
        led: Local<Tone>,
    }
}

#[derive(PartialEq)]
struct ToneView {
    st: StateId<ToneState>,
    style: StyleId,
}

impl Component for ToneView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.row(Flex::row().gap(8.0), |ui| {
            ui.add(Chip::of(ToneState::chip(self.st), LINK_WORDS, self.style).led(true));
            ui.add(Led::of(ToneState::led(self.st)));
        });
    }
}

fn assert_distinct_toned_quads(
    name: &str,
    neutral: &[QuadRec],
    seen_toned: &[(Tone, Vec<QuadRec>)],
    seen_led: &[(Tone, Vec<QuadRec>)],
) {
    for (tone, quads) in seen_toned {
        assert_ne!(
            quads.as_slice(),
            neutral,
            "{name}: toned {tone:?} chip must differ from Neutral"
        );
    }
    for i in 0..seen_toned.len() {
        for j in (i + 1)..seen_toned.len() {
            assert_ne!(
                seen_toned[i].1, seen_toned[j].1,
                "{name}: {:?} and {:?} chip faces must differ",
                seen_toned[i].0, seen_toned[j].0
            );
        }
    }
    let led_neutral = &seen_led[0].1;
    for (tone, quads) in seen_led {
        if tone.finish() != Finish::Neutral {
            assert_ne!(
                quads, led_neutral,
                "{name}: Led {tone:?} must differ from Neutral"
            );
        }
    }
}

fn assert_inline_led_rect(
    name: &str,
    tone: Tone,
    chip_sz: [f32; 4],
    chip_recipe: &Recipe,
    led_recipe: &Recipe,
    c_quads: &[QuadRec],
) {
    let insets = chip_recipe.layout.insets;
    let led_min = led_recipe.layout.min;
    let inner_h = (chip_sz[3] - insets.top - insets.bottom).max(0.0);
    let led_left = insets.left;
    let led_top = insets.top + 0.5 * (inner_h - led_min.height).max(0.0);
    let led_face = c_quads.last().expect("inline LED face quad");
    assert!(
        led_face.rect[0] < led_face.rect[2] && led_face.rect[1] < led_face.rect[3],
        "{name}/{tone:?}: inline LED rect {:?} must not be inverted",
        led_face.rect
    );
    assert!(
        (led_face.rect[0] - led_left).abs() < 1e-3
            && (led_face.rect[1] - led_top).abs() < 1e-3
            && ((led_face.rect[2] - led_face.rect[0]) - led_min.width).abs() < 1e-3
            && ((led_face.rect[3] - led_face.rect[1]) - led_min.height).abs() < 1e-3,
        "{name}/{tone:?}: inline LED rect {:?} must equal [{}, {}, {}, {}]",
        led_face.rect,
        led_left,
        led_top,
        led_left + led_min.width,
        led_top + led_min.height
    );
}

fn check_tone_mapping_under(name: &str, theme: &Theme, feel: &'static Feel) {
    let (styles, _, _, chip_style) = make_styles();
    let mut unrooted = make_unrooted(320, 120, styles);
    let themes = theme.install(&mut unrooted.lease());
    let look: Look = themes.look();
    let st = unrooted.lease().insert_state(|cx| ToneState {
        chip: cx.local(ChipValue::new(0, Tone::Plain)),
        led: cx.local(Tone::Plain),
    });
    let mut phases = unrooted.root(themes.root(ToneView {
        st,
        style: chip_style,
    }));

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let chip_node = find_nodes(&phases, KIND_CHIP)[0];
    let led_node = find_nodes(&phases, KIND_LED)[0];

    let mut neutral_quads: Option<Vec<QuadRec>> = None;
    let mut seen_toned_quads: Vec<(Tone, Vec<QuadRec>)> = Vec::new();
    let mut seen_led_quads: Vec<(Tone, Vec<QuadRec>)> = Vec::new();

    for (step, tone) in Tone::ALL.into_iter().enumerate() {
        phases.lease().update(st, |s, m| {
            s.chip.set(m, ChipValue::new(0, tone));
            s.led.set(m, tone);
        });
        let v = step_frame(&mut phases, false, t0 + MS * (step as u32 + 1), &mut delta);
        assert_eq!(v.lane(BUILD), 0, "{name}/{tone:?}: 0 Build");
        assert_eq!(v.lane(MEASURE), 0, "{name}/{tone:?}: 0 Measure");
        assert_eq!(v.lane(PLACE), 0, "{name}/{tone:?}: 0 Place");
        if step > 0 {
            assert_eq!(v.lane(PAINT), 2, "{name}/{tone:?}: 1 chip + 1 led Paint");
        }

        let _ = step_frame(&mut phases, true, t0 + MS * (step as u32 + 1), &mut delta);
        let c_quads = quads_for(&delta, chip_node);
        let c_glyphs = glyphs_for(&delta, chip_node);
        let l_quads = quads_for(&delta, led_node);

        let finish = tone.finish();
        let chip_recipe = feel.recipe(Part::Chip, finish);
        let led_recipe = feel.recipe(Part::Led, finish);
        let expected_chip_quads =
            chip_recipe.look(State::Idle).layers.len() + led_recipe.look(State::Idle).layers.len();
        assert_eq!(
            c_quads.len(),
            expected_chip_quads,
            "{name}/{tone:?}: chip+led quad count must match {finish:?} recipe"
        );
        assert_eq!(
            l_quads.len(),
            led_recipe.look(State::Idle).layers.len(),
            "{name}/{tone:?}: standalone led quad count must match {finish:?} recipe"
        );

        assert_inline_led_rect(
            name,
            tone,
            node_box(&phases, chip_node),
            chip_recipe,
            led_recipe,
            &c_quads,
        );

        // Word ink rule (MT-D6 §7, RD:666): toned face uses recipe's ink;
        // Neutral face (`Plain`, `Muted`) uses `tone.ink()`.
        assert!(
            !c_glyphs.is_empty(),
            "{name}/{tone:?}: word must paint glyphs"
        );
        let expected_tok = chip_word_ink(tone, chip_recipe.look(State::Idle).ink);
        let expected_paint = look.paint(expected_tok).word();
        for g in &c_glyphs {
            assert_eq!(
                g.color(),
                expected_paint,
                "{name}/{tone:?}: glyph ink must resolve to {expected_tok:?}"
            );
        }
        if finish == Finish::Neutral {
            assert_ne!(
                expected_tok,
                chip_recipe.look(State::Idle).ink,
                "probe precondition: neutral recipe ink differs from tone.ink()"
            );
            if let Some(prev) = &neutral_quads {
                assert_eq!(
                    &c_quads, prev,
                    "{name}: Plain and Muted share Neutral face quads"
                );
            } else {
                neutral_quads = Some(c_quads.clone());
            }
        } else {
            assert_ne!(
                expected_tok,
                tone.ink(),
                "probe precondition: toned recipe ink differs from tone.ink()"
            );
            seen_toned_quads.push((tone, c_quads));
        }
        seen_led_quads.push((tone, l_quads));
    }

    let neutral = neutral_quads.expect("neutral recorded");
    assert_distinct_toned_quads(name, &neutral, &seen_toned_quads, &seen_led_quads);
    assert!(
        phases.next_paint_wake().is_none(),
        "{name}: steady LED must schedule 0 wakes"
    );
    assert!(
        phases.next_anim_deadline(t0).is_none(),
        "{name}: steady LED must schedule 0 anim deadlines"
    );
}

#[test]
fn chip_and_led_map_all_six_tones_to_finish_and_ink_under_both_probe_feels() {
    check_tone_mapping_under("PROBE_FEEL_A", &THEME_A, &PROBE_FEEL_A);
    check_tone_mapping_under("PROBE_FEEL_B", &THEME_B, &PROBE_FEEL_B);
}

// ---------------------------------------------------------------------------
// Test 3: Narrow tier on Chip shows Led only (0 glyphs, LED-only size)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct NarrowChipState {
        val: Local<ChipValue>,
        force_narrow: Local<bool>,
    }
}

#[derive(PartialEq)]
struct NarrowChipView {
    st: StateId<NarrowChipState>,
    style: StyleId,
    threshold: f32,
}

impl Component for NarrowChipView {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let narrow = *rd.local(&rd.state(self.st).force_narrow);
        ui.add(
            Chip::of(NarrowChipState::val(self.st), LINK_WORDS, self.style)
                .led(true)
                .narrow(narrow)
                .narrow_below(self.threshold),
        );
    }
}

#[test]
fn chip_narrow_tier_shows_led_only_with_zero_glyphs() {
    // Subcase A: explicit `.narrow(true)` -> `.narrow(false)`
    let (styles, _, _, chip_style) = make_styles();
    let mut unrooted = make_unrooted(300, 100, styles);
    let themes = THEME_A.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| NarrowChipState {
        val: cx.local(ChipValue::new(2, Tone::Warning)),
        force_narrow: cx.local(false),
    });
    let mut phases = unrooted.root(themes.root(NarrowChipView {
        st,
        style: chip_style,
        threshold: 0.0,
    }));

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let chip = find_nodes(&phases, KIND_CHIP)[0];
    let wide_box = node_box(&phases, chip);
    assert!(
        !glyphs_for(&delta, chip).is_empty(),
        "wide chip must draw word glyphs"
    );

    phases
        .lease()
        .update(st, |s, m| s.force_narrow.set(m, true));
    let _ = step_frame(&mut phases, true, t0 + MS, &mut delta);
    let narrow_box = node_box(&phases, chip);
    assert_eq!(narrow_box[2], 8.0, "narrow chip width must equal Led min");
    assert_eq!(narrow_box[3], 8.0, "narrow chip height must equal Led min");
    assert!(narrow_box[2] < wide_box[2] - 40.0);
    assert_eq!(
        glyphs_for(&delta, chip).len(),
        0,
        "narrow tier must draw 0 glyphs"
    );
    let warn_led_quads = quads_for(&delta, chip);
    assert_eq!(
        warn_led_quads.len(),
        2,
        "narrow tier must draw Part::Led quads only"
    );

    // Tone update while narrow still repaints LED in new finish with 0 B/M/P and 0 glyphs.
    phases.lease().update(st, |s, m| {
        s.val.set(m, ChipValue::new(3, Tone::Negative));
    });
    let v = step_frame(&mut phases, false, t0 + MS * 2, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(v.lane(PAINT), 1);
    let neg_led_quads = quads_for(&delta, chip);
    assert_eq!(neg_led_quads.len(), 2);
    assert_ne!(neg_led_quads, warn_led_quads);
    assert_eq!(glyphs_for(&delta, chip).len(), 0);

    // Subcase B: responsive `.narrow_below(90.0)` via viewport resize 240 -> 70 -> 240
    let (styles2, _, _, chip_style2) = make_styles();
    let mut u2 = make_unrooted(240, 100, styles2);
    let t2 = THEME_A.install(&mut u2.lease());
    let st2 = u2.lease().insert_state(|cx| NarrowChipState {
        val: cx.local(ChipValue::new(1, Tone::Positive)),
        force_narrow: cx.local(false),
    });
    let mut p2 = u2.root(t2.root(NarrowChipView {
        st: st2,
        style: chip_style2,
        threshold: 90.0,
    }));
    let _ = step_frame(&mut p2, true, t0, &mut delta);
    let c2 = find_nodes(&p2, KIND_CHIP)[0];
    assert!(!glyphs_for(&delta, c2).is_empty());

    p2.set_viewport(70, 100, 1.0);
    let _ = step_frame(&mut p2, true, t0 + MS, &mut delta);
    assert_eq!(node_box(&p2, c2)[2], 8.0);
    assert_eq!(glyphs_for(&delta, c2).len(), 0);
    assert_eq!(quads_for(&delta, c2).len(), 2);

    p2.set_viewport(240, 100, 1.0);
    let _ = step_frame(&mut p2, true, t0 + MS * 2, &mut delta);
    assert!((node_box(&p2, c2)[2] - wide_box[2]).abs() < 1e-3);
    assert!(!glyphs_for(&delta, c2).is_empty());

    // Subcase C: automatic collapse when `.led(true)` is squeezed below slot width.
    p2.set_viewport(28, 100, 1.0);
    let _ = step_frame(&mut p2, true, t0 + MS * 3, &mut delta);
    assert_eq!(node_box(&p2, c2)[2], 8.0);
    assert_eq!(glyphs_for(&delta, c2).len(), 0);
}

// ---------------------------------------------------------------------------
// Test 4: Readout fixed height, dual values, blocker on row 1, chip row, 0 B/M/P
// ---------------------------------------------------------------------------

kui_core::state! {
    struct TicketReadoutState {
        head: Local<InlineText<32>>,
        finish: Local<Finish>,
        blocker: Local<Option<InlineText<32>>>,
        contract: Local<InlineText<32>>,
        cost: Local<InlineText<32>>,
        delta: Local<InlineText<32>>,
        fig_tone: Local<Tone>,
        chg_tone: Local<Tone>,
        status: Local<ChipValue>,
        refused: Local<Option<FrameInstant>>,
    }
}

#[derive(PartialEq)]
struct TicketReadoutView {
    st: StateId<TicketReadoutState>,
    head_style: StyleId,
    body_style: StyleId,
    chip_style: StyleId,
    fixed_rows: u8,
    populate_all: bool,
}

impl Component for TicketReadoutView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let base = Readout::new(self.fixed_rows, self.body_style)
            .head_of(TicketReadoutState::head(self.st), self.head_style)
            .finish_of(TicketReadoutState::finish(self.st))
            .blocker_of(TicketReadoutState::blocker(self.st))
            .refused(TicketReadoutState::refused(self.st), FLASH)
            .row(ReadoutRow::pair(
                "Contract",
                TicketReadoutState::contract(self.st),
            ))
            .row(
                ReadoutRow::values(
                    "Est. Cost",
                    TicketReadoutState::cost(self.st),
                    TicketReadoutState::delta(self.st),
                )
                .figure_tone(TicketReadoutState::fig_tone(self.st))
                .change_tone(TicketReadoutState::chg_tone(self.st)),
            )
            .row(ReadoutRow::chip(
                "Status",
                Chip::of(
                    TicketReadoutState::status(self.st),
                    ORDER_WORDS,
                    self.chip_style,
                )
                .led(true),
            ));
        if self.populate_all {
            ui.add(base.row(ReadoutRow::pair("Venue", Text::from("SIM"))));
        } else {
            ui.add(base);
        }
    }
}

fn make_readout_state(lease: &mut kui_core::phase::Lease<'_>) -> StateId<TicketReadoutState> {
    lease.insert_state(|cx| TicketReadoutState {
        head: cx.local(inline32("ORDER REVIEW")),
        finish: cx.local(Finish::Positive),
        blocker: cx.local(None),
        contract: cx.local(inline32("AAPL 250C")),
        cost: cx.local(inline32("$4,520.00")),
        delta: cx.local(inline32("+1.25%")),
        fig_tone: cx.local(Tone::Plain),
        chg_tone: cx.local(Tone::Positive),
        status: cx.local(ChipValue::new(0, Tone::Warning)),
        refused: cx.local(None),
    })
}

fn check_readout_reserved_row_counts(t0: Instant, init_h: f32, delta: &mut FrameDelta) {
    for (fixed_rows, populate_all, expect_equal) in [(4, true, true), (2, false, false)] {
        let (s2, h2, b2, c2) = make_styles();
        let mut u2 = make_unrooted(340, 400, s2);
        let t2 = THEME_A.install(&mut u2.lease());
        let st2 = make_readout_state(&mut u2.lease());
        let mut p2 = u2.root(t2.root(TicketReadoutView {
            st: st2,
            head_style: h2,
            body_style: b2,
            chip_style: c2,
            fixed_rows,
            populate_all,
        }));
        let _ = step_frame(&mut p2, true, t0, delta);
        let r2 = find_nodes(&p2, KIND_READOUT)[0];
        let h = node_box(&p2, r2)[3];
        if expect_equal {
            assert!(
                (h - init_h).abs() < 1e-3,
                "4-row readout with 3 populated rows ({init_h}) must match 4 populated rows ({h})"
            );
        } else {
            assert!(
                init_h > h + 10.0,
                "4-row readout ({init_h}) must be taller than 3-row readout ({h})"
            );
        }
    }
}

#[test]
fn readout_reserves_fixed_height_and_updates_rows_paint_only() {
    let (styles, head_style, body_style, chip_style) = make_styles();
    let mut unrooted = make_unrooted(340, 400, styles);
    let themes = THEME_A.install(&mut unrooted.lease());
    let look = themes.look();
    let st = make_readout_state(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(TicketReadoutView {
        st,
        head_style,
        body_style,
        chip_style,
        fixed_rows: 4,
        populate_all: false,
    }));

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let readout_node = find_nodes(&phases, KIND_READOUT)[0];
    let row_nodes = find_nodes(&phases, KIND_READOUT_ROW);
    let chip_node = find_nodes(&phases, KIND_CHIP)[0];
    assert_eq!(row_nodes.len(), 2, "2 text rows + 1 chip row");
    let init_readout_box = node_box(&phases, readout_node);
    let init_row0_box = node_box(&phases, row_nodes[0]);
    let init_row1_box = node_box(&phases, row_nodes[1]);

    check_readout_reserved_row_counts(t0, init_readout_box[3], &mut delta);

    let mut step_n = 1_u32;
    let assert_paint_only =
        |phases: &mut Phases, delta: &mut FrameDelta, step_n: &mut u32, what: &str| {
            let v = step_frame(phases, false, t0 + MS * *step_n, delta);
            *step_n += 1;
            assert_eq!(v.lane(BUILD), 0, "{what}: 0 Build");
            assert_eq!(v.lane(MEASURE), 0, "{what}: 0 Measure");
            assert_eq!(v.lane(PLACE), 0, "{what}: 0 Place");
            assert_eq!(v.lane(PROPS), 0, "{what}: 0 Props");
            assert_eq!(v.lane(PAINT), 1, "{what}: strictly 1 Paint");
            assert_eq!(
                node_box(phases, readout_node),
                init_readout_box,
                "{what}: readout box must stay invariant"
            );
            assert_eq!(
                node_box(phases, row_nodes[0]),
                init_row0_box,
                "{what}: row 0 box must stay invariant"
            );
            assert_eq!(
                node_box(phases, row_nodes[1]),
                init_row1_box,
                "{what}: row 1 box must stay invariant"
            );
        };

    phases
        .lease()
        .update(st, |s, m| s.cost.set(m, inline32("")));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "empty cost");

    phases
        .lease()
        .update(st, |s, m| s.cost.set(m, inline32("$123,456.78")));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "long cost");

    phases
        .lease()
        .update(st, |s, m| s.delta.set(m, inline32("-14.50%")));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "change delta");

    phases
        .lease()
        .update(st, |s, m| s.chg_tone.set(m, Tone::Negative));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "change tone");

    phases
        .lease()
        .update(st, |s, m| s.head.set(m, inline32("")));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "empty head");

    phases
        .lease()
        .update(st, |s, m| s.head.set(m, inline32("CONFIRM SELL")));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "new head");

    phases.lease().update(st, |s, m| {
        s.status.set(m, ChipValue::new(1, Tone::Positive));
    });
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "outcome chip");

    phases
        .lease()
        .update(st, |s, m| s.finish.set(m, Finish::Negative));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "readout finish");

    let _ = step_frame(&mut phases, true, t0 + MS * step_n, &mut delta);
    step_n += 1;
    let row0_normal_glyphs = glyphs_for(&delta, row_nodes[0]);
    assert!(!row0_normal_glyphs.is_empty());

    phases.lease().update(st, |s, m| {
        s.blocker.set(m, Some(inline32("BUYING POWER EXCEEDED")));
    });
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "blocker activate");
    let row0_blocker_glyphs = glyphs_for(&delta, row_nodes[0]);
    assert!(!row0_blocker_glyphs.is_empty());
    assert_ne!(
        row0_blocker_glyphs, row0_normal_glyphs,
        "blocker must replace row 1's normal glyphs"
    );
    let danger_paint = look.paint(Tone::Negative.ink()).word();
    for g in &row0_blocker_glyphs {
        assert_eq!(
            g.color(),
            danger_paint,
            "default blocker ink must be Tone::Negative (Token::Danger)"
        );
    }

    phases.lease().update(st, |s, m| s.blocker.set(m, None));
    assert_paint_only(&mut phases, &mut delta, &mut step_n, "blocker clear");
    let row0_restored = glyphs_for(&delta, row_nodes[0]);
    assert_eq!(row0_restored, row0_normal_glyphs);

    assert!(node_box(&phases, chip_node)[2] > 20.0);
}

// ---------------------------------------------------------------------------
// Test 5: Blocker on a row-1 Chip row suppresses chip in Paint only
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ChipRowBlockerState {
        blocker: Local<Option<InlineText<32>>>,
        status: Local<ChipValue>,
    }
}

#[derive(PartialEq)]
struct ChipRowBlockerView {
    st: StateId<ChipRowBlockerState>,
    body_style: StyleId,
    chip_style: StyleId,
}

impl Component for ChipRowBlockerView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(
            Readout::new(2, self.body_style)
                .blocker_of(ChipRowBlockerState::blocker(self.st))
                .row(ReadoutRow::chip(
                    "Status",
                    Chip::of(
                        ChipRowBlockerState::status(self.st),
                        ORDER_WORDS,
                        self.chip_style,
                    )
                    .led(true),
                )),
        );
    }
}

#[test]
fn readout_blocker_on_chip_row_hides_chip_in_paint_only() {
    let (styles, _, body_style, chip_style) = make_styles();
    let mut unrooted = make_unrooted(320, 200, styles);
    let themes = THEME_A.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| ChipRowBlockerState {
        blocker: cx.local(None),
        status: cx.local(ChipValue::new(1, Tone::Positive)),
    });
    let mut phases = unrooted.root(themes.root(ChipRowBlockerView {
        st,
        body_style,
        chip_style,
    }));

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let readout = find_nodes(&phases, KIND_READOUT)[0];
    let chip = find_nodes(&phases, KIND_CHIP)[0];
    let h0 = node_box(&phases, readout)[3];
    assert!(!quads_for(&delta, chip).is_empty());

    phases.lease().update(st, |s, m| {
        s.blocker.set(m, Some(inline32("SESSION CLOSED")));
    });
    let v = step_frame(&mut phases, false, t0 + MS, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert_eq!(node_box(&phases, readout)[3], h0);
    assert_eq!(
        quads_for(&delta, chip).len(),
        0,
        "row-1 chip must hide while blocker is active"
    );

    phases.lease().update(st, |s, m| s.blocker.set(m, None));
    let v = step_frame(&mut phases, false, t0 + MS * 2, &mut delta);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(v.lane(MEASURE), 0);
    assert_eq!(v.lane(PLACE), 0);
    assert!(!quads_for(&delta, chip).is_empty());
}

// ---------------------------------------------------------------------------
// Test 6: Readout refusal shows & clears (1 Paint on, 1 off, 0 B/M/P) under
// PROBE_FEEL_A, PROBE_FEEL_B, raw probe::FEEL, all finishes, and MotionMode::Off
// ---------------------------------------------------------------------------

fn check_readout_refusal(label: &str, theme: &Theme, finish: Finish, motion: MotionMode) {
    let (styles, head_style, body_style, chip_style) = make_styles();
    let mut unrooted = make_unrooted(340, 300, styles);
    let themes = theme.install(&mut unrooted.lease());
    let st = make_readout_state(&mut unrooted.lease());
    unrooted.lease().update(st, |s, m| s.finish.set(m, finish));
    let mut phases = unrooted.root(themes.root(TicketReadoutView {
        st,
        head_style,
        body_style,
        chip_style,
        fixed_rows: 3,
        populate_all: false,
    }));
    phases.set_motion_mode(motion);

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let readout = find_nodes(&phases, KIND_READOUT)[0];
    let idle_box = node_box(&phases, readout);
    let idle_quads = quads_for(&delta, readout);
    assert!(!idle_quads.is_empty(), "{label}: idle quads non-empty");
    assert!(
        phases.next_paint_wake().is_none(),
        "{label}: idle has no wake"
    );

    let stats_before = phases.paint_stats();

    let t1 = t0 + MS * 10;
    let fi1 = FrameInstant::from_input(t1);
    phases.lease().update(st, |s, m| {
        refuse(&mut s.refused, m, fi1);
    });
    let v_on = step_frame(&mut phases, false, t1, &mut delta);
    assert_eq!(v_on.lane(BUILD), 0, "{label}: refusal on 0 Build");
    assert_eq!(v_on.lane(MEASURE), 0, "{label}: refusal on 0 Measure");
    assert_eq!(v_on.lane(PLACE), 0, "{label}: refusal on 0 Place");
    assert_eq!(v_on.lane(PROPS), 0, "{label}: refusal on 0 Props");
    assert_eq!(v_on.lane(PAINT), 1, "{label}: refusal on strictly 1 Paint");
    assert_eq!(node_box(&phases, readout), idle_box);

    let refused_quads = quads_for(&delta, readout);
    assert_ne!(
        refused_quads, idle_quads,
        "{label}: refused Readout records must differ from Idle in {finish:?} under {motion:?}"
    );
    assert_eq!(
        phases.next_paint_wake(),
        Some(t1 + FLASH),
        "{label}: wake must be armed for refused_at + flash"
    );

    let v_mid = step_frame(&mut phases, false, t1 + FLASH / 2, &mut delta);
    assert_eq!(v_mid.lane(PAINT), 0, "{label}: mid-flash must run 0 Paint");
    assert_eq!(phases.next_paint_wake(), Some(t1 + FLASH));

    let v_off = step_frame(&mut phases, false, t1 + FLASH, &mut delta);
    assert_eq!(v_off.lane(BUILD), 0, "{label}: refusal off 0 Build");
    assert_eq!(v_off.lane(MEASURE), 0, "{label}: refusal off 0 Measure");
    assert_eq!(v_off.lane(PLACE), 0, "{label}: refusal off 0 Place");
    assert_eq!(v_off.lane(PROPS), 0, "{label}: refusal off 0 Props");
    assert_eq!(
        v_off.lane(PAINT),
        1,
        "{label}: refusal off strictly 1 Paint"
    );
    assert_eq!(
        quads_for(&delta, readout),
        idle_quads,
        "{label}: records must return to Idle after flash"
    );
    assert!(
        phases.next_paint_wake().is_none(),
        "{label}: wake must clear once flash expires"
    );

    let stats_after = phases.paint_stats();
    assert_eq!(stats_after.over_reserve - stats_before.over_reserve, 0);
    assert_eq!(stats_after.chunk_moves - stats_before.chunk_moves, 0);
}

#[test]
fn readout_refusal_shows_and_clears_under_probe_feels_and_motion_off() {
    let raw_theme = kui_widgets::probe::THEME;
    for (name, theme) in [
        ("PROBE_FEEL_A", &THEME_A),
        ("PROBE_FEEL_B", &THEME_B),
        ("RAW_PROBE", &raw_theme),
    ] {
        for finish in [Finish::Neutral, Finish::Positive, Finish::Negative] {
            for motion in [MotionMode::Full, MotionMode::Off] {
                check_readout_refusal(
                    &format!("{name}/{finish:?}/{motion:?}"),
                    theme,
                    finish,
                    motion,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Test 7: Incremental == fresh across feel switch, narrow tier, blocker, refusal
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ParityState {
        chip: Local<ChipValue>,
        led: Local<Tone>,
        narrow: Local<bool>,
        head: Local<InlineText<32>>,
        finish: Local<Finish>,
        blocker: Local<Option<InlineText<32>>>,
        cost: Local<InlineText<32>>,
        delta: Local<InlineText<32>>,
        refused: Local<Option<FrameInstant>>,
    }
}

#[derive(PartialEq)]
struct ParityView {
    st: StateId<ParityState>,
    head_style: StyleId,
    body_style: StyleId,
    chip_style: StyleId,
}

impl Component for ParityView {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let narrow = *rd.local(&rd.state(self.st).narrow);
        ui.column(Flex::column().gap(8.0), |ui| {
            ui.row(Flex::row().gap(6.0), |ui| {
                ui.add(
                    Chip::of(ParityState::chip(self.st), LINK_WORDS, self.chip_style)
                        .led(true)
                        .narrow(narrow),
                );
                ui.add(Led::of(ParityState::led(self.st)));
            });
            ui.add(
                Readout::new(3, self.body_style)
                    .head_of(ParityState::head(self.st), self.head_style)
                    .finish_of(ParityState::finish(self.st))
                    .blocker_of(ParityState::blocker(self.st))
                    .refused(ParityState::refused(self.st), FLASH)
                    .row(ReadoutRow::values(
                        "Est. Cost",
                        ParityState::cost(self.st),
                        ParityState::delta(self.st),
                    ))
                    .row(ReadoutRow::chip(
                        "Link",
                        Chip::of(ParityState::chip(self.st), LINK_WORDS, self.chip_style).led(true),
                    )),
            );
        });
    }
}

#[test]
fn chip_led_and_readout_incremental_equals_fresh_across_feel_and_state_changes() {
    let t0 = Instant::now();
    let t_refuse = t0 + MS * 20;
    let fi_refuse = FrameInstant::from_input(t_refuse);

    let (s1, h1, b1, c1) = make_styles();
    let mut u1 = make_unrooted(340, 300, s1);
    let themes1 = THEME_A.install(&mut u1.lease());
    let feel_b_id = themes1.add_feel(&mut u1.lease(), &PROBE_FEEL_B);
    let st1 = u1.lease().insert_state(|cx| ParityState {
        chip: cx.local(ChipValue::new(0, Tone::Positive)),
        led: cx.local(Tone::Positive),
        narrow: cx.local(false),
        head: cx.local(inline32("TICKET")),
        finish: cx.local(Finish::Neutral),
        blocker: cx.local(None),
        cost: cx.local(inline32("$100.00")),
        delta: cx.local(inline32("+0.10%")),
        refused: cx.local(None),
    });
    let mut inc = u1.root(themes1.root(ParityView {
        st: st1,
        head_style: h1,
        body_style: b1,
        chip_style: c1,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut inc, true, t0, &mut delta);

    themes1.set_feel(&mut inc.lease(), feel_b_id);
    inc.lease().update(st1, |s, m| {
        s.chip.set(m, ChipValue::new(3, Tone::Negative));
        s.led.set(m, Tone::Warning);
        s.narrow.set(m, true);
        s.finish.set(m, Finish::Negative);
        s.blocker.set(m, Some(inline32("MARGIN LOCK")));
        refuse(&mut s.refused, m, fi_refuse);
    });
    let _ = step_frame(&mut inc, false, t_refuse, &mut delta);
    assert!(
        inc.recheck_paint_at(fi_refuse).is_empty(),
        "incremental recheck_paint_at must be clean"
    );
    let inc_snap = snapshot_scene(&inc);

    let (s2, h2, b2, c2) = make_styles();
    let mut u2 = make_unrooted(340, 300, s2);
    let themes2 = THEME_B.install(&mut u2.lease());
    let st2 = u2.lease().insert_state(|cx| ParityState {
        chip: cx.local(ChipValue::new(3, Tone::Negative)),
        led: cx.local(Tone::Warning),
        narrow: cx.local(true),
        head: cx.local(inline32("TICKET")),
        finish: cx.local(Finish::Negative),
        blocker: cx.local(Some(inline32("MARGIN LOCK"))),
        cost: cx.local(inline32("$100.00")),
        delta: cx.local(inline32("+0.10%")),
        refused: cx.local(Some(fi_refuse)),
    });
    let mut fresh = u2.root(themes2.root(ParityView {
        st: st2,
        head_style: h2,
        body_style: b2,
        chip_style: c2,
    }));
    let _ = step_frame(&mut fresh, true, t_refuse, &mut delta);
    let fresh_snap = snapshot_scene(&fresh);

    assert_eq!(
        inc_snap, fresh_snap,
        "incremental feel/narrow/blocker/refusal scene must match fresh build bit-for-bit"
    );
}

// ---------------------------------------------------------------------------
// Test 8: Narrow-tier LED centered inside a larger box + HiDPI 2x collapse lockstep
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct SizedNarrowChipView {
    style: StyleId,
    box_w: f32,
    box_h: f32,
    narrow: bool,
}

impl Component for SizedNarrowChipView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.sized(SizedBox::fixed(Size::new(self.box_w, self.box_h)), |ui| {
            ui.add(
                Chip::of(ChipValue::new(2, Tone::Positive), LINK_WORDS, self.style)
                    .led(true)
                    .narrow(self.narrow),
            );
        });
    }
}

#[test]
fn chip_narrow_led_centered_in_larger_box_and_hidpi_collapse_lockstep() {
    // 1. Narrow-tier chip centered inside a larger tight box (24x20 > 8x8 Led min):
    //    LED face quad must sit at exact `[8.0, 6.0, 16.0, 14.0]`, never inverted!
    let (styles, _, _, chip_style) = make_styles();
    let mut unrooted = make_unrooted(100, 100, styles);
    let themes = THEME_A.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(SizedNarrowChipView {
        style: chip_style,
        box_w: 24.0,
        box_h: 20.0,
        narrow: true,
    }));
    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let chip = find_nodes(&phases, KIND_CHIP)[0];
    assert_eq!(node_box(&phases, chip), [0.0, 0.0, 24.0, 20.0]);
    assert_eq!(glyphs_for(&delta, chip).len(), 0);
    let quads = quads_for(&delta, chip);
    assert_eq!(quads.len(), 2, "narrow LED emits outer glow + face pip");
    let face = quads[1].rect;
    assert!(face[0] < face[2] && face[1] < face[3]);
    assert!(
        (face[0] - 8.0).abs() < 1e-3
            && (face[1] - 6.0).abs() < 1e-3
            && (face[2] - 16.0).abs() < 1e-3
            && (face[3] - 14.0).abs() < 1e-3,
        "narrow LED centered in 24x20 must have rect [8, 6, 16, 14], got {face:?}"
    );

    // 2. HiDPI 2.0x Measure/Paint lockstep: measure wide natural width `raw_w`
    //    at scale 2.0 for a single-line non-wrapping chip style, then place
    //    inside a tight box `raw_w - 0.5` (1 device px narrower at 2.0x, which
    //    previously split Measure vs Paint's 0.5 pt check).
    let make_single_line_styles = || {
        let mut s = DeclaredStyles::new();
        let cs = s.declare(
            &TextStyle::default()
                .font_size(11.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        (s, cs)
    };
    let (s_wide, cs_wide) = make_single_line_styles();
    let cfg_w = Config {
        text: Some(TextConfig::new(library(), s_wide)),
        ..Config::default()
    };
    let mut u_w = Phases::unrooted(cfg_w, || {}, |_| {});
    u_w.set_viewport(400, 100, 2.0);
    let t_w = THEME_A.install(&mut u_w.lease());
    let st_w = u_w.lease().insert_state(|cx| TwoChips {
        a: cx.local(ChipValue::new(0, Tone::Positive)),
        b: cx.local(ChipValue::new(0, Tone::Plain)),
    });
    let mut p_w = u_w.root(t_w.root(TwoChipsView {
        st: st_w,
        style: cs_wide,
    }));
    let _ = step_frame(&mut p_w, true, t0, &mut delta);
    let wide_w = node_box(&p_w, find_nodes(&p_w, KIND_CHIP)[0])[2];

    let tight_w = wide_w - 0.5;
    let (s_hi, cs_hi) = make_single_line_styles();
    let cfg_h = Config {
        text: Some(TextConfig::new(library(), s_hi)),
        ..Config::default()
    };
    let mut u_h = Phases::unrooted(cfg_h, || {}, |_| {});
    u_h.set_viewport(400, 100, 2.0);
    let t_h = THEME_A.install(&mut u_h.lease());
    let mut p_h = u_h.root(t_h.root(SizedNarrowChipView {
        style: cs_hi,
        box_w: tight_w,
        box_h: 24.0,
        narrow: false,
    }));
    let _ = step_frame(&mut p_h, true, t0, &mut delta);
    let hi_chip = find_nodes(&p_h, KIND_CHIP)[0];
    assert_eq!(
        glyphs_for(&delta, hi_chip).len(),
        0,
        "at 2.0x HiDPI, tight box 1 device px narrower than full slot must collapse in BOTH Measure and Paint"
    );
    let hi_quads = quads_for(&delta, hi_chip);
    assert_eq!(hi_quads.len(), 2, "collapsed HiDPI chip draws LED only");
    let hi_face = hi_quads[1].rect;
    let hi_left = 0.5 * (tight_w - 8.0);
    let hi_top = 0.5 * (24.0 - 8.0);
    assert!(
        (hi_face[0] - hi_left).abs() < 1e-3
            && (hi_face[1] - hi_top).abs() < 1e-3
            && ((hi_face[2] - hi_face[0]) - 8.0).abs() < 1e-3
            && ((hi_face[3] - hi_face[1]) - 8.0).abs() < 1e-3,
        "HiDPI collapsed LED rect {hi_face:?} must be centered 8x8"
    );
}
