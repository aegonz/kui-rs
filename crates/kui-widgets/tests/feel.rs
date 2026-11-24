//! No literal geometry: probe feels, each with its own value in every
//! field the interpreter draws today (each corner's radius, the border's
//! width and colour, every shadow's offset, blur, spread and colour, the
//! face's colour, flat or a gradient's first stop, the ring's growth,
//! width and colour, the layout's insets and least size), a recipe per
//! finish and a ring per finish.
//!
//! Every part, finish and state, with and without the ring, is drawn
//! through a swatch under each: its records must be exactly the active
//! probe's (built here from the recipe as the paint verbs document them),
//! and each must differ between two probes in every field the recipe
//! gives, so a field the interpreter ignores or overrides shows. The key
//! button is driven through its states under each probe and its records
//! checked the same way, so a field the widget changes shows too; its
//! layout is read through a key measured loose. Inner shadows, the press,
//! the motions and the ink are not drawn yet: those fields stay untested
//! here.

mod common;

use common::{H, Spec, Swatch, W, Window, down, leave, move_to, tab, up};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::NodeId;
use kui_core::paint::CornerRadii;
use kui_records::{Paint, QuadRec, QuadVariant, Record, RowIndex, flags};
use kui_widgets::feel::{
    Curve, FINISHES, Fill, Layer, Layout, MOTIONS, Press, STATES, Shade, StateLook, Sweep,
    Transition,
};
use kui_widgets::theme::ALL;
use kui_widgets::{Feel, Finish, Look, Palette, Part, Recipe, Root, Scheme, State, Theme, Token};

/// A probe's shadow: every field moved by `s` (quarter points, so f16
/// holds each exactly), its blur above 0.
const fn shade(s: f32, k: f32, token: Token) -> Shade {
    Shade {
        dx: s + k,
        dy: 2.0 * s - k,
        sigma: 0.5 + s.abs() + 0.25 * k.abs(),
        spread: s - 2.0 + 0.5 * k,
        token,
    }
}

/// A probe's token: the `n`th after `base`, never `Clear`.
const fn token(base: usize, n: usize) -> Token {
    ALL[(base + n) % ALL.len()]
}

/// A probe's layers in state `state`: two outer shadows, the face, two
/// inner shadows.
const fn look(s: f32, base: usize, state: usize) -> [Layer; 5] {
    let k = state as f32;
    let b = base + 7 * state;
    [
        Layer::Outer(shade(s, k, token(b, 0))),
        Layer::Outer(shade(-s, k + 1.0, token(b, 1))),
        Layer::Face(if state % 2 == 1 {
            Fill::Flat(token(b, 2))
        } else {
            Fill::Gradient {
                angle: 10.0 * s + k,
                from: token(b, 2),
                to: token(b, 3),
            }
        }),
        Layer::Inner(shade(s, -k, token(b, 4))),
        Layer::Inner(shade(-s, -k, token(b, 5))),
    ]
}

const fn looks(s: f32, base: usize) -> [[Layer; 5]; STATES] {
    [
        look(s, base, 0),
        look(s, base, 1),
        look(s, base, 2),
        look(s, base, 3),
        look(s, base, 4),
        look(s, base, 5),
    ]
}

const MOTION: [Transition; MOTIONS] = [Transition {
    ms: 77,
    curve: Curve::Ease,
    sweep: Sweep::Ink,
}; MOTIONS];

/// A probe's look in state `i`: its border `Clear` when `clear` marks
/// the state (a bit per state).
const fn state_look(
    base: usize,
    layers: &'static [[Layer; 5]; STATES],
    clear: u8,
    i: usize,
) -> StateLook {
    StateLook {
        border: if clear & (1 << i) != 0 {
            Token::Clear
        } else {
            token(base + 3, 11 * i)
        },
        ink: token(base + 5, i),
        layers: &layers[i],
    }
}

