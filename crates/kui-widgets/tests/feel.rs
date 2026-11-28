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
    Corners, Curve, FINISHES, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, STATES, Shade,
    StateLook, Sweep, Transition,
};
use kui_widgets::theme::ALL;
use kui_widgets::{
    Component, Elevation, Feel, Finish, Look, Part, Recipe, Root, State, Surface, Theme, Token, Ui,
};

/// A probe's shadow: every field moved by `s` (quarter points, so f16
/// holds each exactly), its blur above 0.
const fn shade(s: f32, k: f32, token: Token) -> Shade {
    Shade::new(s + k, 2.0 * s - k, 0.5 + s.abs() + 0.25 * k.abs(), token).spread(s - 2.0 + 0.5 * k)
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
                angle: GradientAngle::deg(10.0 * s + k),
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
        radius: Corners::new(CornerRadii {
            top_left: 2.0 + 2.0 * s,
            top_right: 3.0 + 2.0 * s,
            bottom_right: 4.0 + 2.0 * s,
            bottom_left: 5.0 + 2.0 * s,
        }),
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

/// A probe's layers for a 1-layer Deck part (face only).
const fn deck_look(s: f32, base: usize, state: usize) -> [Layer; 1] {
    let b = base + 7 * state;
    [Layer::Face(if state % 2 == 1 {
        Fill::Flat(token(b, 0))
    } else {
        Fill::Gradient {
            angle: GradientAngle::deg(15.0 * s + state as f32),
            from: token(b, 0),
            to: token(b, 1),
        }
    })]
}

const fn deck_looks(s: f32, base: usize) -> [[Layer; 1]; STATES] {
    [
        deck_look(s, base, 0),
        deck_look(s, base, 1),
        deck_look(s, base, 2),
        deck_look(s, base, 3),
        deck_look(s, base, 4),
        deck_look(s, base, 5),
    ]
}

/// A probe's layers for a 3-layer Bay part (face + 2 inner shadows).
const fn bay_look(s: f32, base: usize, state: usize) -> [Layer; 3] {
    let k = state as f32;
    let b = base + 7 * state;
    [
        Layer::Face(if state % 2 == 1 {
            Fill::Flat(token(b, 0))
        } else {
            Fill::Gradient {
                angle: GradientAngle::deg(12.0 * s + k),
                from: token(b, 0),
                to: token(b, 1),
            }
        }),
        Layer::Inner(shade(s, k, token(b, 2))),
        Layer::Inner(shade(-s, -k, token(b, 3))),
    ]
}

const fn bay_looks(s: f32, base: usize) -> [[Layer; 3]; STATES] {
    [
        bay_look(s, base, 0),
        bay_look(s, base, 1),
        bay_look(s, base, 2),
        bay_look(s, base, 3),
        bay_look(s, base, 4),
        bay_look(s, base, 5),
    ]
}

/// A probe's layers for a 4-layer Raised or Float part (2 outer + face + inner).
const fn slab_look(s: f32, base: usize, state: usize) -> [Layer; 4] {
    let k = state as f32;
    let b = base + 7 * state;
    [
        Layer::Outer(shade(s, k, token(b, 0))),
        Layer::Outer(shade(-s, k + 1.0, token(b, 1))),
        Layer::Face(if state % 2 == 1 {
            Fill::Flat(token(b, 2))
        } else {
            Fill::Gradient {
                angle: GradientAngle::deg(10.0 * s + k),
                from: token(b, 2),
                to: token(b, 3),
            }
        }),
        Layer::Inner(shade(s, -k, token(b, 4))),
    ]
}

const fn slab_looks(s: f32, base: usize) -> [[Layer; 4]; STATES] {
    [
        slab_look(s, base, 0),
        slab_look(s, base, 1),
        slab_look(s, base, 2),
        slab_look(s, base, 3),
        slab_look(s, base, 4),
        slab_look(s, base, 5),
    ]
}

/// A probe's recipe over `layers` of any per-state length `N`.
const fn recipe_n<const N: usize>(
    s: f32,
    base: usize,
    layers: &'static [[Layer; N]; STATES],
    layout: &'static Layout,
    clear: u8,
) -> Recipe {
    const fn state_look_n<const N: usize>(
        base: usize,
        layers: &'static [[Layer; N]; STATES],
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
    Recipe {
        radius: Corners::new(CornerRadii {
            top_left: 2.0 + 2.0 * s,
            top_right: 3.0 + 2.0 * s,
            bottom_right: 4.0 + 2.0 * s,
            bottom_left: 5.0 + 2.0 * s,
        }),
        border_w: 0.5 + s,
        states: [
            state_look_n(base, layers, clear, 0),
            state_look_n(base, layers, clear, 1),
            state_look_n(base, layers, clear, 2),
            state_look_n(base, layers, clear, 3),
            state_look_n(base, layers, clear, 4),
            state_look_n(base, layers, clear, 5),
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
/// `ring`, by finish (surface parts kept from `&kui_widgets::probe::FEEL`).
const fn table(
    name: &'static str,
    key: [&'static Recipe; FINISHES],
    ring: [&'static Recipe; FINISHES],
) -> Feel {
    let mut feel = kui_widgets::probe::FEEL.derive(name);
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

/// A feel with probe recipes for every part (key, ring, and all four surfaces).
const fn full_table(
    name: &'static str,
    key: [&'static Recipe; FINISHES],
    ring: [&'static Recipe; FINISHES],
    surfaces: [&'static Recipe; 4],
) -> Feel {
    table(name, key, ring)
        .part(Part::Deck, surfaces[0])
        .part(Part::Bay, surfaces[1])
        .part(Part::Raised, surfaces[2])
        .part(Part::Float, surfaces[3])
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
            static DL: [[Layer; 1]; STATES] = super::deck_looks($seeds[0] + 0.5, $base + 11);
            static BL: [[Layer; 3]; STATES] = super::bay_looks($seeds[1] + 0.5, $base + 23);
            static SL: [[Layer; 4]; STATES] = super::slab_looks($seeds[2] + 0.5, $base + 37);
            static FL: [[Layer; 4]; STATES] = super::slab_looks($seeds[3] + 0.5, $base + 51);
            static DECK: Recipe =
                super::recipe_n($seeds[0] + 0.5, $base + 11, &DL, &LAYOUT, $clear);
            static BAY: Recipe = super::recipe_n($seeds[1] + 0.5, $base + 23, &BL, &LAYOUT, $clear);
            static RAISED: Recipe =
                super::recipe_n($seeds[2] + 0.5, $base + 37, &SL, &LAYOUT, $clear);
            static FLOAT: Recipe =
                super::recipe_n($seeds[3] + 0.5, $base + 51, &FL, &LAYOUT, $clear);
            pub static FEEL: Feel = super::full_table(
                stringify!($feel),
                [&K0, &K1, &K2, &K3],
                [&G0, &G1, &G2, &G3],
                [&DECK, &BAY, &RAISED, &FLOAT],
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
        radius: Corners::new(CornerRadii {
            top_left: 1.0 + s,
            top_right: 1.5 + s,
            bottom_right: 2.0 + s,
            bottom_left: 2.5 + s,
        }),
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
    Theme::new(
        kui_widgets::probe::SCHEME,
        kui_widgets::probe::PALETTE,
        feel,
    )
}

/// Every swatch: the key's recipe in each finish and state, with the
/// ring and without, each finish's ring drawn as a part of its own, and
/// each surface elevation part at Idle.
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
    for part in [Part::Deck, Part::Bay, Part::Raised, Part::Float] {
        out.push(Swatch {
            part,
            finish: Finish::Neutral,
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
/// the face snapped, with its gradient and bordered unless its border is
/// `Clear`; the inner shadows snapped inside the face's padding box. Its
/// numbers are read back as the recipe gives them and packed here, so a
/// recipe's compile-time packing is checked against them.
fn expected(
    look: Look,
    recipe: &Recipe,
    state: State,
    ring: Option<&Recipe>,
    [x, y]: [f32; 2],
    row: RowIndex,
    ring_row: RowIndex,
) -> Vec<QuadRec> {
    let rect = [x, y, x + W, y + H];
    let radii = recipe.radius.radii();
    let st = recipe.look(state);
    let mut out = Vec::new();
    let ring_quads = |ring: &Recipe, out: &mut Vec<QuadRec>| {
        for layer in ring.look(State::Idle).layers {
            if let Layer::Ring { grow, width, token } = *layer {
                out.push(ring_quad(look, rect, radii, (grow, width, token), ring_row));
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
                let shape = s.shape();
                let [dx, dy] = shape.offset();
                let moved = [rect[0] + dx, rect[1] + dy, rect[2] + dx, rect[3] + dy];
                out.push(
                    QuadRec::shadow(
                        moved,
                        look.paint(s.token()),
                        shape.sigma(),
                        shape.spread(),
                        row,
                    )
                    .with_corner_radii(radii),
                );
            }
            Layer::Face(fill) => {
                if let Some(r) = under.take() {
                    ring_quads(r, &mut out);
                }
                let face = match fill {
                    Fill::Flat(from) => QuadRec::new(rect, look.paint(from), row),
                    Fill::Gradient { angle, from, to } => QuadRec::new(rect, look.paint(from), row)
                        .with_gradient(look.paint(to), angle.degrees()),
                }
                .with_corner_radii(radii)
                .with_common_flags(flags::SNAP);
                out.push(if st.border == Token::Clear {
                    face
                } else {
                    face.with_border(look.paint(st.border), recipe.border_w)
                });
            }
            Layer::Inner(s) => {
                let inset = if st.border != Token::Clear && recipe.border_w > 0.0 {
                    recipe.border_w
                } else {
                    0.0
                };
                let inner_rect = [
                    rect[0] + inset,
                    rect[1] + inset,
                    rect[2] - inset,
                    rect[3] - inset,
                ];
                let shrink = |v: f32| if v > 0.0 { (v - inset).max(0.0) } else { 0.0 };
                let inner_radii = CornerRadii {
                    top_left: shrink(radii.top_left),
                    top_right: shrink(radii.top_right),
                    bottom_right: shrink(radii.bottom_right),
                    bottom_left: shrink(radii.bottom_left),
                };
                let shape = s.shape();
                let [dx, dy] = shape.offset();
                let sigma = if shape.sigma() > 0.0 {
                    shape.sigma()
                } else {
                    0.0
                };
                let norm = |v: f32| if v == 0.0 { 0.0 } else { v };
                out.push(
                    QuadRec::inset_shadow(
                        inner_rect,
                        look.paint(s.token()),
                        [norm(dx), norm(dy)],
                        sigma,
                        norm(shape.spread()),
                        row,
                    )
                    .with_corner_radii(inner_radii)
                    .with_common_flags(flags::SNAP),
                );
            }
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
            let want = expected(look, recipe, swatch.state, ring, [x0, y0], row, row);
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
            let recipe = feel.recipe(swatch.part, swatch.finish);
            let drawn_now = recipe.look(swatch.state).layers.len() + usize::from(swatch.ring);
            assert_eq!(
                got.len(),
                drawn_now,
                "every recipe layer (outer, face, inner) plus ring"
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
        let node_ref = w.phases.nodes().node(key).expect("mounted key");
        let origin_row = node_ref.origin_row().expect("key segment origin_row");
        let chassis_row = node_ref.rows().get(0).expect("key chassis row(0)");
        let ring_row = RowIndex::new(origin_row.index()).expect("origin row index");
        let [x0, y0, _, _] = w.bounds(key);
        let replay = w.replay();
        let origin_local = replay
            .rows()
            .iter()
            .find(|rw| rw.id.index() == origin_row.index())
            .expect("origin row in replay")
            .row;
        assert_eq!(
            origin_local.affine[2],
            [x0, y0],
            "segment root origin_row carries window offset"
        );
        let look = w
            .phases
            .body::<Root<common::Screen>>(w.phases.root())
            .expect("the root")
            .look();
        let recipe = feel.recipe(Part::Key, finish);
        let row = if state == State::Pressed && recipe.press.scale != 1.0 {
            RowIndex::new(chassis_row.index()).expect("chassis row index")
        } else {
            ring_row
        };
        let ring = ring.then(|| feel.recipe(Part::FocusRing, finish));
        let want = expected(look, recipe, state, ring, [0.0, 0.0], row, ring_row);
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
                    assert_ne!(qa.border_width(), qb.border_width(), "{what}: ring width");
                    assert_ne!(qa.border(), qb.border(), "{what}: ring colour");
                }
                Some(QuadVariant::Rect) => {
                    assert_ne!(qa.fill(), qb.fill(), "{what}: face colour");
                    if qa.border_width() > 0.0 && qb.border_width() > 0.0 {
                        // Both bordered: the colour and the width move.
                        assert_ne!(qa.border(), qb.border(), "{what}: border colour");
                        assert_ne!(qa.border_width(), qb.border_width(), "{what}: border width");
                    }
                    assert!(
                        qa.border() != qb.border() || qa.border_width() != qb.border_width(),
                        "{what}: border"
                    );
                }
                Some(QuadVariant::InsetShadow) => {
                    assert_ne!(qa.inset_offset(), qb.inset_offset(), "{what}: inset offset");
                    assert_ne!(
                        qa.shadow_params(),
                        qb.shadow_params(),
                        "{what}: inset params"
                    );
                    assert_ne!(qa.fill(), qb.fill(), "{what}: inset colour");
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
    static ONE_KEY: Feel =
        kui_widgets::probe::FEEL
            .derive("one key")
            .with(Part::Key, Finish::Primary, &A);
    static RINGS: Feel = kui_widgets::probe::FEEL
        .derive("rings")
        .part(Part::FocusRing, &R1);
    let (base, a, r1): (&Feel, &Recipe, &Recipe) = (&kui_widgets::probe::FEEL, &A, &R1);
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

/// The built-in feel fits; a feel with a key, ring or surface over its part's
/// cap, a part whose finishes differ in layout, or a ring recipe that
/// draws something other than a ring does not.
#[test]
fn a_feel_over_a_cap_split_in_layout_or_with_a_face_for_a_ring_is_refused() {
    static TWO: [Layer; 2] = [Layer::Face(Fill::Flat(Token::Bg)); 2];
    static FOUR: [Layer; 4] = [Layer::Face(Fill::Flat(Token::Bg)); 4];
    static FIVE: [Layer; 5] = [Layer::Face(Fill::Flat(Token::Bg)); 5];
    static DECK_OVER_R: Recipe = with_layers(&TWO, &probe_a::LAYOUT);
    static BAY_OVER_R: Recipe = with_layers(&FOUR, &probe_a::LAYOUT);
    static SLAB_OVER_R: Recipe = with_layers(&FIVE, &probe_a::LAYOUT);
    static DECK_OVER: Feel = kui_widgets::probe::FEEL
        .derive("deck over")
        .part(Part::Deck, &DECK_OVER_R);
    static BAY_OVER: Feel = kui_widgets::probe::FEEL
        .derive("bay over")
        .part(Part::Bay, &BAY_OVER_R);
    static RAISED_OVER: Feel = kui_widgets::probe::FEEL
        .derive("raised over")
        .part(Part::Raised, &SLAB_OVER_R);
    static FLOAT_OVER: Feel = kui_widgets::probe::FEEL
        .derive("float over")
        .part(Part::Float, &SLAB_OVER_R);
    static FIELD_RING_OVER: Feel = kui_widgets::probe::FEEL
        .derive("field ring over")
        .part(Part::FieldRing, &R2);
    static FIELD_FACE_RING: Feel = kui_widgets::probe::FEEL
        .derive("field face ring")
        .part(Part::FieldRing, &FACE);
    assert!(kui_widgets::probe::FEEL.fits());
    assert!(FIT.fits(), "the control");
    assert!(!KEY_OVER.fits(), "six layers on a key");
    assert!(!RING_OVER.fits(), "two rings on a focus ring");
    assert!(!FIELD_RING_OVER.fits(), "two rings on a field ring");
    assert!(!FIELD_FACE_RING.fits(), "a face on a field ring");
    assert!(!DECK_OVER.fits(), "two layers on a deck");
    assert!(!BAY_OVER.fits(), "four layers on a bay");
    assert!(!RAISED_OVER.fits(), "five layers on a raised slab");
    assert!(!FLOAT_OVER.fits(), "five layers on a float");
    assert!(!SPLIT.fits(), "finishes split in layout");
    assert!(!FACE_RING.fits(), "a face on a focus ring");
}

/// Every [`Surface`] elevation draws exactly the active probe's records and
/// measures/places using the active probe's layout (`insets` and `min`): a
/// literal radius, shadow, border, inset or minimum size shows here.
#[test]
fn every_surface_record_and_layout_is_the_probes() {
    use kui_core::layout::{Flex, SizedBox};
    use kui_core::phase::{Config, Phases, Rd, lane};
    use kui_records::FrameDelta;
    use kui_widgets::{Spacer, SurfaceBody};

    #[derive(PartialEq)]
    struct Surfaces;

    impl Component for Surfaces {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(W, H));
            ui.column(Flex::column().gap(40.0), |ui| {
                for (i, elevation) in Elevation::ALL.into_iter().enumerate() {
                    ui.key(i as u64).sized(fixed, |ui| {
                        ui.surface(Surface::new(elevation), |_| {});
                    });
                }
                for (i, elevation) in Elevation::ALL.into_iter().enumerate() {
                    ui.key(100 + i as u64)
                        .surface(Surface::new(elevation), |ui| {
                            ui.add(Spacer::new());
                        });
                }
            });
        }
    }

    let run = |feel: &'static Feel| {
        let mut phases = Phases::new(
            Config {
                nodes: 128,
                rows: 32,
                ..Config::default()
            },
            || {},
            Root::new(Surfaces),
        );
        phases.set_viewport(400, 1200, 1.0);
        let look = {
            let mut lease = phases.lease();
            let themes = theme(feel).install(&mut lease);
            assert!(Root::<Surfaces>::set_look(&mut lease, themes.look()));
            themes.look()
        };
        let mut delta = FrameDelta::new();
        phases.frame(false, &mut delta);
        delta.reset();
        phases.replay(&mut delta);

        let nodes = phases.nodes();
        let mut surfaces = Vec::new();
        let mut stack = vec![phases.root()];
        while let Some(node) = stack.pop() {
            if phases.body::<SurfaceBody>(node).is_some() {
                surfaces.push(node);
            }
            let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
            stack.extend(children.into_iter().rev());
        }
        assert_eq!(surfaces.len(), 8);

        let mut records = Vec::new();
        for (i, elevation) in Elevation::ALL.into_iter().enumerate() {
            let node = surfaces[i];
            let write = delta
                .segments()
                .iter()
                .find(|w| w.id.index() == node.index())
                .expect("surface segment");
            let got: Vec<QuadRec> = delta
                .runs_of(write)
                .iter()
                .filter_map(|run| delta.run_records::<QuadRec>(run))
                .flatten()
                .copied()
                .collect();
            let row = RowIndex::new(got[0].row()).expect("a row");
            let mut x = 0.0;
            let mut y = 0.0;
            let mut at = Some(node);
            while let Some(cur) = at {
                let r = phases.rect(cur).expect("laid out");
                x += r[0];
                y += r[1];
                at = nodes.node(cur).and_then(|n| n.parent());
            }
            let part = match elevation {
                Elevation::Deck => Part::Deck,
                Elevation::Bay => Part::Bay,
                Elevation::Raised => Part::Raised,
                Elevation::Float => Part::Float,
            };
            let recipe = feel.recipe(part, Finish::Neutral);
            let want = expected(look, recipe, State::Idle, None, [x, y], row, row);
            assert_eq!(got, want, "{} {elevation:?}", feel.name);
            records.push(got);
        }

        let mut loose_sizes = Vec::new();
        let mut child_origins = Vec::new();
        for i in 0..4 {
            let node = surfaces[4 + i];
            let rect = phases.rect(node).expect("laid out");
            loose_sizes.push([rect[2], rect[3]]);
            let child = nodes
                .children(node)
                .expect("mounted")
                .iter()
                .next()
                .expect("spacer child");
            let crect = phases.rect(child).expect("child laid out");
            child_origins.push([crect[0], crect[1]]);
        }
        (records, loose_sizes, child_origins)
    };

    let (rec_a, size_a, origin_a) = run(&probe_a::FEEL);
    let (rec_b, size_b, origin_b) = run(&probe_b::FEEL);
    let _ = run(&probe_c::FEEL);

    // Loose size reflects min (probe_a: 50x33) vs insets (probe_b: 26x24).
    assert_eq!(size_a, [[50.0, 33.0]; 4], "probe_a min dominates");
    assert_eq!(size_b, [[26.0, 24.0]; 4], "probe_b insets dominate");
    // Child origin inside Surface reflects feel Layout::insets (left, top).
    assert_eq!(origin_a, [[4.0, 1.0]; 4], "probe_a (left, top)");
    assert_eq!(origin_b, [[14.0, 11.0]; 4], "probe_b (left, top)");
    // Every surface's records differ between probe_a and probe_b.
    for (i, (a, b)) in rec_a.iter().zip(&rec_b).enumerate() {
        assert_eq!(a.len(), b.len(), "elevation {i}");
        assert_ne!(a, b, "elevation {i} moves between probes");
    }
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
    radius: Corners::new(CornerRadii {
        top_left: 0.0,
        top_right: 4.0,
        bottom_right: 0.0,
        bottom_left: 6.0,
    }),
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
        radius: Corners::ZERO,
        border_w: 0.0,
        states: [state; STATES],
        layout,
        press: Press::NONE,
        motion: MOTION,
    }
}

#[derive(PartialEq)]
struct ReserveScreen {
    field_state: kui_core::phase::StateId<kui_widgets::FieldState>,
    style: kui_text::StyleId,
}

impl Component for ReserveScreen {
    fn view(&self, _rd: &kui_core::phase::Rd<'_, kui_core::phase::lane::Build>, ui: &mut Ui<'_>) {
        ui.column(kui_core::layout::Flex::column().gap(8.0), |ui| {
            ui.add(kui_widgets::Button::new(()));
            ui.add(kui_widgets::Toggle::new(true, ()));
            ui.add(kui_widgets::TextField::new(self.field_state, self.style).width(160.0));
        });
    }
}

#[test]
fn wt_seam_part_chassis_and_theme_getters() {
    use kui_core::node::{RecordReserve, SegmentSpec};
    use kui_core::phase::{Config, Phases, TextConfig};
    use kui_records::{DeltaCapacity, FrameDelta, KindId};
    use kui_text::{DeclaredStyles, TextOverflow, TextStyle};
    use kui_widgets::{Button, ChassisSpec, FieldState, TextField, Toggle, Widget};

    // 1. Part::chassis() owns quads, single-run reserve, rows, and segment.
    for part in Part::ALL {
        let spec: ChassisSpec = part.chassis();
        assert_eq!(
            spec.reserve,
            RecordReserve::NONE.records(KindId::Quad, spec.quads),
            "{part:?} single-run reserve matches quads"
        );
        let (expected_rows, expected_root) = match part {
            Part::Key => (2, true),
            _ => (0, false),
        };
        assert_eq!(spec.rows, expected_rows, "{part:?} chassis rows");
        assert_eq!(
            spec.segment,
            SegmentSpec {
                overlay: false,
                root: expected_root,
            },
            "{part:?} segment"
        );
    }

    // 2. Button, Toggle, and TextField fold outer quads into a single quad run
    //    via ChassisSpec::with_extra_quads (WT-seam R4).
    let key_chassis = Part::Key.chassis();
    let btn_spec = Button::new(()).spec();
    assert_eq!(btn_spec.reserve, key_chassis.reserve);
    assert_eq!(btn_spec.rows, key_chassis.rows);
    assert_eq!(btn_spec.segment, Some(key_chassis.segment));

    let tog_spec = Toggle::new(false, ()).spec();
    assert_eq!(tog_spec.reserve, key_chassis.with_extra_quads(1));
    assert_eq!(
        tog_spec.reserve,
        RecordReserve::NONE.records(KindId::Quad, key_chassis.quads + 1),
        "Toggle folds indicator pip into one quad run"
    );
    assert_ne!(
        tog_spec.reserve,
        key_chassis.reserve.records(KindId::Quad, 1),
        "positive control: separate .records() call would add an extra run"
    );
    assert_eq!(tog_spec.rows, key_chassis.rows);
    assert_eq!(tog_spec.segment, Some(key_chassis.segment));

    // 3. Drawing-backed check (WT-seam R10): mount Button, Toggle, and TextField
    //    with focus rings active and assert over_reserve == 0, chunk_moves == 0,
    //    and drawn runs fit inside the folded single-run reserves.
    let mut styles = DeclaredStyles::new();
    let style = styles.declare(
        &TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let font_lib = std::sync::Arc::new(kui_text::testing::plex_sans());
    let cfg = Config {
        nodes: 128,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(font_lib, styles));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 200, 1.0);
    let (themes, field_state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let field_state = lease.insert_state(|cx| FieldState::with_text(cx, "abc"));
        (themes, field_state)
    };
    let field_spec = TextField::new(field_state, style).spec();
    assert_eq!(
        field_spec.reserve,
        Part::Bay
            .chassis()
            .with_extra_quads(Part::FieldRing.cap())
            .records(KindId::Quad, 1)
            .glyph_run(kui_widgets::DEFAULT_FIELD_RESERVE)
            .records(KindId::Quad, 1)
    );

    let mut phases = unrooted.root(themes.root(ReserveScreen { field_state, style }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 32 << 10,
        segments: 32,
        runs: 128,
        edits: 32,
        ids: 64,
    });
    phases.frame(true, &mut delta);
    // Focus each interactive control via Tab to exercise focus-ring + pip + field-ring draws.
    let mut pending = kui_core::input::Pending::new();
    for _ in 0..3 {
        let [d, u] = tab();
        pending.push(d);
        pending.push(u);
        phases.dispatch(&mut pending, std::time::Instant::now());
        delta.reset();
        phases.frame(false, &mut delta);
    }
    let stats = phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "no control drew past its reserve");
    assert_eq!(stats.chunk_moves, 0, "no control segment chunk moved");
    assert!(stats.writes > 0, "control: segments were written");

    // 4. Theme getters return exact bundle components.
    let bundle = Theme::new(
        kui_widgets::probe::SCHEME,
        kui_widgets::probe::PALETTE,
        &probe_a::FEEL,
    );
    assert_eq!(
        bundle.scheme().layer_background(),
        kui_widgets::probe::SCHEME.layer_background()
    );
    assert_eq!(
        bundle.palette().entries(&bundle.scheme()),
        kui_widgets::probe::PALETTE.entries(&kui_widgets::probe::SCHEME)
    );
    assert!(std::ptr::eq(bundle.feel(), &raw const probe_a::FEEL));
}

#[test]
fn wt_seam_look_recipe_and_layout_track_feel_switches() {
    use kui_core::node::{MountSpec, NodeKind};
    use kui_core::phase::{
        BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PaintCx, Phases, Rd, lane,
    };
    use kui_records::{DeltaCapacity, FrameDelta};
    use kui_widgets::{PartDraw, Widget, WidgetProps, paint_part};

    #[derive(PartialEq)]
    struct LookProbeWidget;
    struct LookProbeBody;
    impl Widget for LookProbeWidget {
        type Body = LookProbeBody;
        fn spec(&self) -> MountSpec {
            let chassis = Part::Key.chassis();
            MountSpec {
                reserve: chassis.reserve,
                rows: chassis.rows,
                ..MountSpec::new(NodeKind::new(202)).segment(chassis.segment)
            }
        }
        fn make() -> Self::Body {
            LookProbeBody
        }
    }
    impl Body for LookProbeBody {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let look = rd.widget::<LookProbeWidget>().look;
            let via_look = look.layout(rd, Part::Key);
            cx.constraints().constrain(via_look.min)
        }
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let look = rd.widget::<LookProbeWidget>().look;
            let via_look = look.recipe(rd, Part::Key, Finish::Neutral);
            let size = cx.size();
            let _ = paint_part(
                cx,
                look,
                PartDraw::new(via_look, State::Idle, [0.0, 0.0, size.width, size.height]),
            );
        }
    }
    #[derive(PartialEq)]
    struct ProbeScreen;
    impl Component for ProbeScreen {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
            ui.add(LookProbeWidget);
        }
    }

    let bundle = Theme::new(
        kui_widgets::probe::SCHEME,
        kui_widgets::probe::PALETTE,
        &probe_a::FEEL,
    );
    let mut phases = Phases::new(Config::default(), || {}, Root::new(ProbeScreen));
    phases.set_viewport(200, 100, 1.0);
    let (themes, feel_b) = {
        let mut lease = phases.lease();
        let themes = bundle.install(&mut lease);
        assert!(Root::<ProbeScreen>::set_look(&mut lease, themes.look()));
        let feel_b = themes.add_feel(&mut lease, &probe_b::FEEL);
        (themes, feel_b)
    };
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 16 << 10,
        segments: 16,
        runs: 64,
        edits: 16,
        ids: 32,
    });
    phases.frame(true, &mut delta);
    delta.reset();

    assert!(themes.set_feel(&mut phases.lease(), feel_b));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(v.lane(BUILD), 0, "feel switch must not run Build");
    assert!(
        v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1 && v.lane(PAINT) >= 1,
        "Look::layout and Look::recipe must track feel layout & recipe cells"
    );
}
