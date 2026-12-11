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
use kui_core::layout::{Axis, EdgeInsets, Size};
use kui_core::node::NodeId;
use kui_core::paint::CornerRadii;
use kui_records::{Paint, QuadRec, QuadVariant, Record, RowIndex, flags};
use kui_widgets::catalog::Shape;
use kui_widgets::feel::{
    CatalogLook, Corners, Curve, FINISHES, Fill, GradientAngle, Kernel, Layer, Layout, MOTIONS,
    PARTS, PartRow, Position, Press, STATES, Shade, StateLook, Sweep, Transition,
};
use kui_widgets::panels;
use kui_widgets::theme::ALL;
use kui_widgets::{
    Component, Elevation, Feel, Finish, Look, Part, Recipe, Root, State, Theme, Token, Tone, Ui,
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

const MOTION: [Transition; MOTIONS] = [Transition {
    ms: 77,
    curve: Curve::Ease,
    sweep: Sweep::Ink,
}; MOTIONS];

/// A probe's layers for a 1-layer BASE part (face only).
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

/// A probe's layers for a 3-layer SUNKEN part (face + 2 inner shadows).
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
        feel = feel.with(Part::KEY, Finish::ALL[f], key[f]).with(
            Part::FOCUS_RING,
            Finish::ALL[f],
            ring[f],
        );
        f += 1;
    }
    feel
}

/// How many parts the probes style: catalog 0's and the panels
/// catalog's.
const PROBED_PARTS: usize = PARTS + 4;

/// Every part the probes style, in the order they were laid out in when
/// all 26 were catalog 0's, then the generic set (1.2), so each earlier
/// probe value keeps its index here.
static PROBED: [Part; PROBED_PARTS] = [
    Part::KEY,
    Part::FOCUS_RING,
    Part::FIELD_RING,
    Part::BASE,
    Part::SUNKEN,
    Part::RAISED,
    Part::FLOAT,
    Part::ROW,
    panels::HALF_ROW,
    panels::CENTER_CELL,
    Part::ROW_MARK,
    Part::TABLE_HEAD,
    Part::MICRO_KEY,
    Part::SEGMENT_GROUP_IN_ROW,
    Part::SEGMENT_GROUP,
    Part::GROUP_SEGMENT,
    Part::SEGMENT_RING,
    Part::HINT,
    Part::STRIP,
    Part::STRIP_SEGMENT,
    Part::STRIP_KEY,
    panels::ACTION_BAY,
    panels::ACTION_PAD,
    Part::CHIP,
    Part::LED,
    Part::READOUT,
    Part::TRACK,
    Part::FILL,
    Part::THUMB,
    Part::CHECK,
    Part::RADIO,
    Part::MENU_ITEM,
    Part::POPOVER,
    Part::TOOLTIP,
    Part::NOTICE,
    Part::SKELETON,
];

/// `part`'s index in [`PROBED`].
const fn probed_index(part: Part) -> usize {
    let mut i = 0;
    while i < PROBED_PARTS {
        if PROBED[i].is(part) {
            return i;
        }
        i += 1;
    }
    panic!("a part the probes style")
}

/// The probe feel with `row` for panels part `part`, its other
/// panels rows kept: the look is leaked for the test's life.
fn with_panels_row(name: &'static str, part: Part, row: PartRow) -> Feel {
    let mut rows = kui_widgets::probe::PANELS.rows().to_vec();
    rows[usize::from(part.id().local())] = Some(row);
    let rows: &'static [Option<PartRow>] = Box::leak(rows.into_boxed_slice());
    let look: &'static CatalogLook = Box::leak(Box::new(CatalogLook::new(&panels::CATALOG, rows)));
    kui_widgets::probe::FEEL.derive(name).with_catalog(look)
}

/// The probe feel's row for panels part `part`.
fn probe_panels_row(part: Part) -> PartRow {
    kui_widgets::probe::PANELS.rows()[usize::from(part.id().local())]
        .expect("the probe styles every panels part")
}

struct RingSpec {
    grow: f32,
    width: f32,
    seg_grow: f32,
}

/// Sentinel layers for any `(part, finish, state)` in a probe feel over
/// every [`PROBED`] part.
/// Stored in a 5-slot array and sliced to `part.cap()` when building each `StateLook`.
const fn part_state_layers(
    part: Part,
    seed: f32,
    base: usize,
    state: usize,
    finish: usize,
    rings: RingSpec,
) -> [Layer; 5] {
    let st_f = state as f32;
    let tok_base = base + 7 * state;
    let pad = Layer::Face(Fill::Flat(Token::Bg));
    match part.shape() {
        Shape::Ring => {
            let layer = Layer::Ring {
                grow: rings.grow + 0.25 * (finish as f32),
                width: rings.width + 0.25 * (finish as f32),
                token: token(base + 9, 3 * finish + state),
            };
            [layer, pad, pad, pad, pad]
        }
        Shape::FlushRing => {
            let layer = Layer::Ring {
                grow: rings.seg_grow - 0.25 * (finish as f32),
                width: rings.width + 0.25 * (finish as f32),
                token: token(base + 11, 3 * finish + state),
            };
            [layer, pad, pad, pad, pad]
        }
        Shape::Box if part.is(Part::GROUP_SEGMENT) || part.is(Part::STRIP_SEGMENT) => [
            Layer::Face(if state % 2 == 1 {
                Fill::Flat(token(tok_base, 0))
            } else {
                Fill::Gradient {
                    angle: GradientAngle::deg(10.0 * seed + st_f),
                    from: token(tok_base, 0),
                    to: token(tok_base, 1),
                }
            }),
            Layer::Inner(shade(seed, -st_f, token(tok_base, 2))),
            Layer::Inner(shade(-seed, -st_f - 1.0, token(tok_base, 3))),
            Layer::Seam {
                token: token(tok_base, 4),
            },
            pad,
        ],
        Shape::Box if part.is(panels::ACTION_PAD) => [
            Layer::Outer(shade(seed, st_f, token(tok_base, 0))),
            Layer::Face(if state % 2 == 1 {
                Fill::Flat(token(tok_base, 1))
            } else {
                Fill::Gradient {
                    angle: GradientAngle::deg(10.0 * seed + st_f),
                    from: token(tok_base, 1),
                    to: token(tok_base, 2),
                }
            }),
            Layer::Inner(shade(seed, -st_f, token(tok_base, 3))),
            Layer::Inner(shade(-seed, -st_f - 1.0, token(tok_base, 4))),
            Layer::Seam {
                token: token(tok_base, 5),
            },
        ],
        Shape::Box => match part.cap() {
            1 => [deck_look(seed, base, state)[0], pad, pad, pad, pad],
            2 => [
                Layer::Outer(shade(seed, st_f, token(tok_base, 0))),
                Layer::Face(Fill::Flat(token(tok_base, 1))),
                pad,
                pad,
                pad,
            ],
            3 => {
                let b3 = bay_look(seed, base, state);
                [b3[0], b3[1], b3[2], pad, pad]
            }
            4 => {
                let s4 = slab_look(seed, base, state);
                [s4[0], s4[1], s4[2], s4[3], pad]
            }
            _ => look(seed, base, state),
        },
    }
}

