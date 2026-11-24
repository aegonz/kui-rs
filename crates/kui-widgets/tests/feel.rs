//! No literal geometry: two probe feels, each with its own value in every
//! field the M1 interpreter draws (each corner's radius, the border's
//! width and colour, every shadow's offset, blur, spread and colour, the
//! face's colour, the ring's growth, width and colour, the layout's
//! insets and least size), and a recipe per finish.
//!
//! Every part, finish and state, with and without the ring, is drawn
//! through a swatch under both: its records must be exactly the active
//! probe's (built here from the recipe as the paint verbs document them),
//! and each must differ between the probes in every field the recipe
//! gives, so a field a widget ignores or overrides shows. The layout is
//! read through a key measured loose. Inner shadows draw nothing at M1;
//! the press and the motions are not drawn before S-anim, and the ink not
//! before W1a-3's labels: those fields stay untested here.

mod common;

use common::{H, Spec, Swatch, W, Window};
use kui_core::layout::{EdgeInsets, Size};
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
        Layer::Face(Fill::Gradient {
            angle: 10.0 * s + k,
            from: token(b, 2),
            to: token(b, 3),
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
            static RING_LAYERS: [Layer; 1] = [Layer::Ring {
                grow: $grow,
                width: $width,
                token: token($base + 9, 0),
            }];
            static RING: Recipe = super::ring_recipe(&RING_LAYERS, $base);
            pub static FEEL: Feel = Feel {
                name: stringify!($feel),
                recipes: [[&K0, &K1, &K2, &K3], [&RING; FINISHES]],
            };
            const _: () = assert!(FEEL.fits());
        }
    };
}

/// A probe's focus ring recipe over `layers`.
const fn ring_recipe(layers: &'static [Layer], base: usize) -> Recipe {
    let state = StateLook {
        border: Token::Clear,
        ink: token(base, 0),
        layers,
    };
    Recipe {
        radius: CornerRadii::ZERO,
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

fn theme(feel: &'static Feel) -> Theme {
    Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, feel)
}

/// Every swatch: each part's recipe in each finish and state, with the
/// ring and without.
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
    }
    out
}

/// What `recipe` draws in `state` over a box at `origin`, `ring` around
/// it, as the paint verbs document their records: the outer shadows
/// unsnapped, the ring a snapped clear quad bordered inward and recorded
/// before the face, the face snapped and bordered unless its border is
/// `Clear`; the inner shadows nothing at M1.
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
    let mut ring = ring;
    let ring_quads = |ring: &Recipe, out: &mut Vec<QuadRec>| {
        for layer in ring.look(State::Idle).layers {
            if let Layer::Ring { grow, width, token } = *layer {
                let r = CornerRadii {
                    top_left: radii.top_left + grow,
                    top_right: radii.top_right + grow,
                    bottom_right: radii.bottom_right + grow,
                    bottom_left: radii.bottom_left + grow,
                };
                let grown = [
                    rect[0] - grow,
                    rect[1] - grow,
                    rect[2] + grow,
                    rect[3] + grow,
                ];
                out.push(
                    QuadRec::new(grown, Paint::CLEAR, row)
                        .with_corner_radii(r)
                        .with_common_flags(flags::SNAP)
                        .with_border(look.paint(token), width),
                );
            }
        }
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
                if let Some(r) = ring.take() {
                    ring_quads(r, &mut out);
                }
                let Fill::Gradient { from, .. } = fill else {
                    panic!("the probes' faces are gradients")
                };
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
            _ => panic!("the probes draw no other layer"),
        }
    }
    out
}

/// Each swatch's records under `feel`, with what the probe says they are.
fn drawn(feel: &'static Feel) -> Vec<(Swatch, Vec<QuadRec>, Vec<QuadRec>)> {
    let list = swatches();
    let w = Window::new(theme(feel), &[], &list, 1.0);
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
    for feel in [&probe_a::FEEL, &probe_b::FEEL] {
        for (swatch, got, want) in drawn(feel) {
            assert_eq!(got, want, "{}: {swatch:?}", feel.name);
            let m1 = 2 + 1 + usize::from(swatch.ring);
            assert_eq!(got.len(), m1, "M1: two outer shadows, the face, the ring");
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
        let mut w = Window::new(theme(feel), &[], &[], 1.0);
        w.set_free(&[Spec::new(9), Spec::new(10).finish(Finish::Primary)]);
        for key in w.keys() {
            let [_, _, width, height] = w.phases.rect(key).expect("laid out");
            assert_eq!([width, height], size, "{}", feel.name);
        }
    }
}

/// The built-in feel fits its parts' caps; a feel over a cap, or whose
/// finishes differ in layout, does not.
#[test]
fn a_feel_over_a_cap_or_split_in_layout_is_refused() {
    assert!(Feel::RUBBER.fits());
    static SIX: [Layer; 6] = [Layer::Face(Fill::Flat(Token::Bg)); 6];
    static OVER: Recipe = with_layers(&SIX, &probe_a::LAYOUT);
    static OVER_FEEL: Feel = Feel {
        name: "over",
        recipes: [[&OVER; FINISHES], [&OVER; FINISHES]],
    };
    assert!(!OVER_FEEL.fits(), "six layers on a key");
    static ONE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bg))];
    static A: Recipe = with_layers(&ONE, &probe_a::LAYOUT);
    static B: Recipe = with_layers(&ONE, &probe_b::LAYOUT);
    static SPLIT: Feel = Feel {
        name: "split",
        recipes: [[&A, &B, &A, &A], [&A; FINISHES]],
    };
    assert!(!SPLIT.fits(), "finishes split in layout");
    static FIT: Feel = Feel {
        name: "fit",
        recipes: [[&A; FINISHES], [&A; FINISHES]],
    };
    assert!(FIT.fits(), "the control");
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
