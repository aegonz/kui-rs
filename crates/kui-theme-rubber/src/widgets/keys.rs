//! The micro key, the strip key and the key hint.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, MOTIONS, Press, Recipe, Shade, StateLook, Transition,
};

use crate::kernel::{INTERLOCK, KEY_PRESSED};
use crate::widgets::{COMPACT_LAYOUT, HINT_LAYOUT, STRIP_KEY_LAYOUT};

/// Micro button (`Part::MICRO_KEY`, prototype `:1314-1355`, soft-rubber §2 :60):
/// radius 8, micro shadows `(3, 4, σ4)` / `(-2, -2, σ2.5)` / `(1, 1, σ1)` kept
/// on hover (recorded deviation), key-depth pressed/selected with `scale 0.982`
/// applied immediately on `row(0)` (instant motion until S-anim), and recessed
/// interlock when disabled.
pub(crate) static RUBBER_MICRO_KEY: Recipe = Recipe {
    radius: Corners::all(8.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &COMPACT_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

const STRIP_KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-2.0, -2.0, 2.5, Token::ShadowInsetLight)),
];

/// Windowed strip page key (`Part::STRIP_KEY`, prototype `:1954-1963`,
/// soft-rubber §2 :66, MT-D6 §8, Q1): `STRIP` cushion without under-shade at
/// idle (radius 11), `Press::NONE` (0 Props on press/release per Test 9b),
/// outside `FOCUS_RING`.
pub(crate) static RUBBER_STRIP_KEY: Recipe = Recipe {
    radius: Corners::all(11.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::Text,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: STRIP_KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: STRIP_KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &STRIP_KEY_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const HINT_IDLE: StateLook = StateLook {
    border: Token::PressRim,
    ink: Token::Muted,
    layers: &[
        Layer::Outer(Shade::new(0.0, 1.0, 0.0, Token::ShadowLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(160.0),
            from: Token::PressHi,
            to: Token::PressLo,
        }),
        Layer::Inner(Shade::new(1.5, 2.0, 2.0, Token::ShadowInsetDark)),
    ],
};
const HINT_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: INTERLOCK,
};

/// Recessed hint keycap socket (`Part::HINT`, prototype `:1262-1267`,
/// soft-rubber §2 :90, MT-D6 Q3): radius 4, 160° `PressHi -> PressLo`, 1 pt
/// `PressRim` border, inner `(1.5, 2, σ2, ShadowInsetDark)` and 1 pt bottom
/// `ShadowLift`; disabled uses the recessed interlock (no opacity fade).
pub(crate) static RUBBER_HINT: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_DISABLED,
        HINT_DISABLED,
        HINT_DISABLED,
    ],
    layout: &HINT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};