#[allow(clippy::large_stack_arrays)]
const fn build_probe_layers(
    base: usize,
    seeds: [f32; FINISHES],
    grow: f32,
    width: f32,
    seg_grow: f32,
) -> [[[[Layer; 5]; STATES]; FINISHES]; PROBED_PARTS] {
    let dummy = Layer::Face(Fill::Flat(Token::Bg));
    let mut out = [[[[dummy; 5]; STATES]; FINISHES]; PROBED_PARTS];
    let mut p = 0;
    while p < PROBED_PARTS {
        let part = PROBED[p];
        let mut f = 0;
        while f < FINISHES {
            let s = seeds[f];
            let pbase = base + 13 * p + 20 * f;
            let mut st = 0;
            while st < STATES {
                out[p][f][st] = part_state_layers(
                    part,
                    s,
                    pbase,
                    st,
                    f,
                    RingSpec {
                        grow,
                        width,
                        seg_grow,
                    },
                );
                st += 1;
            }
            f += 1;
        }
        p += 1;
    }
    out
}

#[allow(clippy::large_stack_arrays)]
const fn build_probe_recipes(
    base: usize,
    seeds: [f32; FINISHES],
    clear: u8,
    layout: &'static Layout,
    layers: &'static [[[[Layer; 5]; STATES]; FINISHES]; PROBED_PARTS],
) -> [[Recipe; FINISHES]; PROBED_PARTS] {
    let mut out = [[with_layers(&ONE, &RING_LAYOUT); FINISHES]; PROBED_PARTS];
    let mut p = 0;
    while p < PROBED_PARTS {
        let part = PROBED[p];
        let cap = part.cap() as usize;
        let is_ring = !matches!(part.shape(), Shape::Box);
        let mut f = 0;
        while f < FINISHES {
            let s = seeds[f];
            let pbase = base + 13 * p + 20 * f;
            let mut states = [StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[],
            }; STATES];
            let mut st = 0;
            while st < STATES {
                let slice = layers[p][f][st].split_at(cap).0;
                states[st] = StateLook {
                    border: if is_ring || (clear & (1 << st)) != 0 {
                        Token::Clear
                    } else {
                        token(pbase + 3, 11 * st)
                    },
                    ink: token(pbase + 5, st),
                    layers: slice,
                };
                st += 1;
            }
            let radius = if is_ring {
                Corners::new(CornerRadii {
                    top_left: 1.0 + s,
                    top_right: 1.5 + s,
                    bottom_right: 2.0 + s,
                    bottom_left: 2.5 + s,
                })
            } else {
                Corners::new(CornerRadii {
                    top_left: 2.0 + 2.0 * s,
                    top_right: 3.0 + 2.0 * s,
                    bottom_right: 4.0 + 2.0 * s,
                    bottom_left: 5.0 + 2.0 * s,
                })
            };
            let seam_w = if part.positioned() {
                0.5 + 0.5 * s + 0.25 * (p % 3) as f32
            } else {
                0.0
            };
            out[p][f] = Recipe {
                radius,
                border_w: if is_ring { 0.0 } else { 0.5 + s },
                seam_w,
                states,
                layout: if is_ring { &RING_LAYOUT } else { layout },
                press: if is_ring {
                    Press::NONE
                } else {
                    Press { scale: 0.9, dy: s }
                },
                motion: MOTION,
            };
            f += 1;
        }
        p += 1;
    }
    out
}

/// Probe recipes `recipes`' row for `part`.
const fn probe_row(recipes: &'static [[Recipe; FINISHES]; PROBED_PARTS], part: Part) -> PartRow {
    let r = &recipes[probed_index(part)];
    PartRow::of([&r[0], &r[1], &r[2], &r[3], &r[4]])
}

/// Probe recipes `recipes`' rows for the panels catalog, by local index.
const fn probe_panels_rows(
    recipes: &'static [[Recipe; FINISHES]; PROBED_PARTS],
) -> [Option<PartRow>; 4] {
    [
        Some(probe_row(recipes, panels::HALF_ROW)),
        Some(probe_row(recipes, panels::CENTER_CELL)),
        Some(probe_row(recipes, panels::ACTION_BAY)),
        Some(probe_row(recipes, panels::ACTION_PAD)),
    ]
}

/// A probe feel: a row of its own for every catalog-0 part, and `look`
/// for the panels catalog's.
const fn build_probe_feel(
    name: &'static str,
    recipes: &'static [[Recipe; FINISHES]; PROBED_PARTS],
    look: &'static CatalogLook,
) -> Feel {
    let mut feel = Feel::new(
        name,
        Kernel {
            key: probe_row(recipes, Part::KEY),
            focus_ring: probe_row(recipes, Part::FOCUS_RING),
            field_ring: probe_row(recipes, Part::FIELD_RING),
            base: probe_row(recipes, Part::BASE),
            sunken: probe_row(recipes, Part::SUNKEN),
            raised: probe_row(recipes, Part::RAISED),
            float: probe_row(recipes, Part::FLOAT),
        },
        kui_widgets::probe::SCROLL_METRICS,
    );
    let mut p = 0;
    while p < PARTS {
        feel = feel.row(Part::ALL[p], probe_row(recipes, Part::ALL[p]));
        p += 1;
    }
    feel.with_catalog(look)
}

macro_rules! probe {
    ($feel:ident, $base:expr, $seeds:expr, $clear:expr, $layout:expr, $grow:expr, $width:expr, $seg_grow:expr) => {
        mod $feel {
            use super::*;

            pub static LAYOUT: Layout = $layout;
            static LAYERS: [[[[Layer; 5]; STATES]; FINISHES]; PROBED_PARTS] =
                super::build_probe_layers($base, $seeds, $grow, $width, $seg_grow);
            static RECIPES: [[Recipe; FINISHES]; PROBED_PARTS] =
                super::build_probe_recipes($base, $seeds, $clear, &LAYOUT, &LAYERS);
            static PANELS_ROWS: [Option<PartRow>; 4] = super::probe_panels_rows(&RECIPES);
            static PANELS: CatalogLook = CatalogLook::new(&panels::CATALOG, &PANELS_ROWS);
            pub static FEEL: Feel = super::build_probe_feel(stringify!($feel), &RECIPES, &PANELS);
            const _: () = assert!(FEEL.fits());
        }
    };
}

probe!(
    probe_a,
    0,
    [1.0, 1.25, 1.5, 1.75, 2.0],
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
    1.5,
    0.0
);

probe!(
    probe_b,
    30,
    [3.0, 3.25, 3.5, 3.75, 4.0],
    0b010_1010,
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
    2.5,
    -1.0
);

