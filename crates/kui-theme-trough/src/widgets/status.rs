//! Status chips, LEDs, outcome readouts, notices and loading blocks.

use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, Size, StateLook,
    Transition,
};
use kui_widgets::{NOTICE_INSETS, Token};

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

// Notices: a status chip's machined face at a strip's size. Each ink is the
// one `kui_widgets::notice_ink` gives the notice's glyph and text on that
// face.

/// A notice's room: the widget's own padding ([`NOTICE_INSETS`]), which a
/// notice keeps whatever its recipe says (its build cannot read the recipe).
static NOTICE_LAYOUT: Layout = Layout {
    insets: NOTICE_INSETS,
    min: Size::ZERO,
};

/// A notice face of the tone whose face runs `from` to `to` under `sheen`.
const fn notice_layers(from: Token, to: Token, sheen: Token) -> [Layer; 2] {
    [
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from,
            to,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, sheen)),
    ]
}

static NOTICE_LAYERS_NEUTRAL: [Layer; 2] =
    notice_layers(Token::RaiseHi, Token::RaiseLo, Token::RaiseRim);
static NOTICE_LAYERS_PRIMARY: [Layer; 2] =
    notice_layers(Token::AccentHi, Token::AccentLo, Token::PrimaryRim);
static NOTICE_LAYERS_POS: [Layer; 2] =
    notice_layers(Token::PositiveHi, Token::PositiveLo, Token::PositiveSheen);
static NOTICE_LAYERS_NEG: [Layer; 2] =
    notice_layers(Token::NegativeHi, Token::NegativeLo, Token::NegativeSheen);
static NOTICE_LAYERS_WARN: [Layer; 2] =
    notice_layers(Token::WarningHi, Token::WarningLo, Token::WarningSheen);

pub(crate) static TROUGH_NOTICE: Recipe = plain_part(
    8.0,
    1.0,
    Token::Hairline,
    Token::Text,
    &NOTICE_LAYERS_NEUTRAL,
    &NOTICE_LAYOUT,
);
pub(crate) static TROUGH_NOTICE_PRIMARY: Recipe = plain_part(
    8.0,
    1.0,
    Token::PrimaryRim,
    Token::AccentInk,
    &NOTICE_LAYERS_PRIMARY,
    &NOTICE_LAYOUT,
);
pub(crate) static TROUGH_NOTICE_POS: Recipe = plain_part(
    8.0,
    1.0,
    Token::Hairline,
    Token::PositiveInk,
    &NOTICE_LAYERS_POS,
    &NOTICE_LAYOUT,
);
pub(crate) static TROUGH_NOTICE_NEG: Recipe = plain_part(
    8.0,
    1.0,
    Token::Hairline,
    Token::NegativeInk,
    &NOTICE_LAYERS_NEG,
    &NOTICE_LAYOUT,
);
pub(crate) static TROUGH_NOTICE_WARN: Recipe = plain_part(
    8.0,
    1.0,
    Token::Hairline,
    Token::WarningInk,
    &NOTICE_LAYERS_WARN,
    &NOTICE_LAYOUT,
);

/// A loading block: a flat bay, still.
pub(crate) static TROUGH_SKELETON: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Muted,
    &[Layer::Face(Fill::Flat(Token::Bay))],
    &kui_widgets::catalog::room::NONE,
);
