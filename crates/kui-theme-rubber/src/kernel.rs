//! Soft Rubber's recipes for the seven kernel parts every feel gives: the key
//! in its five finishes, the focus and field rings, and the deck, bay, raised
//! and float surfaces.

use kui_widgets::Token;
use kui_widgets::feel::{
    CornerRadii, Corners, Curve, EdgeInsets, Fill, GradientAngle, Layer, Layout, MOTIONS, Press,
    Recipe, Shade, Size, StateLook, Sweep, Transition,
};

/// A standalone key's room: 12 pt across and 6 pt down, at least 30 pt square.
pub(crate) static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

/// Soft Rubber's spring-back curve.
const SPRING: Curve = Curve::Bezier([0.22, 1.0, 0.36, 1.0]);

/// The rubber key's motions.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: SPRING,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// The Primary dome's motions.
const DOME_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: SPRING,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// Soft Rubber's recessed interlock: every control's disabled and blocked look.
pub(crate) const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// The rubber key held down: depth only.
pub(crate) const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.5, -3.5, 4.0, Token::ShadowInsetLight)),
];

/// Soft Rubber's neutral key, radius 13, transparent 1 pt border.
pub(crate) static RUBBER_KEY: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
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
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

const DOME_GLOW: Shade = Shade::new(0.0, 8.0, 10.0, Token::AccentGlow).spread(-4.0);
const DOME_DROP: Shade = Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop);
const DOME_LIGHT: Shade = Shade::new(0.0, 1.0, 0.5, Token::PrimaryLight);

const DOME_PRESSED: &[Layer] = &[
    Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::AccentGlow)),
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(160.0),
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::PrimaryInset)),
];

/// Solid Primary accent dome, radius 13 under Soft Rubber.
pub(crate) static RUBBER_DOME: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(160.0),
                    from: Token::AccentHi,
                    to: Token::AccentLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(160.0),
                    from: Token::PrimaryHovHi,
                    to: Token::PrimaryHovLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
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
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: DOME_MOTION,
};

const RUBBER_POSITIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PositivePressHi,
        to: Token::PositivePressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 4.0, Token::PositiveSheen)),
];

/// Soft Rubber × Smoked Emerald (`Finish::Positive`) key: radius 13, borderless
/// pillowed chassis with emerald tint, hover glow, and sheen.
pub(crate) static RUBBER_POSITIVE: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInk,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::PositiveHi,
                    to: Token::PositiveLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::PositiveSheen)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::TintShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
                Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::SuccessGlow).spread(-5.0)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::PositiveHoverHi,
                    to: Token::PositiveHoverLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: RUBBER_POSITIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: RUBBER_POSITIVE_PRESSED,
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
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

const RUBBER_NEGATIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::NegativePressHi,
        to: Token::NegativePressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 4.0, Token::NegativeSheen)),
];

/// Soft Rubber × Smoked Crimson (`Finish::Negative`) key: radius 13, borderless
/// pillowed chassis with crimson tint, hover glow, and sheen.
pub(crate) static RUBBER_NEGATIVE: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInk,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::NegativeHi,
                    to: Token::NegativeLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::NegativeSheen)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::TintShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
                Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::DangerGlow).spread(-5.0)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::NegativeHoverHi,
                    to: Token::NegativeHoverLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: RUBBER_NEGATIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: RUBBER_NEGATIVE_PRESSED,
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
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

/// Focus ring settle fade (110 ms ease on keyboard focus-in).
const RING_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Fade(0b001),
    },
];

pub(crate) static FOCUS_RING: Recipe = Recipe {
    motion: RING_MOTION,
    ..Recipe::ring(&[Layer::Ring {
        grow: 4.0,
        width: 2.0,
        token: Token::Accent,
    }])
};

pub(crate) static FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 3.0,
    width: 2.0,
    token: Token::Accent,
}]);

pub(crate) static BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(8.0),
    min: Size::ZERO,
};

static RAISED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

static FLOAT_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

pub(crate) static RUBBER_DECK: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bg))], Token::Text);

pub(crate) static RUBBER_BAY: Recipe = Recipe::uniform(
    CornerRadii::all(10.0),
    1.0,
    StateLook {
        border: Token::PressRim,
        ink: Token::Text,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
            Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::ShadowInsetLight)),
        ],
    },
    &BAY_LAYOUT,
);

pub(crate) static RUBBER_RAISED: Recipe = Recipe::uniform(
    CornerRadii::all(12.0),
    1.0,
    StateLook {
        border: Token::RaiseRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(5.0, 7.0, 8.0, Token::ShadowDrop)),
            Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    &RAISED_LAYOUT,
);

pub(crate) static RUBBER_FLOAT: Recipe = Recipe::uniform(
    CornerRadii::all(14.0),
    1.0,
    StateLook {
        border: Token::FloatRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 24.0, 25.0, Token::FloatShadowDeep).spread(-10.0)),
            Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(155.0),
                from: Token::FloatHi,
                to: Token::FloatLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::FloatRim)),
        ],
    },
    &FLOAT_LAYOUT,
);