// Probe C: rings that reach into the part (wider than they grow), drawn
// after the part's layers so the face does not hide them.
probe!(
    probe_c,
    60,
    [2.0, 2.25, 2.5, 2.75, 3.0],
    0b001_0101,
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
    2.0,
    -0.5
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
                    part: Part::KEY,
                    finish,
                    state,
                    ring,
                });
            }
        }
        out.push(Swatch {
            part: Part::FOCUS_RING,
            finish,
            state: State::Idle,
            ring: false,
        });
    }
    for part in [Part::BASE, Part::SUNKEN, Part::RAISED, Part::FLOAT] {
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
struct ExpectedAt {
    origin: [f32; 2],
    row: RowIndex,
    ring_row: RowIndex,
    position: Position,
    axis: Axis,
}

fn masked_radii(raw: CornerRadii, position: Position, axis: Axis) -> CornerRadii {
    let (tl, tr, br, bl) = match (position, axis) {
        (Position::Only, _) => (true, true, true, true),
        (Position::First, Axis::Row) => (true, false, false, true),
        (Position::Last, Axis::Row) => (false, true, true, false),
        (Position::First, Axis::Column) => (true, true, false, false),
        (Position::Last, Axis::Column) => (false, false, true, true),
        (Position::Middle, _) => (false, false, false, false),
    };
    CornerRadii {
        top_left: if tl { raw.top_left } else { 0.0 },
        top_right: if tr { raw.top_right } else { 0.0 },
        bottom_right: if br { raw.bottom_right } else { 0.0 },
        bottom_left: if bl { raw.bottom_left } else { 0.0 },
    }
}

fn expected_inner_quad(
    look: Look,
    recipe: &Recipe,
    st: &StateLook,
    rect: [f32; 4],
    radii: CornerRadii,
    at: &ExpectedAt,
    s: Shade,
) -> QuadRec {
    let [ix0, iy0, mut ix1, mut iy1] = rect;
    let has_seam = matches!(at.position, Position::First | Position::Middle) && recipe.seam_w > 0.0;
    if has_seam {
        match at.axis {
            Axis::Row => ix1 -= recipe.seam_w,
            Axis::Column => iy1 -= recipe.seam_w,
        }
    }
    let inset = if st.border != Token::Clear && recipe.border_w > 0.0 {
        recipe.border_w
    } else {
        0.0
    };
    let inner_rect = [ix0 + inset, iy0 + inset, ix1 - inset, iy1 - inset];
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
    QuadRec::inset_shadow(
        inner_rect,
        look.paint(s.token()),
        [norm(dx), norm(dy)],
        sigma,
        norm(shape.spread()),
        at.row,
    )
    .with_corner_radii(inner_radii)
    .with_common_flags(flags::SNAP)
}

fn expected_at(
    look: Look,
    recipe: &Recipe,
    state: State,
    ring: Option<&Recipe>,
    at: ExpectedAt,
) -> Vec<QuadRec> {
    let [x, y] = at.origin;
    let rect = [x, y, x + W, y + H];
    let radii = masked_radii(recipe.radius.radii(), at.position, at.axis);
    let st = recipe.look(state);
    let mut out = Vec::new();
    let ring_quads = |ring: &Recipe, out: &mut Vec<QuadRec>| {
        for layer in ring.look(State::Idle).layers {
            if let Layer::Ring { grow, width, token } = *layer {
                out.push(ring_quad(
                    look,
                    rect,
                    radii,
                    (grow, width, token),
                    at.ring_row,
                ));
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
    let has_seam = matches!(at.position, Position::First | Position::Middle) && recipe.seam_w > 0.0;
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
                        at.row,
                    )
                    .with_corner_radii(radii),
                );
            }
            Layer::Face(fill) => {
                if let Some(r) = under.take() {
                    ring_quads(r, &mut out);
                }
                let face = match fill {
                    Fill::Flat(from) => QuadRec::new(rect, look.paint(from), at.row),
                    Fill::Gradient { angle, from, to } => {
                        QuadRec::new(rect, look.paint(from), at.row)
                            .with_gradient(look.paint(to), angle.degrees())
                    }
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
                out.push(expected_inner_quad(look, recipe, st, rect, radii, &at, s));
            }
            Layer::Ring { grow, width, token } => {
                out.push(ring_quad(look, rect, radii, (grow, width, token), at.row));
            }
            Layer::Seam { token } => {
                if has_seam {
                    let sr = match at.axis {
                        Axis::Row => [
                            (rect[2] - recipe.seam_w).max(rect[0]),
                            rect[1],
                            rect[2],
                            rect[3],
                        ],
                        Axis::Column => [
                            rect[0],
                            (rect[3] - recipe.seam_w).max(rect[1]),
                            rect[2],
                            rect[3],
                        ],
                    };
                    out.push(
                        QuadRec::new(sr, look.paint(token), at.row).with_common_flags(flags::SNAP),
                    );
                }
            }
            _ => panic!("the probes draw no other layer"),
        }
    }
    if let Some(r) = under.or(over) {
        ring_quads(r, &mut out);
    }
    out
}

