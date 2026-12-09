//! The micro key, the strip key and the key hint.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, MOTIONS, Press, Recipe, STATES, Shade, StateLook,
    Transition,
};

use crate::kernel::{INTERLOCK, TROUGH_PRESS};
use crate::widgets::{COMPACT_DROP, COMPACT_INSET, COMPACT_LAYOUT, HINT_LAYOUT};

const COMPACT_KEY_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: INTERLOCK,
};

const COMPACT_KEY_STATES: [StateLook; STATES] = [
    StateLook {
        border: Token::Hairline,
        ink: Token::TextStrong,
        layers: &[
            Layer::Outer(COMPACT_DROP),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    StateLook {
        border: Token::RaiseRimHover,
        ink: Token::TextStrong,
        layers: &[
            Layer::Outer(COMPACT_DROP),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHoverHi,
                to: Token::RaiseHoverLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
        ],
    },
    StateLook {
        border: Token::Hairline,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PressHi,
                to: Token::PressLo,
            }),
            Layer::Inner(COMPACT_INSET),
        ],
    },
    StateLook {
        border: Token::AccentRing,
        ink: Token::Accent,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PressHi,
                to: Token::PressLo,
            }),
            Layer::Inner(COMPACT_INSET),
        ],
    },
    COMPACT_KEY_DISABLED,
    COMPACT_KEY_DISABLED,
    COMPACT_KEY_DISABLED,
];

pub(crate) static TROUGH_MICRO_KEY: Recipe = Recipe {
    radius: Corners::all(7.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: COMPACT_KEY_STATES,
    layout: &COMPACT_LAYOUT,
    press: TROUGH_PRESS,
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) static TROUGH_STRIP_KEY: Recipe = Recipe {
    radius: Corners::all(8.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: COMPACT_KEY_STATES,
    layout: &COMPACT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const HINT_IDLE: StateLook = StateLook {
    border: Token::Hairline,
    ink: Token::Muted,
    layers: &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
    ],
};

pub(crate) static TROUGH_HINT: Recipe = Recipe {
    radius: Corners::all(5.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        COMPACT_KEY_DISABLED,
        COMPACT_KEY_DISABLED,
        COMPACT_KEY_DISABLED,
    ],
    layout: &HINT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};
