//! Status chips, LEDs and outcome readouts.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, MOTIONS, Press, Recipe, Shade, StateLook, Transition,
};

use crate::kernel::BAY_LAYOUT;
use crate::widgets::{HINT_LAYOUT, LED_LAYOUT, plain_part};

// Status chips & LEDs (all five finishes toned; §8 addendum on existing tokens)

const fn chip_layers(angle: f32, from: Token, to: Token, inner: Token) -> [Layer; 4] {
    [
        Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(angle),
            from,
            to,
        }),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, inner)),
    ]
}

static CHIP_LAYERS_NEUTRAL: [Layer; 4] =
    chip_layers(145.0, Token::KeyFaceHi, Token::KeyFaceLo, Token::KeyLift);
static CHIP_LAYERS_PRIMARY: [Layer; 4] =
    chip_layers(160.0, Token::AccentHi, Token::AccentLo, Token::PrimaryLight);
static CHIP_LAYERS_POS: [Layer; 4] = chip_layers(
    145.0,
    Token::PositiveHi,
    Token::PositiveLo,
    Token::PositiveSheen,
);
static CHIP_LAYERS_NEG: [Layer; 4] = chip_layers(
    145.0,
    Token::NegativeHi,
    Token::NegativeLo,
    Token::NegativeSheen,
);
static CHIP_LAYERS_WARN: [Layer; 4] = chip_layers(
    145.0,
    Token::WarningHi,
    Token::WarningLo,
    Token::WarningSheen,
);

pub(crate) static RUBBER_CHIP: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::Text,
    &CHIP_LAYERS_NEUTRAL,
    &HINT_LAYOUT,
);
pub(crate) static RUBBER_CHIP_PRIMARY: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::AccentInk,
    &CHIP_LAYERS_PRIMARY,
    &HINT_LAYOUT,
);
pub(crate) static RUBBER_CHIP_POS: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::PositiveInk,
    &CHIP_LAYERS_POS,
    &HINT_LAYOUT,
);
pub(crate) static RUBBER_CHIP_NEG: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::NegativeInk,
    &CHIP_LAYERS_NEG,
    &HINT_LAYOUT,
);
pub(crate) static RUBBER_CHIP_WARN: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::WarningInk,
    &CHIP_LAYERS_WARN,
    &HINT_LAYOUT,
);

pub(crate) static RUBBER_LED: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Muted,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::ShadowLift)),
        Layer::Face(Fill::Flat(Token::Muted)),
    ],
    &LED_LAYOUT,
);
pub(crate) static RUBBER_LED_PRIMARY: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::AccentGlow)),
        Layer::Face(Fill::Flat(Token::Accent)),
    ],
    &LED_LAYOUT,
);
pub(crate) static RUBBER_LED_POS: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Success,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::SuccessGlow)),
        Layer::Face(Fill::Flat(Token::Success)),
    ],
    &LED_LAYOUT,
);
pub(crate) static RUBBER_LED_NEG: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Danger,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::DangerGlow)),
        Layer::Face(Fill::Flat(Token::Danger)),
    ],
    &LED_LAYOUT,
);
pub(crate) static RUBBER_LED_WARN: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::WarningGlow)),
        Layer::Face(Fill::Flat(Token::Warning)),
    ],
    &LED_LAYOUT,
);

// Outcome readout wells (prototype `:2092-2097`, `:2164-2167`,
// soft-rubber §2 :100, MT-D6 §4, §8, Q3)

const fn readout_recipe(ink: Token, idle: &'static [Layer], refused: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::Clear,
        ink,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 0.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

pub(crate) static RUBBER_READOUT: Recipe = readout_recipe(
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
pub(crate) static RUBBER_READOUT_POS: Recipe = readout_recipe(
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
pub(crate) static RUBBER_READOUT_NEG: Recipe = readout_recipe(
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