fn expected(
    look: Look,
    recipe: &Recipe,
    state: State,
    ring: Option<&Recipe>,
    origin: [f32; 2],
    row: RowIndex,
    ring_row: RowIndex,
) -> Vec<QuadRec> {
    expected_at(
        look,
        recipe,
        state,
        ring,
        ExpectedAt {
            origin,
            row,
            ring_row,
            position: Position::Only,
            axis: Axis::Row,
        },
    )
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
                .then(|| feel.recipe(Part::FOCUS_RING, swatch.finish));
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
        let recipe = feel.recipe(Part::KEY, finish);
        let row = if state == State::Pressed && recipe.press.scale != 1.0 {
            RowIndex::new(chassis_row.index()).expect("chassis row index")
        } else {
            ring_row
        };
        let ring = ring.then(|| feel.recipe(Part::FOCUS_RING, finish));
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
static KEY_OVER: Feel = table("key over", [&A, &A, &OVER, &A, &A], [&R1; FINISHES]);
static RING_OVER: Feel = table("ring over", [&A; FINISHES], [&R1, &R2, &R1, &R1, &R1]);
static SPLIT: Feel = table("split", [&A, &B, &A, &A, &A], [&R1; FINISHES]);
static FACE_RING: Feel = table("face ring", [&A; FINISHES], [&R1, &R1, &R1, &FACE, &R1]);

/// A derived feel keeps its base's recipes, each at the same address,
/// but the ones it names: `with` one finish of a part, `part` every
/// finish; and its own name.
#[test]
fn a_derived_feel_keeps_its_base_but_what_it_names() {
    static ONE_KEY: Feel =
        kui_widgets::probe::FEEL
            .derive("one key")
            .with(Part::KEY, Finish::Primary, &A);
    static RINGS: Feel = kui_widgets::probe::FEEL
        .derive("rings")
        .part(Part::FOCUS_RING, &R1);
    let (base, a, r1): (&Feel, &Recipe, &Recipe) = (&kui_widgets::probe::FEEL, &A, &R1);
    assert_eq!((ONE_KEY.name, RINGS.name), ("one key", "rings"));
    for &part in &PROBED {
        for finish in Finish::ALL {
            let (b, k, r) = (
                base.recipe(part, finish),
                ONE_KEY.recipe(part, finish),
                RINGS.recipe(part, finish),
            );
            // A part the base leaves to KEY follows KEY's named recipe.
            let follows_key = part == Part::KEY
                || (!base.styles(part) && part.fallback().is_some_and(|f| f == Part::KEY));
            let named = follows_key && finish == Finish::Primary;
            assert!(
                std::ptr::eq(k, if named { a } else { b }),
                "{part:?} {finish:?}"
            );
            let ring = part == Part::FOCUS_RING;
            assert!(
                std::ptr::eq(r, if ring { r1 } else { b }),
                "{part:?} {finish:?}"
            );
        }
    }
    assert!(
        !std::ptr::eq(base.recipe(Part::KEY, Finish::Primary), a),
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
        .part(Part::BASE, &DECK_OVER_R);
    static BAY_OVER: Feel = kui_widgets::probe::FEEL
        .derive("bay over")
        .part(Part::SUNKEN, &BAY_OVER_R);
    static RAISED_OVER: Feel = kui_widgets::probe::FEEL
        .derive("raised over")
        .part(Part::RAISED, &SLAB_OVER_R);
    static FLOAT_OVER: Feel = kui_widgets::probe::FEEL
        .derive("float over")
        .part(Part::FLOAT, &SLAB_OVER_R);
    static FIELD_RING_OVER: Feel = kui_widgets::probe::FEEL
        .derive("field ring over")
        .part(Part::FIELD_RING, &R2);
    static FIELD_FACE_RING: Feel = kui_widgets::probe::FEEL
        .derive("field face ring")
        .part(Part::FIELD_RING, &FACE);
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
    use kui_core::layout::SizedBox;
    use kui_core::phase::{Config, Phases};
    use kui_records::FrameDelta;
    use kui_widgets::{Spacer, SurfaceBody};

    #[derive(PartialEq)]
    struct Surfaces;

    impl Component for Surfaces {
        fn view(&self, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(W, H));
            ui.column().gap(40.0).show(|ui| {
                for (i, elev) in Elevation::ALL.into_iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.surface(elev).show(|_| {});
                    });
                }
                for (i, elev) in Elevation::ALL.into_iter().enumerate() {
                    ui.surface(elev).key(100 + i as u64).show(|ui| {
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
                Elevation::Base => Part::BASE,
                Elevation::Sunken => Part::SUNKEN,
                Elevation::Raised => Part::RAISED,
                Elevation::Float => Part::FLOAT,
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
        part: Part::KEY,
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
        seam_w: 0.0,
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
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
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
    for &part in &PROBED {
        let spec: ChassisSpec = part.chassis();
        assert_eq!(
            spec.reserve,
            RecordReserve::NONE.records(KindId::Quad, spec.quads),
            "{part:?} single-run reserve matches quads"
        );
        let (expected_rows, expected_root) = match part.ring() {
            Some(_) => (2, true),
            None => (0, false),
        };
        assert_eq!(
            spec.quads,
            part.cap() + part.ring().map_or(0, Part::cap),
            "{part:?} chassis quads"
        );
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
    let key_chassis = Part::KEY.chassis();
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
        Part::SUNKEN
            .chassis()
            .with_extra_quads(Part::FIELD_RING.cap())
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
    use kui_core::node::{CatalogId, MountSpec, NodeKind};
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
            let chassis = Part::KEY.chassis();
            MountSpec {
                reserve: chassis.reserve,
                rows: chassis.rows,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 202)).segment(chassis.segment)
            }
        }
        fn make() -> Self::Body {
            LookProbeBody
        }
    }
    impl Body for LookProbeBody {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let look = rd.widget::<LookProbeWidget>().look;
            let via_look = look.layout(rd, Part::KEY);
            cx.constraints().constrain(via_look.min)
        }
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let look = rd.widget::<LookProbeWidget>().look;
            let via_look = look.recipe(rd, Part::KEY, Finish::Neutral);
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
        fn view(&self, ui: &mut Ui<'_>) {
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

// ---------------------------------------------------------------------------
// MT-D6 §11 contract tests (1, 2, 5, 7)
// ---------------------------------------------------------------------------

/// MT-D6 §11 test 1: `Feel::fits` enforces caps for all 26 probed parts,
/// `SEGMENT_RING` flush & ring-only rules, positive ring widths, finite geometry,
/// seam placement / `seam_w` rules, and the `Refused` distinctness rule on
/// `ACTION_PAD` and `READOUT`.
#[allow(clippy::too_many_lines)]
#[test]
fn fits_enforces_every_part_cap_ring_seam_and_refusal_rule() {
    static FACE1: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bg)); 1];
    static FACE2: [Layer; 2] = [Layer::Face(Fill::Flat(Token::Bg)); 2];
    static FACE3: [Layer; 3] = [Layer::Face(Fill::Flat(Token::Bg)); 3];
    static FACE4: [Layer; 4] = [Layer::Face(Fill::Flat(Token::Bg)); 4];
    static FACE5: [Layer; 5] = [Layer::Face(Fill::Flat(Token::Bg)); 5];
    static FACE6: [Layer; 6] = [Layer::Face(Fill::Flat(Token::Bg)); 6];
    static REF_DIFF: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Danger))];
    static FLUSH_RING_1: [Layer; 1] = [Layer::Ring {
        grow: 0.0,
        width: 1.0,
        token: Token::Accent,
    }];
    static FLUSH_RING_2: [Layer; 2] = [FLUSH_RING_1[0]; 2];
    static GROW_RING_1: [Layer; 1] = [Layer::Ring {
        grow: 1.0,
        width: 1.0,
        token: Token::Accent,
    }];
    static ZERO_RING_1: [Layer; 1] = [Layer::Ring {
        grow: 0.0,
        width: 0.0,
        token: Token::Accent,
    }];
    static NAN_RING_1: [Layer; 1] = [Layer::Ring {
        grow: f32::NAN,
        width: 1.0,
        token: Token::Accent,
    }];
    static INF_SHADE_1: [Layer; 1] = [Layer::Outer(Shade::new(
        f32::INFINITY,
        0.0,
        1.0,
        Token::ShadowDrop,
    ))];
    static SEAM_LAYERS: [Layer; 2] = [
        Layer::Face(Fill::Flat(Token::RaiseHi)),
        Layer::Seam {
            token: Token::KeySeam,
        },
    ];

    let face_slice = |n: u32| -> &'static [Layer] {
        match n {
            1 => &FACE1,
            2 => &FACE2,
            3 => &FACE3,
            4 => &FACE4,
            5 => &FACE5,
            6 => &FACE6,
            _ => panic!("unexpected layer count {n}"),
        }
    };

    // 1a. Loop over every part, the panels catalog's through a look:
    // cap fits, cap + 1 is refused.
    for &part in &PROBED {
        let cap = part.cap();
        let is_ring = !matches!(part.shape(), Shape::Box);
        let ok_layers: &'static [Layer] = if is_ring {
            &FLUSH_RING_1
        } else {
            face_slice(cap)
        };
        let over_layers: &'static [Layer] = if is_ring {
            &FLUSH_RING_2
        } else {
            face_slice(cap + 1)
        };
        let mut ok_recipe = with_layers(ok_layers, &RING_LAYOUT);
        let mut over_recipe = with_layers(over_layers, &RING_LAYOUT);
        if part.refusable() {
            ok_recipe.states[State::Refused as usize].layers = &REF_DIFF;
            over_recipe.states[State::Refused as usize].layers = &REF_DIFF;
        }
        let ok_static: &'static Recipe = Box::leak(Box::new(ok_recipe));
        let over_static: &'static Recipe = Box::leak(Box::new(over_recipe));
        let (ok_feel, over_feel) = if part.id().catalog() == panels::CATALOG.id() {
            (
                with_panels_row("cap-ok", part, PartRow::all(ok_static)),
                with_panels_row("cap-over", part, PartRow::all(over_static)),
            )
        } else {
            (
                kui_widgets::probe::FEEL
                    .derive("cap-ok")
                    .part(part, ok_static),
                kui_widgets::probe::FEEL
                    .derive("cap-over")
                    .part(part, over_static),
            )
        };
        assert!(ok_feel.fits(), "{part:?} at exact cap={cap} must fit");
        assert!(
            !over_feel.fits(),
            "{part:?} at cap+1={} must be refused",
            cap + 1
        );
    }

    // 1b. SEGMENT_RING rules: grow > 0 refused, non-ring face refused, width <= 0 refused.
    static GROW_SEG_RING: Recipe = with_layers(&GROW_RING_1, &RING_LAYOUT);
    static FACE_SEG_RING: Recipe = with_layers(&FACE1, &RING_LAYOUT);
    static ZERO_W_RING: Recipe = with_layers(&ZERO_RING_1, &RING_LAYOUT);
    static NAN_RING: Recipe = with_layers(&NAN_RING_1, &RING_LAYOUT);
    static INF_SHADE: Recipe = with_layers(&INF_SHADE_1, &probe_a::LAYOUT);
    assert!(
        !kui_widgets::probe::FEEL
            .derive("grow-seg-ring")
            .part(Part::SEGMENT_RING, &GROW_SEG_RING)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("face-seg-ring")
            .part(Part::SEGMENT_RING, &FACE_SEG_RING)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("zero-w-seg-ring")
            .part(Part::SEGMENT_RING, &ZERO_W_RING)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("zero-w-focus-ring")
            .part(Part::FOCUS_RING, &ZERO_W_RING)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("nan-ring")
            .part(Part::FOCUS_RING, &NAN_RING)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("inf-shade")
            .part(Part::KEY, &INF_SHADE)
            .fits()
    );

    // 1c. Seam rules: Seam on Key (unpositioned), seam_w > 0 on Key, Seam with seam_w == 0, non-finite seam_w.
    static SEAM_ON_KEY: Recipe = Recipe {
        seam_w: 1.0,
        ..with_layers(&SEAM_LAYERS, &probe_a::LAYOUT)
    };
    static SEAM_W_ON_KEY: Recipe = Recipe {
        seam_w: 1.0,
        ..with_layers(&FACE1, &probe_a::LAYOUT)
    };
    static SEAM_ZERO_W: Recipe = Recipe {
        seam_w: 0.0,
        ..with_layers(&SEAM_LAYERS, &probe_a::LAYOUT)
    };
    static SEAM_NAN_W: Recipe = Recipe {
        seam_w: f32::NAN,
        ..with_layers(&FACE1, &probe_a::LAYOUT)
    };
    assert!(
        !kui_widgets::probe::FEEL
            .derive("seam-on-key")
            .part(Part::KEY, &SEAM_ON_KEY)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("seam-w-on-key")
            .part(Part::KEY, &SEAM_W_ON_KEY)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("seam-zero-w")
            .part(Part::GROUP_SEGMENT, &SEAM_ZERO_W)
            .fits()
    );
    assert!(
        !kui_widgets::probe::FEEL
            .derive("seam-nan-w")
            .part(Part::GROUP_SEGMENT, &SEAM_NAN_W)
            .fits()
    );

    // 1d. Refusal rules on ActionPad and Readout.
    // (i) ActionPad whose Refused copies Blocked in Finish::Warning only.
    static PAD_WARN_SAME: Recipe = {
        let mut r = *kui_widgets::probe::FEEL.recipe(panels::ACTION_PAD, Finish::Neutral);
        r.states[State::Refused as usize] = r.states[State::Blocked as usize];
        r
    };
    let mut pad_warn_same = probe_panels_row(panels::ACTION_PAD);
    pad_warn_same.recipes[Finish::Warning as usize] = &PAD_WARN_SAME;
    assert!(!with_panels_row("pad-warn-same", panels::ACTION_PAD, pad_warn_same).fits());

    // (ii) Readout whose Refused differs in ink only.
    static READOUT_INK_ONLY: Recipe = {
        let mut r = *kui_widgets::probe::FEEL.recipe(Part::READOUT, Finish::Neutral);
        r.states[State::Refused as usize] = StateLook {
            ink: Token::Danger,
            ..r.states[State::Idle as usize]
        };
        r
    };
    assert!(
        !kui_widgets::probe::FEEL
            .derive("readout-ink-only")
            .part(Part::READOUT, &READOUT_INK_ONLY)
            .fits()
    );

    // (iii) Readout whose Refused differs in border on a borderless recipe (border_w == 0).
    static READOUT_BORDERLESS_BORDER: Recipe = {
        let mut r = *kui_widgets::probe::FEEL.recipe(Part::READOUT, Finish::Neutral);
        r.border_w = 0.0;
        r.states[State::Refused as usize] = StateLook {
            border: Token::Danger,
            ..r.states[State::Idle as usize]
        };
        r
    };
    assert!(
        !kui_widgets::probe::FEEL
            .derive("readout-borderless-border")
            .part(Part::READOUT, &READOUT_BORDERLESS_BORDER)
            .fits()
    );

    // (iv) Readout whose Refused differs only by a Token::Clear layer.
    static READOUT_CLEAR_EXTRA: [Layer; 3] = [
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::Clear)),
    ];
    static READOUT_CLEAR_ONLY: Recipe = {
        let mut r = *kui_widgets::probe::FEEL.recipe(Part::READOUT, Finish::Neutral);
        r.states[State::Refused as usize] = StateLook {
            layers: &READOUT_CLEAR_EXTRA,
            ..r.states[State::Idle as usize]
        };
        r
    };
    assert!(
        !kui_widgets::probe::FEEL
            .derive("readout-clear-only")
            .part(Part::READOUT, &READOUT_CLEAR_ONLY)
            .fits()
    );

    // (v) ActionPad whose Refused equals Blocked except for one more Seam layer.
    static PAD_EXTRA_SEAM_LAYERS: [Layer; 4] = [
        Layer::Face(Fill::Flat(Token::RaiseHi)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.0, Token::ShadowInsetDark)),
        Layer::Seam {
            token: Token::KeySeam,
        },
        Layer::Seam {
            token: Token::Danger,
        },
    ];
    static PAD_EXTRA_SEAM: Recipe = {
        let mut r = *kui_widgets::probe::FEEL.recipe(panels::ACTION_PAD, Finish::Neutral);
        r.states[State::Refused as usize] = StateLook {
            layers: &PAD_EXTRA_SEAM_LAYERS,
            ..r.states[State::Blocked as usize]
        };
        r
    };
    assert!(
        !with_panels_row(
            "pad-extra-seam",
            panels::ACTION_PAD,
            PartRow::all(&PAD_EXTRA_SEAM)
        )
        .fits()
    );

    // Positive controls.
    assert!(kui_widgets::probe::FEEL.fits());
    assert!(probe_a::FEEL.fits());
    assert!(probe_b::FEEL.fits());
    assert!(probe_c::FEEL.fits());
}

