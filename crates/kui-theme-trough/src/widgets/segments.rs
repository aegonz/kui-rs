//! Segment cushions, grouped and strip segments, and the segment focus ring.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, StateLook,
    Transition,
};

use crate::widgets::{
    COMPACT_INSET, COMPACT_LAYOUT, CUSHION_LAYOUT, SEG_PAL_NEGATIVE, SEG_PAL_NEUTRAL,
    SEG_PAL_POSITIVE, SEG_PAL_WARNING, STRIP_SEG_LAYOUT, SegPalette, plain_part,
};

struct SegLayers {
    idle: [Layer; 3],
    hover: [Layer; 3],
    pressed: [Layer; 3],
    selected: [Layer; 4],
}

const fn seg_layers(p: SegPalette) -> SegLayers {
    SegLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            Layer::Seam { token: Token::Seam },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(COMPACT_INSET),
            Layer::Seam { token: Token::Seam },
        ],
        selected: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(COMPACT_INSET),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, p.sel_border)),
            Layer::Seam { token: Token::Seam },
        ],
    }
}

const SEG_DISABLED_LAYERS: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(COMPACT_INSET),
    Layer::Seam { token: Token::Seam },
];

const fn seg_recipe(
    radius: f32,
    p: SegPalette,
    layers: &'static SegLayers,
    layout: &'static Layout,
) -> Recipe {
    let disabled = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: SEG_DISABLED_LAYERS,
    };
    Recipe {
        radius: Corners::all(radius),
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
            disabled,
            disabled,
            disabled,
        ],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

// Cushion bays (in-row group, standalone group, strip)
pub(crate) static TROUGH_SEG_GROUP_IN_ROW: Recipe = plain_part(
    9.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(0.0, 1.5, 2.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &Layout::NONE,
);
pub(crate) static TROUGH_SEG_GROUP: Recipe = plain_part(
    10.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 1.5, 2.5, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(1.5, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);
pub(crate) static TROUGH_STRIP: Recipe = plain_part(
    10.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 1.5, 2.5, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(1.5, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);

pub(crate) static TROUGH_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);

// Positioned segments
static SEG_LAYERS_N: SegLayers = seg_layers(SEG_PAL_NEUTRAL);
static SEG_LAYERS_P: SegLayers = seg_layers(SEG_PAL_POSITIVE);
static SEG_LAYERS_X: SegLayers = seg_layers(SEG_PAL_NEGATIVE);
static SEG_LAYERS_W: SegLayers = seg_layers(SEG_PAL_WARNING);

pub(crate) static TROUGH_GROUP_SEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEUTRAL, &SEG_LAYERS_N, &COMPACT_LAYOUT);
pub(crate) static TROUGH_GROUP_SEG_POS: Recipe =
    seg_recipe(8.0, SEG_PAL_POSITIVE, &SEG_LAYERS_P, &COMPACT_LAYOUT);
pub(crate) static TROUGH_GROUP_SEG_NEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEGATIVE, &SEG_LAYERS_X, &COMPACT_LAYOUT);
pub(crate) static TROUGH_GROUP_SEG_WARN: Recipe =
    seg_recipe(8.0, SEG_PAL_WARNING, &SEG_LAYERS_W, &COMPACT_LAYOUT);

pub(crate) static TROUGH_STRIP_SEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEUTRAL, &SEG_LAYERS_N, &STRIP_SEG_LAYOUT);
pub(crate) static TROUGH_STRIP_SEG_POS: Recipe =
    seg_recipe(8.0, SEG_PAL_POSITIVE, &SEG_LAYERS_P, &STRIP_SEG_LAYOUT);
pub(crate) static TROUGH_STRIP_SEG_NEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEGATIVE, &SEG_LAYERS_X, &STRIP_SEG_LAYOUT);
pub(crate) static TROUGH_STRIP_SEG_WARN: Recipe =
    seg_recipe(8.0, SEG_PAL_WARNING, &SEG_LAYERS_W, &STRIP_SEG_LAYOUT);