/// A probe's recipe of seed `s` over `layers`.
const fn recipe(
    s: f32,
    base: usize,
    layers: &'static [[Layer; 5]; STATES],
    layout: &'static Layout,
    clear: u8,
) -> Recipe {
    Recipe {
        radius: CornerRadii {
            top_left: 2.0 + s,
            top_right: 3.0 + s,
            bottom_right: 4.0 + s,
            bottom_left: 5.0 + s,
        },
        border_w: 0.5 + s,
        states: [
            state_look(base, layers, clear, 0),
            state_look(base, layers, clear, 1),
            state_look(base, layers, clear, 2),
            state_look(base, layers, clear, 3),
            state_look(base, layers, clear, 4),
            state_look(base, layers, clear, 5),
        ],
        layout,
        press: Press { scale: 0.9, dy: s },
        motion: MOTION,
    }
}

static RING_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

/// A feel named `name` whose key and focus ring recipes are `key` and
/// `ring`, by finish.
const fn table(
    name: &'static str,
    key: [&'static Recipe; FINISHES],
    ring: [&'static Recipe; FINISHES],
) -> Feel {
    let mut feel = Feel::RUBBER.derive(name);
    let mut f = 0;
    while f < FINISHES {
        feel = feel.with(Part::Key, Finish::ALL[f], key[f]).with(
            Part::FocusRing,
            Finish::ALL[f],
            ring[f],
        );
        f += 1;
    }
    feel
}

macro_rules! probe {
    ($feel:ident, $base:expr, $seeds:expr, $clear:expr, $layout:expr, $grow:expr, $width:expr) => {
        mod $feel {
            use super::*;

            pub static LAYOUT: Layout = $layout;
            static L0: [[Layer; 5]; STATES] = looks($seeds[0], $base);
            static L1: [[Layer; 5]; STATES] = looks($seeds[1], $base + 20);
            static L2: [[Layer; 5]; STATES] = looks($seeds[2], $base + 40);
            static L3: [[Layer; 5]; STATES] = looks($seeds[3], $base + 60);
            static K0: Recipe = recipe($seeds[0], $base, &L0, &LAYOUT, $clear);
            static K1: Recipe = recipe($seeds[1], $base + 20, &L1, &LAYOUT, $clear);
            static K2: Recipe = recipe($seeds[2], $base + 40, &L2, &LAYOUT, $clear);
            static K3: Recipe = recipe($seeds[3], $base + 60, &L3, &LAYOUT, $clear);
            static R0: [Layer; 1] = super::ring($grow, $width, $base + 9, 0);
            static R1: [Layer; 1] = super::ring($grow, $width, $base + 9, 1);
            static R2: [Layer; 1] = super::ring($grow, $width, $base + 9, 2);
            static R3: [Layer; 1] = super::ring($grow, $width, $base + 9, 3);
            static G0: Recipe = super::ring_recipe(&R0, $seeds[0], $base);
            static G1: Recipe = super::ring_recipe(&R1, $seeds[1], $base + 1);
            static G2: Recipe = super::ring_recipe(&R2, $seeds[2], $base + 2);
            static G3: Recipe = super::ring_recipe(&R3, $seeds[3], $base + 3);
            pub static FEEL: Feel = super::table(
                stringify!($feel),
                [&K0, &K1, &K2, &K3],
                [&G0, &G1, &G2, &G3],
            );
            const _: () = assert!(FEEL.fits());
        }
    };
}

/// A probe's ring for finish `f`: its growth, width and colour moved by
/// the finish.
const fn ring(grow: f32, width: f32, base: usize, f: usize) -> [Layer; 1] {
    let f32_f = f as f32;
    [Layer::Ring {
        grow: grow + 0.25 * f32_f,
        width: width + 0.25 * f32_f,
        token: token(base, 3 * f),
    }]
}

/// A probe's focus ring recipe over `layers`, its own corners moved by
/// `s` (drawn when the ring is drawn as a part of its own).
const fn ring_recipe(layers: &'static [Layer], s: f32, base: usize) -> Recipe {
    let state = StateLook {
        border: Token::Clear,
        ink: token(base, 0),
        layers,
    };
    Recipe {
        radius: CornerRadii {
            top_left: 1.0 + s,
            top_right: 1.5 + s,
            bottom_right: 2.0 + s,
            bottom_left: 2.5 + s,
        },
        border_w: 0.0,
        states: [state; STATES],
        layout: &RING_LAYOUT,
        press: Press::NONE,
        motion: MOTION,
    }
}

probe!(
    probe_a,
    0,
    [1.0, 1.25, 1.5, 1.75],
    0,
    Layout {
        insets: EdgeInsets {
            top: 1.0,
            right: 2.0,
            bottom: 3.0,
            left: 4.0,
        },
        min: Size::new(50.0, 33.0),
    },
    3.0,
    1.5
);

probe!(
    probe_b,
    30,
    [3.0, 3.25, 3.5, 3.75],
    0b10_1010,
    Layout {
        insets: EdgeInsets {
            top: 11.0,
            right: 12.0,
            bottom: 13.0,
            left: 14.0,
        },
        min: Size::new(10.0, 10.0),
    },
    5.0,
    2.5
);

// Probe C: rings that reach into the part (wider than they grow), drawn
// after the part's layers so the face does not hide them.
probe!(
    probe_c,
    60,
    [2.0, 2.25, 2.5, 2.75],
    0b01_0101,
    Layout {
        insets: EdgeInsets {
            top: 5.0,
            right: 6.0,
            bottom: 7.0,
            left: 8.0,
        },
        min: Size::new(20.0, 20.0),
    },
    0.5,
    2.0
);

fn theme(feel: &'static Feel) -> Theme {
    Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, feel)
}

/// Every swatch: the key's recipe in each finish and state, with the
/// ring and without, and each finish's ring drawn as a part of its own.
fn swatches() -> Vec<Swatch> {
    let mut out = Vec::new();
    for finish in Finish::ALL {
        for state in State::ALL {
            for ring in [false, true] {
                out.push(Swatch {
                    part: Part::Key,
                    finish,
                    state,
                    ring,
                });
            }
        }
        out.push(Swatch {
            part: Part::FocusRing,
            finish,
            state: State::Idle,
            ring: false,
        });
    }
    out
}

/// The ring quad `width` wide whose outer edge is `grow` outside `rect`,
/// its rounded corners grown and its square ones kept.
fn ring_quad(
    look: Look,
    rect: [f32; 4],
    radii: CornerRadii,
    (grow, width, token): (f32, f32, Token),
    row: RowIndex,
) -> QuadRec {
    let round = |r: f32| if r > 0.0 { r + grow } else { 0.0 };
    let r = CornerRadii {
        top_left: round(radii.top_left),
        top_right: round(radii.top_right),
        bottom_right: round(radii.bottom_right),
        bottom_left: round(radii.bottom_left),
    };
    let grown = [
        rect[0] - grow,
        rect[1] - grow,
        rect[2] + grow,
        rect[3] + grow,
    ];
    QuadRec::new(grown, Paint::CLEAR, row)
        .with_corner_radii(r)
        .with_common_flags(flags::SNAP)
        .with_border(look.paint(token), width)
}

/// What `recipe` draws in `state` over a box at `origin`, `ring` around
/// it, as the paint verbs document their records: the outer shadows
/// unsnapped, the ring a snapped clear quad bordered inward and recorded
/// before the face when it lies outside the box (else after every layer),
/// the face snapped, flat at its first stop and bordered unless its
/// border is `Clear`; the inner shadows nothing yet.
fn expected(
    look: Look,
    recipe: &Recipe,
    state: State,
    ring: Option<&Recipe>,
    [x, y]: [f32; 2],
    row: RowIndex,
) -> Vec<QuadRec> {
    let rect = [x, y, x + W, y + H];
    let radii = recipe.radius;
    let st = recipe.look(state);
    let mut out = Vec::new();
    let ring_quads = |ring: &Recipe, out: &mut Vec<QuadRec>| {
        for layer in ring.look(State::Idle).layers {
            if let Layer::Ring { grow, width, token } = *layer {
                out.push(ring_quad(look, rect, radii, (grow, width, token), row));
            }
        }
    };
    let outside = |ring: &Recipe| {
        ring.look(State::Idle)
            .layers
            .iter()
            .all(|l| matches!(*l, Layer::Ring { grow, width, .. } if width <= grow))
    };
    let (mut under, over) = match ring {
        Some(r) if outside(r) => (Some(r), None),
        r => (None, r),
    };
    for layer in st.layers {
        match *layer {
            Layer::Outer(s) => {
                let moved = [
                    rect[0] + s.dx,
                    rect[1] + s.dy,
                    rect[2] + s.dx,
                    rect[3] + s.dy,
                ];
                out.push(
                    QuadRec::shadow(moved, look.paint(s.token), s.sigma, s.spread, row)
                        .with_corner_radii(radii),
                );
            }
            Layer::Face(fill) => {
                if let Some(r) = under.take() {
                    ring_quads(r, &mut out);
                }
                let (Fill::Flat(from) | Fill::Gradient { from, .. }) = fill;
                let face = QuadRec::new(rect, look.paint(from), row)
                    .with_corner_radii(radii)
                    .with_common_flags(flags::SNAP);
                out.push(if st.border == Token::Clear {
                    face
                } else {
                    face.with_border(look.paint(st.border), recipe.border_w)
                });
            }
            Layer::Inner(_) => {}
            Layer::Ring { grow, width, token } => {
                out.push(ring_quad(look, rect, radii, (grow, width, token), row));
            }
            _ => panic!("the probes draw no other layer"),
        }
    }
    if let Some(r) = under.or(over) {
        ring_quads(r, &mut out);
    }
    out
}

/// Each swatch's records under `feel`, with what the probe says they are.
fn drawn(feel: &'static Feel) -> Vec<(Swatch, Vec<QuadRec>, Vec<QuadRec>)> {
    let list = swatches();
    let w = Window::new(&theme(feel), &[], &list, 1.0);
    let look = w
        .phases
        .body::<Root<common::Screen>>(w.phases.root())
        .expect("the root")
        .look();
    let nodes = w.swatches();
    assert_eq!(nodes.len(), list.len());
    list.iter()
        .zip(nodes)
        .map(|(&swatch, node)| {
            let got = w.quads(node);
            let row = RowIndex::new(got.first().map_or(0, Record::row)).expect("a row");
            let [x0, y0, _, _] = w.bounds(node);
            let recipe = feel.recipe(swatch.part, swatch.finish);
            let ring = swatch
                .ring
                .then(|| feel.recipe(Part::FocusRing, swatch.finish));
            let want = expected(look, recipe, swatch.state, ring, [x0, y0], row);
            (swatch, got, want)
        })
        .collect()
}

/// Every record is the active probe's, under both probes.
#[test]
fn every_record_is_the_probes() {
    for feel in [&probe_a::FEEL, &probe_b::FEEL, &probe_c::FEEL] {
        for (swatch, got, want) in drawn(feel) {
            assert_eq!(got, want, "{}: {swatch:?}", feel.name);
            let drawn_now = match swatch.part {
                Part::Key => 2 + 1 + usize::from(swatch.ring),
                Part::FocusRing => 1,
            };
            assert_eq!(
                got.len(),
                drawn_now,
                "two outer shadows, the face, the ring"
            );
        }
    }
}

/// Each finish's key button, driven through its states under `feel`:
/// what it is, its records, and what the probe says they are.
fn keys_drawn(feel: &'static Feel) -> Vec<(String, Vec<QuadRec>, Vec<QuadRec>)> {
    // An enabled and a disabled key per finish.
    let specs: Vec<Spec> = (0..FINISHES)
        .flat_map(|f| {
            let finish = Finish::ALL[f];
            [
                Spec::new(2 * f as u32).finish(finish),
                Spec::new(2 * f as u32 + 1).finish(finish).enabled(false),
            ]
        })
        .collect();
    let mut w = Window::new(&theme(feel), &specs, &[], 1.0);
    let keys = w.keys();
    let mut out = Vec::new();
    let mut check = |w: &Window, key: NodeId, f: usize, state: State, ring: bool| {
        let finish = Finish::ALL[f];
        let got = w.quads(key);
        let row = RowIndex::new(got.first().map_or(0, Record::row)).expect("a row");
        let [x0, y0, _, _] = w.bounds(key);
        let look = w
            .phases
            .body::<Root<common::Screen>>(w.phases.root())
            .expect("the root")
            .look();
        let recipe = feel.recipe(Part::Key, finish);
        let ring = ring.then(|| feel.recipe(Part::FocusRing, finish));
        let want = expected(look, recipe, state, ring, [x0, y0], row);
        let what = format!("{} {finish:?} {state:?} ring {}", feel.name, ring.is_some());
        out.push((what, got, want));
    };
    for f in 0..FINISHES {
        check(&w, keys[2 * f], f, State::Idle, false);
        check(&w, keys[2 * f + 1], f, State::Disabled, false);
    }
    for f in 0..FINISHES {
        let key = keys[2 * f];
        let at = w.at(key, 0.5, 0.5);
        w.send(&[move_to(at)]);
        check(&w, key, f, State::Hover, false);
        w.send(&[down(at)]);
        check(&w, key, f, State::Pressed, false);
        w.send(&[up(at)]);
    }
    w.send(&[leave()]);
    w.phases.lease().focus(None);
    w.frame();
    for f in 0..FINISHES {
        w.send(&tab());
        let key = keys[2 * f];
        assert_eq!(w.phases.focused(), Some(key), "Tab skips the disabled keys");
        check(&w, key, f, State::Idle, true);
    }
    out
}

/// The key button draws exactly the active probe's records in every
/// finish and in each state it reaches (idle, hover, pressed, disabled,
/// the ring): a field the widget changes, or a ring of another finish,
/// shows here.
#[test]
fn every_key_record_is_the_probes() {
    for feel in [&probe_a::FEEL, &probe_b::FEEL, &probe_c::FEEL] {
        let drawn = keys_drawn(feel);
        assert_eq!(drawn.len(), 5 * FINISHES);
        for (what, got, want) in drawn {
            assert_eq!(got, want, "{what}");
        }
    }
}

/// Each record differs between the probes in every field the recipe
/// gives it: a widget that ignores or overrides a field shows here.
#[test]
fn every_field_moves_the_records() {
    let (a, b) = (drawn(&probe_a::FEEL), drawn(&probe_b::FEEL));
    for ((swatch, a, _), (_, b, _)) in a.iter().zip(&b) {
        assert_eq!(a.len(), b.len(), "{swatch:?}");
        for (i, (qa, qb)) in a.iter().zip(b).enumerate() {
            let what = format!("{swatch:?} record {i}");
            let ra = qa.radii_f32();
            let rb = qb.radii_f32();
            assert!(
                (0..4).all(|c| ra[c] != rb[c]),
                "{what}: radii {ra:?} {rb:?}"
            );
            match qa.variant() {
                Some(QuadVariant::Shadow) => {
                    assert!((0..4).all(|c| qa.rect[c] != qb.rect[c]), "{what}: offset");
                    let (sa, sb) = (qa.aux & 0xffff, qb.aux & 0xffff);
                    assert_ne!(sa, sb, "{what}: sigma");
                    assert_ne!(qa.aux >> 16, qb.aux >> 16, "{what}: spread");
                    assert_ne!(qa.fill(), qb.fill(), "{what}: colour");
                }
                Some(QuadVariant::Rect) if qa.fill_paint() == Some(Paint::CLEAR) => {
                    assert!(
                        (0..4).all(|c| qa.rect[c] != qb.rect[c]),
                        "{what}: ring growth"
                    );
                    assert_ne!(qa.border_w, qb.border_w, "{what}: ring width");
                    assert_ne!(qa.border(), qb.border(), "{what}: ring colour");
                }
                Some(QuadVariant::Rect) => {
                    assert_ne!(qa.fill(), qb.fill(), "{what}: face colour");
                    if qa.border_w > 0.0 && qb.border_w > 0.0 {
                        // Both bordered: the colour and the width move.
                        assert_ne!(qa.border(), qb.border(), "{what}: border colour");
                        assert_ne!(qa.border_w, qb.border_w, "{what}: border width");
                    }
                    assert!(
                        qa.border() != qb.border() || qa.border_w != qb.border_w,
                        "{what}: border"
                    );
                }
                None => panic!("{what}: a reserved variant"),
            }
        }
    }
}

/// The layout is the active probe's: a key measured loose is its least
/// size (probe A) or its insets around nothing (probe B), by each axis.
#[test]
fn the_layout_is_the_probes() {
    for (feel, size) in [
        (&probe_a::FEEL, [50.0, 33.0]),
        (&probe_b::FEEL, [14.0 + 12.0, 11.0 + 13.0]),
    ] {
        let mut w = Window::new(&theme(feel), &[], &[], 1.0);
        w.set_free(&[Spec::new(9), Spec::new(10).finish(Finish::Primary)]);
        for key in w.keys() {
            let [_, _, width, height] = w.phases.rect(key).expect("laid out");
            assert_eq!([width, height], size, "{}", feel.name);
        }
    }
}

static ONE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bg))];
static SIX: [Layer; 6] = [Layer::Face(Fill::Flat(Token::Bg)); 6];
static RING_ONE: [Layer; 1] = [Layer::Ring {
    grow: 2.0,
    width: 1.0,
    token: Token::Accent,
}];
static RING_TWO: [Layer; 2] = [RING_ONE[0]; 2];
static A: Recipe = with_layers(&ONE, &probe_a::LAYOUT);
static B: Recipe = with_layers(&ONE, &probe_b::LAYOUT);
static OVER: Recipe = with_layers(&SIX, &probe_a::LAYOUT);
static R1: Recipe = with_layers(&RING_ONE, &RING_LAYOUT);
static R2: Recipe = with_layers(&RING_TWO, &RING_LAYOUT);
/// A face in a ring's layout: within the ring's cap and layout, so only
/// its layer kind is wrong.
static FACE: Recipe = with_layers(&ONE, &RING_LAYOUT);
static FIT: Feel = table("fit", [&A; FINISHES], [&R1; FINISHES]);
static KEY_OVER: Feel = table("key over", [&A, &A, &OVER, &A], [&R1; FINISHES]);
static RING_OVER: Feel = table("ring over", [&A; FINISHES], [&R1, &R2, &R1, &R1]);
static SPLIT: Feel = table("split", [&A, &B, &A, &A], [&R1; FINISHES]);
static FACE_RING: Feel = table("face ring", [&A; FINISHES], [&R1, &R1, &R1, &FACE]);