/// MT-D6 §11 test 2: every part × finish × state (and × position × axis for
/// positioned parts, with `part.ring()`) draws exact probe records under all
/// three probes, every live field moves between `probe_a` and `probe_b`, and
/// a `Middle` segment's flush ring is square.
#[allow(clippy::too_many_lines)]
#[test]
fn every_part_and_positioned_run_matches_probes_and_moves_every_field() {
    use kui_core::layout::SizedBox;
    use kui_core::node::{CatalogId, MountSpec, NodeKind, RecordReserve, SegmentSpec};
    use kui_core::phase::{Body, Config, PaintCx, Phases, Rd, lane};
    use kui_records::{FrameDelta, KindId};
    use kui_widgets::{PartDraw, Widget, WidgetProps, paint_part};

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct FullSwatch {
        part: Part,
        finish: Finish,
        state: State,
        ring: bool,
        position: Position,
        axis: Axis,
    }
    struct FullSwatchBody;
    impl Body for FullSwatchBody {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let s = rd.widget::<FullSwatch>();
            let recipe = s.look.recipe(rd, s.part, s.finish);
            let ring = if s.ring {
                s.part.ring().map(|r| s.look.recipe(rd, r, s.finish))
            } else {
                None
            };
            let size = cx.size();
            let draw = PartDraw::new(recipe, s.state, [0.0, 0.0, size.width, size.height])
                .run(s.position, s.axis)
                .ring(ring);
            let _ = paint_part(cx, s.look, draw);
        }
    }
    impl Widget for FullSwatch {
        type Body = FullSwatchBody;
        fn spec(&self) -> MountSpec {
            MountSpec {
                reserve: RecordReserve::NONE
                    .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 242)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            }
        }
        fn make() -> FullSwatchBody {
            FullSwatchBody
        }
    }
    #[derive(PartialEq)]
    struct Batch(Vec<FullSwatch>);
    impl Component for Batch {
        fn view(&self, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(W, H));
            ui.column().gap(4.0).show(|ui| {
                for (i, &s) in self.0.iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(s);
                    });
                }
            });
        }
    }

    let run_batch =
        |feel: &'static Feel, items: &[FullSwatch]| -> Vec<(Vec<QuadRec>, Vec<QuadRec>)> {
            let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
            let height = (items.len() as f32 * (H + 4.0) + 16.0).ceil() as u32;
            unrooted.set_viewport(200, height.max(64), 1.0);
            let themes = theme(feel).install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
            let look = themes.look();
            let mut phases = unrooted.root(themes.root(Batch(items.to_vec())));
            let mut delta = FrameDelta::new();
            phases.frame(true, &mut delta);
            delta.reset();
            phases.replay(&mut delta);

            let nodes = phases.nodes();
            let mut swatch_nodes = Vec::new();
            let mut stack = vec![phases.root()];
            while let Some(node) = stack.pop() {
                if phases.body::<FullSwatchBody>(node).is_some() {
                    swatch_nodes.push(node);
                }
                let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
                stack.extend(children.into_iter().rev());
            }
            assert_eq!(swatch_nodes.len(), items.len());

            items
                .iter()
                .zip(swatch_nodes)
                .map(|(s, node)| {
                    let write = delta
                        .segments()
                        .iter()
                        .find(|w| w.id.index() == node.index())
                        .expect("swatch segment");
                    let got: Vec<QuadRec> = delta
                        .runs_of(write)
                        .iter()
                        .filter_map(|run| delta.run_records::<QuadRec>(run))
                        .flatten()
                        .copied()
                        .collect();
                    let row = RowIndex::new(got[0].row()).expect("row");
                    let mut x = 0.0;
                    let mut y = 0.0;
                    let mut at = Some(node);
                    while let Some(cur) = at {
                        let r = phases.rect(cur).expect("rect");
                        x += r[0];
                        y += r[1];
                        at = nodes.node(cur).and_then(|n| n.parent());
                    }
                    let recipe = feel.recipe(s.part, s.finish);
                    let ring = if s.ring {
                        s.part.ring().map(|r| feel.recipe(r, s.finish))
                    } else {
                        None
                    };
                    let want = expected_at(
                        look,
                        recipe,
                        s.state,
                        ring,
                        ExpectedAt {
                            origin: [x, y],
                            row,
                            ring_row: row,
                            position: s.position,
                            axis: s.axis,
                        },
                    );
                    (got, want)
                })
                .collect()
        };

    // 1. All 26 parts × 5 finishes × 7 states (chunked per part).
    for &part in &PROBED {
        let mut items = Vec::new();
        if part.positioned() {
            for finish in Finish::ALL {
                for state in State::ALL {
                    for position in [
                        Position::Only,
                        Position::First,
                        Position::Middle,
                        Position::Last,
                    ] {
                        for axis in [Axis::Row, Axis::Column] {
                            items.push(FullSwatch {
                                part,
                                finish,
                                state,
                                ring: state == State::Idle,
                                position,
                                axis,
                            });
                        }
                    }
                }
            }
        } else {
            for finish in Finish::ALL {
                for state in State::ALL {
                    items.push(FullSwatch {
                        part,
                        finish,
                        state,
                        ring: part.ring().is_some() && state == State::Idle,
                        position: Position::Only,
                        axis: Axis::Row,
                    });
                }
            }
        }
        let res_a = run_batch(&probe_a::FEEL, &items);
        let res_b = run_batch(&probe_b::FEEL, &items);
        let res_c = run_batch(&probe_c::FEEL, &items);
        for (idx, item) in items.iter().enumerate() {
            assert_eq!(res_a[idx].0, res_a[idx].1, "probe_a {item:?}");
            assert_eq!(res_b[idx].0, res_b[idx].1, "probe_b {item:?}");
            assert_eq!(res_c[idx].0, res_c[idx].1, "probe_c {item:?}");
            assert_ne!(res_a[idx].0, res_b[idx].0, "probe_a vs probe_b {item:?}");

            let got_a = &res_a[idx].0;
            let got_b = &res_b[idx].0;
            assert_eq!(got_a.len(), got_b.len(), "record count {item:?}");
            let has_seam = item.part.positioned()
                && matches!(item.position, Position::First | Position::Middle);
            if item.part.positioned() {
                let raw_layers = probe_a::FEEL
                    .recipe(item.part, item.finish)
                    .look(item.state)
                    .layers
                    .len();
                let want_len = raw_layers - usize::from(!has_seam) + usize::from(item.ring);
                assert_eq!(got_a.len(), want_len, "seam presence {item:?}");
            }

            let kept = match (item.position, item.axis) {
                (Position::Only, _) => [true, true, true, true],
                (Position::First, Axis::Row) => [true, false, false, true],
                (Position::Last, Axis::Row) => [false, true, true, false],
                (Position::First, Axis::Column) => [true, true, false, false],
                (Position::Last, Axis::Column) => [false, false, true, true],
                (Position::Middle, _) => [false, false, false, false],
            };
            let seam_idx = has_seam.then_some(got_a.len() - 1 - usize::from(item.ring));
            for (r_i, (qa, qb)) in got_a.iter().zip(got_b).enumerate() {
                let what = format!("{item:?} record {r_i}");
                let ra = qa.radii_f32();
                let rb = qb.radii_f32();
                if Some(r_i) == seam_idx {
                    // Seam quad: square, no border, thickness & colour move.
                    assert_eq!(ra, [0.0; 4], "{what}: seam square a");
                    assert_eq!(rb, [0.0; 4], "{what}: seam square b");
                    assert_eq!(qa.border_width(), 0.0, "{what}: seam borderless");
                    assert_ne!(qa.fill(), qb.fill(), "{what}: seam colour");
                    match item.axis {
                        Axis::Row => assert_ne!(qa.rect[0], qb.rect[0], "{what}: row seam_w"),
                        Axis::Column => assert_ne!(qa.rect[1], qb.rect[1], "{what}: col seam_w"),
                    }
                    continue;
                }
                for c in 0..4 {
                    if kept[c] {
                        assert_ne!(ra[c], rb[c], "{what}: kept corner {c} moves");
                    } else {
                        assert_eq!((ra[c], rb[c]), (0.0, 0.0), "{what}: masked corner {c} zero");
                    }
                }
                match qa.variant() {
                    Some(QuadVariant::Shadow) => {
                        assert!((0..4).all(|c| qa.rect[c] != qb.rect[c]), "{what}: offset");
                        assert_ne!(qa.aux & 0xffff, qb.aux & 0xffff, "{what}: sigma");
                        assert_ne!(qa.aux >> 16, qb.aux >> 16, "{what}: spread");
                        assert_ne!(qa.fill(), qb.fill(), "{what}: colour");
                    }
                    Some(QuadVariant::Rect) if qa.fill_paint() == Some(Paint::CLEAR) => {
                        assert!(
                            (0..4).all(|c| qa.rect[c] != qb.rect[c]),
                            "{what}: ring grow"
                        );
                        assert_ne!(qa.border_width(), qb.border_width(), "{what}: ring width");
                        assert_ne!(qa.border(), qb.border(), "{what}: ring colour");
                    }
                    Some(QuadVariant::Rect) => {
                        assert_ne!(qa.fill(), qb.fill(), "{what}: face colour");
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
                    None => panic!("{what}: reserved variant"),
                }
            }

            // Check Middle segment's flush ring is strictly square.
            if item.part.positioned() && item.position == Position::Middle && item.ring {
                let ring_quad = got_a.last().expect("flush ring last");
                assert_eq!(ring_quad.fill_paint(), Some(Paint::CLEAR));
                assert_eq!(
                    ring_quad.radii_f32(),
                    [0.0; 4],
                    "Middle ring must be square"
                );
            }
        }
    }
}

