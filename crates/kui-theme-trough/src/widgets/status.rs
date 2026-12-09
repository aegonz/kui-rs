//! Status chips, LEDs and outcome readouts.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, MOTIONS, Press, Recipe, Shade, StateLook, Transition,
};

use crate::kernel::BAY_LAYOUT;
use crate::widgets::{HINT_LAYOUT, LED_LAYOUT, plain_part};

const fn readout_recipe(ink: Token, idle: &'static [Layer], refused: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::BezelRim,
        ink,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(9.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

// Status chips (all five finishes toned; each toned ink differs from Neutral's TextStrong)
pub(crate) static TROUGH_CHIP: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::TextStrong,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
    &HINT_LAYOUT,
);
pub(crate) static TROUGH_CHIP_PRIMARY: Recipe = plain_part(
    7.0,
    1.0,
    Token::PrimaryRim,
    Token::AccentInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::AccentHi,
            to: Token::AccentLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryRim)),
    ],
    &HINT_LAYOUT,
);
pub(crate) static TROUGH_CHIP_POS: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::PositiveHi,
            to: Token::PositiveLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PositiveSheen)),
    ],
    &HINT_LAYOUT,
);
pub(crate) static TROUGH_CHIP_NEG: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::NegativeHi,
            to: Token::NegativeLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::NegativeSheen)),
    ],
    &HINT_LAYOUT,
);
pub(crate) static TROUGH_CHIP_WARN: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::WarningInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::WarningHi,
            to: Token::WarningLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::WarningSheen)),
    ],
    &HINT_LAYOUT,
);

// Status LEDs (all five finishes toned; pip + glow)
pub(crate) static TROUGH_LED: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Muted,
    &[
        Layer::Face(Fill::Flat(Token::Muted)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
    &LED_LAYOUT,
);
pub(crate) static TROUGH_LED_PRIMARY: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::AccentGlow)),
        Layer::Face(Fill::Flat(Token::Accent)),
    ],
    &LED_LAYOUT,
);
pub(crate) static TROUGH_LED_POS: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Success,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::SuccessGlow)),
        Layer::Face(Fill::Flat(Token::Success)),
    ],
    &LED_LAYOUT,
);
pub(crate) static TROUGH_LED_NEG: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Danger,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::DangerGlow)),
        Layer::Face(Fill::Flat(Token::Danger)),
    ],
    &LED_LAYOUT,
);
pub(crate) static TROUGH_LED_WARN: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::WarningGlow)),
        Layer::Face(Fill::Flat(Token::Warning)),
    ],
    &LED_LAYOUT,
);

// Outcome readout wells (refusable; Positive/Negative tone the 3 pt side edge)
pub(crate) static TROUGH_READOUT: Recipe = readout_recipe(
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
pub(crate) static TROUGH_READOUT_POS: Recipe = readout_recipe(
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
pub(crate) static TROUGH_READOUT_NEG: Recipe = readout_recipe(
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