/// A derived feel keeps its base's recipes, each at the same address,
/// but the ones it names: `with` one finish of a part, `part` every
/// finish; and its own name.
#[test]
fn a_derived_feel_keeps_its_base_but_what_it_names() {
    static ONE_KEY: Feel = Feel::RUBBER
        .derive("one key")
        .with(Part::Key, Finish::Primary, &A);
    static RINGS: Feel = Feel::RUBBER.derive("rings").part(Part::FocusRing, &R1);
    let (base, a, r1): (&Feel, &Recipe, &Recipe) = (Feel::RUBBER, &A, &R1);
    assert_eq!((ONE_KEY.name, RINGS.name), ("one key", "rings"));
    for part in Part::ALL {
        for finish in Finish::ALL {
            let (b, k, r) = (
                base.recipe(part, finish),
                ONE_KEY.recipe(part, finish),
                RINGS.recipe(part, finish),
            );
            let named = (part, finish) == (Part::Key, Finish::Primary);
            assert!(
                std::ptr::eq(k, if named { a } else { b }),
                "{part:?} {finish:?}"
            );
            let ring = part == Part::FocusRing;
            assert!(
                std::ptr::eq(r, if ring { r1 } else { b }),
                "{part:?} {finish:?}"
            );
        }
    }
    assert!(
        !std::ptr::eq(base.recipe(Part::Key, Finish::Primary), a),
        "the control: the base's own differs"
    );
}