/// MT-D6 §11 test 5: incremental equals fresh for a swatch tree holding all
/// 26 parts across scheme, palette, feel, scoped override, and a position cell
/// change (`Last` -> `Middle` and `Row` -> `Column`).
#[allow(clippy::too_many_lines)]
#[test]
fn incremental_equals_fresh_across_all_26_parts_and_position_cell() {
    use kui_core::cells::Local;
    use kui_core::layout::SizedBox;
    use kui_core::node::{CatalogId, MountSpec, NodeKind, RecordReserve, SegmentSpec};
    use kui_core::phase::{
        BUILD, Body, Config, MEASURE, PAINT, PLACE, PaintCx, Phases, Rd, StateId, lane,
    };
    use kui_core::state;
    use kui_records::{FrameDelta, KindId, PaletteEntry, RowLocal};
    use kui_widgets::theme::Srgb;
    use kui_widgets::{PartDraw, Widget, WidgetProps, paint_part};

    state! {
        struct PosModel {
            pos: Local<(Position, Axis)>,
            scoped: Local<Option<Look>>,
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct PartTile {
        part: Part,
        pos_state: Option<StateId<PosModel>>,
    }
    struct PartTileBody;
    impl Body for PartTileBody {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let t = rd.widget::<PartTile>();
            let recipe = t.look.recipe(rd, t.part, Finish::Warning);
            let size = cx.size();
            let mut draw =
                PartDraw::new(recipe, State::Refused, [0.0, 0.0, size.width, size.height]);
            if let Some(st) = t.pos_state {
                let (pos, axis) = *rd.local(&rd.state(st).pos);
                draw = draw.run(pos, axis);
            }
            let _ = paint_part(cx, t.look, draw);
        }
    }
    impl Widget for PartTile {
        type Body = PartTileBody;
        fn spec(&self) -> MountSpec {
            MountSpec {
                reserve: RecordReserve::NONE
                    .records(KindId::Quad, Part::KEY.cap() + Part::FOCUS_RING.cap()),
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 243)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            }
        }
        fn make() -> PartTileBody {
            PartTileBody
        }
    }

    #[derive(PartialEq)]
    struct AllPartsScreen(StateId<PosModel>);
    impl Component for AllPartsScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(60.0, 24.0));
            let scoped = *ui.read(&ui.state(self.0).scoped);
            ui.column().gap(2.0).show(|ui| {
                for (i, part) in PROBED.iter().copied().enumerate() {
                    let pos_state = part.positioned().then_some(self.0);
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(PartTile { part, pos_state });
                    });
                }
                if let Some(look) = scoped {
                    ui.look(look, |ui| {
                        ui.sized(fixed).key(999).show(|ui| {
                            ui.add(PartTile {
                                part: panels::ACTION_PAD,
                                pos_state: Some(self.0),
                            });
                        });
                    });
                }
            });
        }
    }

    type Snap = (
        Vec<(u32, u64, u8, u32, Vec<u8>)>,
        Vec<(u32, RowLocal)>,
        Vec<(u32, Vec<PaletteEntry>)>,
    );
    let snap = |phases: &mut Phases| -> Snap {
        let mut delta = FrameDelta::new();
        phases.replay(&mut delta);
        let segs = delta
            .segments()
            .iter()
            .map(|w| {
                let bytes = delta
                    .runs_of(w)
                    .iter()
                    .flat_map(|r| delta.run_bytes(r).to_vec())
                    .collect();
                (
                    w.id.index(),
                    w.order_key,
                    w.layer as u8,
                    w.root_row.get(),
                    bytes,
                )
            })
            .collect();
        let rows = delta.rows().iter().map(|w| (w.id.index(), w.row)).collect();
        let pal = delta
            .palette_writes()
            .iter()
            .map(|w| (w.first, delta.palette_entries(w).to_vec()))
            .collect();
        (segs, rows, pal)
    };

    let build = |t: Theme, scoped_feel: &'static Feel, pos: (Position, Axis)| {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(120, 900, 1.0);
        let themes = t.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
        let fid = themes.add_feel(&mut unrooted.lease(), scoped_feel);
        let scoped_look = themes.add_scope(&mut unrooted.lease(), Some(fid));
        let st = unrooted.lease().insert_state(|cx| PosModel {
            pos: cx.local(pos),
            scoped: cx.local(Some(scoped_look)),
        });
        let mut phases = unrooted.root(themes.root(AllPartsScreen(st)));
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        (phases, themes, st)
    };

    let scheme_b = kui_widgets::probe::SCHEME
        .derive("alt-scheme")
        .with(Token::Bg, Srgb::hex(0x22_26_30));
    let pal_b = kui_widgets::probe::PALETTE
        .derive("alt-pal")
        .with(Token::Accent, Srgb::hex(0x14_b8_a6));

    let (mut inc, themes, st) = build(
        theme(&probe_a::FEEL),
        &probe_c::FEEL,
        (Position::Last, Axis::Row),
    );
    let s_b = themes.add_scheme(&mut inc.lease(), scheme_b);
    let p_b = themes.add_palette(&mut inc.lease(), pal_b);
    let f_b = themes.add_feel(&mut inc.lease(), &probe_b::FEEL);
    let mut delta = FrameDelta::new();

    // Scheme + palette switch.
    assert!(themes.set_scheme(&mut inc.lease(), s_b));
    assert!(themes.set_palette(&mut inc.lease(), p_b));
    inc.frame(false, &mut delta);
    delta.reset();
    let (mut fresh, _, _) = build(
        Theme::new(scheme_b, pal_b, &probe_a::FEEL),
        &probe_c::FEEL,
        (Position::Last, Axis::Row),
    );
    assert_eq!(snap(&mut inc), snap(&mut fresh), "scheme+palette switch");

    // Feel switch across all 26 parts (ambient scope switches to probe_b; scoped stays probe_c).
    let before = inc.visits();
    assert!(themes.set_feel(&mut inc.lease(), f_b));
    inc.frame(false, &mut delta);
    let v = inc.visits().since(before);
    assert_eq!(v.lane(BUILD), 0);
    assert_eq!(
        v.lane(PAINT),
        PROBED_PARTS as u64,
        "all 26 ambient parts repaint, not scoped"
    );
    delta.reset();
    let (mut fresh, _, _) = build(
        Theme::new(scheme_b, pal_b, &probe_b::FEEL),
        &probe_c::FEEL,
        (Position::Last, Axis::Row),
    );
    assert_eq!(
        snap(&mut inc),
        snap(&mut fresh),
        "feel switch across 26 parts"
    );

    // Position arm: Last -> Middle (only the 4 positioned tiles repaint: 3 ambient + 1 scoped).
    let before_pos = snap(&mut inc);
    let before = inc.visits();
    inc.lease().update(st, |m, marks| {
        m.pos.set(marks, (Position::Middle, Axis::Row));
    });
    inc.frame(false, &mut delta);
    let v = inc.visits().since(before);
    assert_eq!(
        (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0, 4)
    );
    delta.reset();
    let after_mid = snap(&mut inc);
    assert_ne!(
        before_pos, after_mid,
        "control: Last -> Middle changes records"
    );
    let (mut fresh, _, _) = build(
        Theme::new(scheme_b, pal_b, &probe_b::FEEL),
        &probe_c::FEEL,
        (Position::Middle, Axis::Row),
    );
    assert_eq!(
        after_mid,
        snap(&mut fresh),
        "Last -> Middle incremental == fresh"
    );

    // Axis arm: Middle Row -> First Column.
    let before = inc.visits();
    inc.lease().update(st, |m, marks| {
        m.pos.set(marks, (Position::First, Axis::Column));
    });
    inc.frame(false, &mut delta);
    let v = inc.visits().since(before);
    assert_eq!(
        (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0, 4)
    );
    let after_col = snap(&mut inc);
    assert_ne!(
        after_mid, after_col,
        "control: Row -> Column changes records"
    );
    let (mut fresh, _, _) = build(
        Theme::new(scheme_b, pal_b, &probe_b::FEEL),
        &probe_c::FEEL,
        (Position::First, Axis::Column),
    );
    assert_eq!(
        after_col,
        snap(&mut fresh),
        "Row -> Column incremental == fresh"
    );
}

