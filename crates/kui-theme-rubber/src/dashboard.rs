//! Soft Rubber's recipes for the dashboard's dense-panel parts: the half row,
//! the center cell, the action bay and the action pads.
//! They are the dashboard catalog's parts ([`kui_widgets::dashboard::CATALOG`]):
//! [`DASHBOARD`] is Soft Rubber's look of that catalog.

use kui_widgets::Token;
use kui_widgets::dashboard::CATALOG;
use kui_widgets::feel::{
    CatalogLook, Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, PartRow, Press, Recipe,
    Shade, StateLook, Transition,
};

use crate::kernel::KEY_LAYOUT;
use crate::widgets::rows::{ROW_DIM, ROW_IDLE};
use crate::widgets::segments::{SEG_DISABLED, SmokedSegLayers, smoked_seg_layers};
use crate::widgets::{
    PAD_PAL_NEUTRAL, SMOKED_NEG, SMOKED_POS, SMOKED_WARN, SmokedPalette, plain_part,
};

/// Two-sided table half-row channel (`dashboard::HALF_ROW`, prototype `:1997-2021`,
/// soft-rubber §5): radius 6; hover gradient with top `KeyLift` / bottom
/// `Hairline` lines; pressed sunken `(0, 2, σ3)` + bottom `KeyLift`; selected
/// sunken channel ending in `AccentPressLo` with side `(2, 0, σ2.5)` and 3 pt
/// `Accent` inner index edge.
pub(crate) static RUBBER_HALF_ROW: Recipe = Recipe {
    radius: Corners::all(6.0),
    border_w: 0.0,
    seam_w: 0.0,
    states: [
        ROW_IDLE,
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RowHover,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::KeyLift)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::PressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::AccentPressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(2.0, 0.0, 2.5, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
                Layer::Inner(Shade::new(-3.0, 0.0, 0.0, Token::Accent)),
            ],
        },
        ROW_DIM,
        ROW_DIM,
        ROW_DIM,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const CENTER_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::TextStrong,
    layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
};

/// Selected centre cell of a two-sided row (`dashboard::CENTER_CELL`, prototype `:2032-2037`,
/// soft-rubber §5): sunken 180° `PressHi -> PressLo` with `(0, 2, σ3)` inset
/// and bottom `KeyLift` line, Persimmon `Accent` numeral.
pub(crate) static RUBBER_CENTER_CELL: Recipe = Recipe {
    radius: Corners::ZERO,
    border_w: 0.0,
    seam_w: 0.0,
    states: [
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::PressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
            ],
        },
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Action bay cushion (`dashboard::ACTION_BAY`, prototype `:1523-1528`, soft-rubber
/// §2 :68): radius 14, drop `(5, 6, σ7)`, lift `(-3.5, -3.5, σ4.5)`, inner
/// `(1.5, 1.5, σ1.5, KeyLift)`.
pub(crate) static RUBBER_ACTION_BAY: Recipe = plain_part(
    14.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
    ],
    &Layout::NONE,
);

// Action pads (`seam_w: 1.0`, `KeySeam`)

const PAD_REFUSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
    Layer::Ring {
        grow: 0.0,
        width: 2.0,
        token: Token::Danger,
    },
];

const fn pad_recipe(p: SmokedPalette, layers: &'static SmokedSegLayers) -> Recipe {
    let refused = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: PAD_REFUSED,
    };
    Recipe {
        radius: Corners::all(13.0),
        border_w: 0.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.idle,
            },
            // Soft Rubber action-pad hover changes face only: no ink change, no glow (soft-rubber §2 :78).
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.pressed,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_selected,
                layers: &layers.pressed,
            },
            SEG_DISABLED,
            SEG_DISABLED,
            refused,
        ],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static PAD_NEUTRAL_LAYERS: SmokedSegLayers = smoked_seg_layers(
    PAD_PAL_NEUTRAL,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::ShadowInsetLight),
);
static PAD_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::PositiveSheen),
);
static PAD_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::NegativeSheen),
);
static PAD_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::WarningSheen),
);

/// Action pads (`dashboard::ACTION_PAD`, prototype `:1529-1552`, `:2150-2161`,
/// soft-rubber §2 :77-80, MT-D6 §4, §8): radius 13, `seam_w: 1.0`, face-only
/// hover, key-depth pressed/staged `(5, 6, σ6.5)` + `(-3, -3, σ4)`, solid
/// recessed interlock when blocked, and interlock + 2 pt flush `Danger` ring
/// when refused.
pub(crate) static RUBBER_ACTION_PAD: Recipe = pad_recipe(PAD_PAL_NEUTRAL, &PAD_NEUTRAL_LAYERS);
pub(crate) static RUBBER_ACTION_PAD_POS: Recipe = pad_recipe(SMOKED_POS, &PAD_POS_LAYERS);
pub(crate) static RUBBER_ACTION_PAD_NEG: Recipe = pad_recipe(SMOKED_NEG, &PAD_NEG_LAYERS);
pub(crate) static RUBBER_ACTION_PAD_WARN: Recipe = pad_recipe(SMOKED_WARN, &PAD_WARN_LAYERS);

/// Soft Rubber's rows for the dashboard catalog, by local index: the half row, the
/// center cell, the action bay and the action pad.
static DASHBOARD_ROWS: [Option<PartRow>; 4] = [
    Some(PartRow::all(&RUBBER_HALF_ROW)),
    Some(PartRow::all(&RUBBER_CENTER_CELL)),
    Some(PartRow::all(&RUBBER_ACTION_BAY)),
    Some(PartRow::of([
        &RUBBER_ACTION_PAD,
        &RUBBER_ACTION_PAD,
        &RUBBER_ACTION_PAD_POS,
        &RUBBER_ACTION_PAD_NEG,
        &RUBBER_ACTION_PAD_WARN,
    ])),
];

/// Soft Rubber's look of the dashboard catalog ([`kui_widgets::dashboard::CATALOG`]),
/// which [`crate::RUBBER`] holds. An app that registers the catalog draws its
/// parts in it.
pub static DASHBOARD: CatalogLook = CatalogLook::new(&CATALOG, &DASHBOARD_ROWS);