/// The built-in feel fits; a feel with a key or a ring over its part's
/// cap, a part whose finishes differ in layout, or a ring recipe that
/// draws something other than a ring does not.
#[test]
fn a_feel_over_a_cap_split_in_layout_or_with_a_face_for_a_ring_is_refused() {
    assert!(Feel::RUBBER.fits());
    assert!(FIT.fits(), "the control");
    assert!(!KEY_OVER.fits(), "six layers on a key");
    assert!(!RING_OVER.fits(), "two rings on a focus ring");
    assert!(!SPLIT.fits(), "finishes split in layout");
    assert!(!FACE_RING.fits(), "a face on a focus ring");
}

/// Installing a feel that does not fit stops: its widgets would draw past
/// their reserves on the frame path.
#[test]
#[should_panic(expected = "draws past a part's cap")]
fn installing_a_feel_that_does_not_fit_stops() {
    let _ = Window::new(&theme(&KEY_OVER), &[Spec::new(0)], &[], 1.0);
}

/// The control: the fitting feel installs and draws.
#[test]
fn installing_a_feel_that_fits_draws() {
    let w = Window::new(&theme(&FIT), &[Spec::new(0)], &[], 1.0);
    assert_eq!(w.quads(w.keys()[0]).len(), 1);
}

static SQUARE: Recipe = Recipe {
    radius: CornerRadii {
        top_left: 0.0,
        top_right: 4.0,
        bottom_right: 0.0,
        bottom_left: 6.0,
    },
    ..with_layers(&ONE, &probe_a::LAYOUT)
};
static SQUARE_FEEL: Feel = table("square", [&SQUARE; FINISHES], [&R1; FINISHES]);

/// A ring grows a part's rounded corners and keeps its square ones
/// square, as CSS's outline and the quad shader's spread do.
#[test]
fn a_ring_keeps_square_corners_square() {
    let swatch = Swatch {
        part: Part::Key,
        finish: Finish::Neutral,
        state: State::Idle,
        ring: true,
    };
    let w = Window::new(&theme(&SQUARE_FEEL), &[], &[swatch], 1.0);
    let node = w.swatches()[0];
    let got = w.quads(node);
    assert_eq!(got.len(), 2, "the ring, then the face");
    let ring = got[0].radii_f32();
    assert_eq!(
        [ring[0], ring[2]],
        [0.0, 0.0],
        "the square corners: {ring:?}"
    );
    assert!(
        ring[1] > 4.0 && ring[3] > 6.0,
        "the rounded ones grew: {ring:?}"
    );
}

const fn with_layers(layers: &'static [Layer], layout: &'static Layout) -> Recipe {
    let state = StateLook {
        border: Token::Clear,
        ink: Token::Text,
        layers,
    };
    Recipe {
        radius: CornerRadii::ZERO,
        border_w: 0.0,
        states: [state; STATES],
        layout,
        press: Press::NONE,
        motion: MOTION,
    }
}