/// MT-D6 §11 test 7: `Tone` drives toned `Chip` faces via `tone.finish()`
/// (using the recipe's returned ink for non-Neutral finishes and `tone.ink()`
/// for `Plain`/`Muted`) and faceless cell inks via `tone.ink()`.
#[allow(clippy::too_many_lines)]
#[test]
fn tone_drives_chip_and_cell_inks() {
    use kui_core::layout::SizedBox;
    use kui_core::node::{CatalogId, MountSpec, NodeKind, RecordReserve, SegmentSpec};
    use kui_core::phase::{Body, Config, PaintCx, Phases, Rd, lane};
    use kui_records::{FrameDelta, KindId};
    use kui_widgets::{PartDraw, Widget, WidgetProps, paint_part};

    #[derive(Clone, Copy, PartialEq)]
    struct ChipSwatch(Tone);
    struct ChipSwatchBody;
    impl Body for ChipSwatchBody {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let s = rd.widget::<ChipSwatch>();
            let finish = s.0.finish();
            let recipe = s.look.recipe(rd, Part::CHIP, finish);
            let size = cx.size();
            let returned = paint_part(
                cx,
                s.look,
                PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]),
            );
            let ink = if finish != Finish::Neutral {
                returned
            } else {
                s.0.ink()
            };
            cx.fill_rect([0.0, 0.0, 4.0, 4.0], s.look.paint(ink));
        }
    }
    impl Widget for ChipSwatch {
        type Body = ChipSwatchBody;
        fn spec(&self) -> MountSpec {
            MountSpec {
                reserve: Part::CHIP.chassis().with_extra_quads(1),
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 244)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            }
        }
        fn make() -> ChipSwatchBody {
            ChipSwatchBody
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct CellSwatch(Tone);
    struct CellSwatchBody;
    impl Body for CellSwatchBody {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let s = rd.widget::<CellSwatch>();
            cx.fill_rect([0.0, 0.0, 4.0, 4.0], s.look.paint(s.0.ink()));
        }
    }
    impl Widget for CellSwatch {
        type Body = CellSwatchBody;
        fn spec(&self) -> MountSpec {
            MountSpec {
                reserve: RecordReserve::NONE.records(KindId::Quad, 1),
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 245)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            }
        }
        fn make() -> CellSwatchBody {
            CellSwatchBody
        }
    }

    #[derive(PartialEq)]
    struct ToneScreen;
    impl Component for ToneScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let fixed = SizedBox::fixed(Size::new(40.0, 20.0));
            ui.column().gap(2.0).show(|ui| {
                for (i, tone) in Tone::ALL.into_iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(ChipSwatch(tone));
                    });
                    ui.sized(fixed).key(100 + i as u64).show(|ui| {
                        ui.add(CellSwatch(tone));
                    });
                }
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(120, 400, 1.0);
    let themes = theme(&probe_a::FEEL).install(&mut unrooted.lease());
    let look = themes.look();
    let mut phases = unrooted.root(themes.root(ToneScreen));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    let mut segs: Vec<_> = delta.segments().iter().collect();
    segs.sort_by_key(|s| s.order_key);
    assert_eq!(segs.len(), Tone::ALL.len() * 2);

    for (i, tone) in Tone::ALL.into_iter().enumerate() {
        let chip_quads: Vec<QuadRec> = delta
            .runs_of(segs[2 * i])
            .iter()
            .filter_map(|r| delta.run_records::<QuadRec>(r))
            .flatten()
            .copied()
            .collect();
        let cell_quads: Vec<QuadRec> = delta
            .runs_of(segs[2 * i + 1])
            .iter()
            .filter_map(|r| delta.run_records::<QuadRec>(r))
            .flatten()
            .copied()
            .collect();
        let want_chip_ink = if tone.finish() != Finish::Neutral {
            probe_a::FEEL
                .recipe(Part::CHIP, tone.finish())
                .look(State::Idle)
                .ink
        } else {
            tone.ink()
        };
        assert_eq!(
            chip_quads.last().expect("chip ink quad").fill_paint(),
            Some(look.paint(want_chip_ink)),
            "Chip ink for {tone:?}"
        );
        assert_eq!(
            cell_quads[0].fill_paint(),
            Some(look.paint(tone.ink())),
            "Cell ink for {tone:?}"
        );
    }
}
