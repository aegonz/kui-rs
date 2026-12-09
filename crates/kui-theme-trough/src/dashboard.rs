//! CNC Trough's recipes for the dashboard's dense-panel parts: the half row,
//! the center cell, the action bay and the action pads.
//! They are the dashboard catalog's parts ([`kui_widgets::dashboard::CATALOG`]):
//! [`DASHBOARD`] is CNC Trough's look of that catalog.

use kui_widgets::Token;
use kui_widgets::dashboard::CATALOG;
use kui_widgets::feel::{
    CatalogLook, Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, PartRow, Press, Recipe,
    Shade, StateLook, Transition,
};

use crate::kernel::KEY_LAYOUT;
use crate::widgets::rows::ROW_IDLE;
use crate::widgets::{
    COMPACT_INSET, CUSHION_LAYOUT, PAD_INSET, SEG_PAL_NEGATIVE, SEG_PAL_NEUTRAL, SEG_PAL_POSITIVE,
    SEG_PAL_WARNING, SegPalette, plain_part,
};

struct PadLayers {
    idle: [Layer; 4],
    hover: [Layer; 4],
    pressed: [Layer; 3],
    selected: [Layer; 4],
}

const fn pad_layers(p: SegPalette) -> PadLayers {
    PadLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
            Layer::Inner(Shade::new(1.0, 0.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            Layer::Inner(Shade::new(1.0, 0.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(PAD_INSET),
            Layer::Seam { token: Token::Seam },
        ],
        selected: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(PAD_INSET),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, p.sel_border)),
            Layer::Seam { token: Token::Seam },
        ],
    }
}

const PAD_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(Shade::new(2.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    Layer::Seam { token: Token::Seam },
];

const PAD_REFUSED: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(Shade::new(2.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    Layer::Seam { token: Token::Seam },
    Layer::Ring {
        grow: 0.0,
        width: 2.0,
        token: Token::Danger,
    },
];

const fn pad_recipe(p: SegPalette, layers: &'static PadLayers) -> Recipe {
    let blocked = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: PAD_INTERLOCK,
    };
    let refused = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: PAD_REFUSED,
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 1.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Hairline,
                ink: p.ink,
                layers: &layers.idle,
            },
            StateLook {
                border: Token::RaiseRimHover,
                ink: p.ink_hover,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Hairline,
                ink: p.ink_hover,
                layers: &layers.pressed,
            },
            StateLook {
                border: p.sel_border,
                ink: p.ink_selected,
                layers: &layers.selected,
            },
            blocked,
            blocked,
            refused,
        ],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

pub(crate) static TROUGH_HALF_ROW: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        ROW_IDLE,
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[Layer::Face(Fill::Flat(Token::RowHover))],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Flat(Token::PressHi)),
                Layer::Inner(COMPACT_INSET),
            ],
        },
        StateLook {
            border: Token::AccentRing,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Flat(Token::AccentSoft)),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
                Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::Accent)),
            ],
        },
        ROW_IDLE,
        ROW_IDLE,
        ROW_IDLE,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const CENTER_IDLE: StateLook = StateLook {
    border: Token::Hairline,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bay))],
};

pub(crate) static TROUGH_CENTER_CELL: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
        StateLook {
            border: Token::AccentRing,
            ink: Token::Accent,
            layers: &[
                Layer::Face(Fill::Flat(Token::AccentSoft)),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Accent)),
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

// Cushion bay (action bay)
pub(crate) static TROUGH_ACTION_BAY: Recipe = plain_part(
    12.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 2.0, 3.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);

// Action pads
static PAD_LAYERS_N: PadLayers = pad_layers(SEG_PAL_NEUTRAL);
static PAD_LAYERS_P: PadLayers = pad_layers(SEG_PAL_POSITIVE);
static PAD_LAYERS_X: PadLayers = pad_layers(SEG_PAL_NEGATIVE);
static PAD_LAYERS_W: PadLayers = pad_layers(SEG_PAL_WARNING);

pub(crate) static TROUGH_ACTION_PAD: Recipe = pad_recipe(SEG_PAL_NEUTRAL, &PAD_LAYERS_N);
pub(crate) static TROUGH_ACTION_PAD_POS: Recipe = pad_recipe(SEG_PAL_POSITIVE, &PAD_LAYERS_P);
pub(crate) static TROUGH_ACTION_PAD_NEG: Recipe = pad_recipe(SEG_PAL_NEGATIVE, &PAD_LAYERS_X);
pub(crate) static TROUGH_ACTION_PAD_WARN: Recipe = pad_recipe(SEG_PAL_WARNING, &PAD_LAYERS_W);

/// CNC Trough's rows for the dashboard catalog, by local index: the half row, the
/// center cell, the action bay and the action pad.
static DASHBOARD_ROWS: [Option<PartRow>; 4] = [
    Some(PartRow::all(&TROUGH_HALF_ROW)),
    Some(PartRow::all(&TROUGH_CENTER_CELL)),
    Some(PartRow::all(&TROUGH_ACTION_BAY)),
    Some(PartRow::of([
        &TROUGH_ACTION_PAD,
        &TROUGH_ACTION_PAD,
        &TROUGH_ACTION_PAD_POS,
        &TROUGH_ACTION_PAD_NEG,
        &TROUGH_ACTION_PAD_WARN,
    ])),
];

/// CNC Trough's look of the dashboard catalog ([`kui_widgets::dashboard::CATALOG`]),
/// which [`crate::TROUGH`] holds. An app that registers the catalog draws its
/// parts in it.
pub static DASHBOARD: CatalogLook = CatalogLook::new(&CATALOG, &DASHBOARD_ROWS);
