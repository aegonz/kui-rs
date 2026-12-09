//! CNC Trough's recipes for the seven kernel parts every feel gives: the key
//! in its five finishes, the focus and field rings, and the deck, bay, raised
//! and float surfaces.

use kui_widgets::Token;
use kui_widgets::feel::{
    CornerRadii, Corners, Curve, EdgeInsets, Fill, GradientAngle, Layer, Layout, MOTIONS, Press,
    Recipe, Shade, Size, StateLook, Sweep, Transition,
};

/// A standalone CNC key's room: 12 pt across and 6 pt down, at least 30 pt
/// square (shared by all four finishes of [`Part::KEY`](kui_widgets::Part::KEY)).
pub(crate) static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

/// CNC Trough's crisp vertical key travel (`transform: translateY(0.5px)`).
pub(crate) const TROUGH_PRESS: Press = Press {
    scale: 1.0,
    dy: 0.5,
};

/// CNC Trough's control motions: 0 ms press-in (prototype audit fix A),
/// 110 ms eased release and ink settle.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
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

/// Recessed solid disabled/blocked interlock (prototype lines 1791-1798).
pub(crate) const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// CNC neutral key depressed into its bezel (prototype lines 1583-1586,
/// audit fix B lines 1834-1855: crisp vertical inset shadow, zero glow halo).
const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
];

/// CNC Trough neutral key: radius 10, crisp 1 pt machined border (`Hairline`
/// at rest, `RaiseRimHover` on hover, `AccentRing` when latched), centered
/// vertical drop shadow and 1 pt sigma-0 top specular chamfer.
pub(crate) static TROUGH_KEY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        // Idle (prototype lines 1565-1572).
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
            ],
        },
        // Hover (prototype lines 1573-1577).
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            ],
        },
        // Pressed: depth only, ink stays TextStrong, hairline border (audit fix B).
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        // Selected / latched: accent ink + AccentRing border (audit fix B).
        StateLook {
            border: Token::AccentRing,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        // Disabled.
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        // Blocked.
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        // Refused (non-refusable part copies Blocked).
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const PRIMARY_GLOW: Shade = Shade::new(0.0, 6.0, 8.0, Token::AccentGlow).spread(-3.0);
const PRIMARY_DROP: Shade = Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop);
const PRIMARY_CHAMFER: Shade = Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight);

const PRIMARY_PRESSED: &[Layer] = &[
    Layer::Outer(Shade::new(0.0, 0.0, 5.0, Token::AccentGlow)),
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::PrimaryInset)),
];

/// CNC Trough Primary accent key: radius 10, vertical 180-degree accent
/// gradient, 1 pt machined rim, and sigma-0 top specular chamfer.
pub(crate) static TROUGH_PRIMARY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(PRIMARY_GLOW),
                Layer::Outer(PRIMARY_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::AccentHi,
                    to: Token::AccentLo,
                }),
                Layer::Inner(PRIMARY_CHAMFER),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(PRIMARY_GLOW),
                Layer::Outer(PRIMARY_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PrimaryHovHi,
                    to: Token::PrimaryHovLo,
                }),
                Layer::Inner(PRIMARY_CHAMFER),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: PRIMARY_PRESSED,
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: PRIMARY_PRESSED,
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
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const TINTED_DROP: Shade = Shade::new(0.0, 2.0, 2.5, Token::ShadowDrop);

const POSITIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PositivePressHi,
        to: Token::PositivePressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
];

/// CNC Trough Positive (Smoked Emerald) key (prototype lines 1614-1621 and
/// 1684-1716; bordered in CNC Trough, unlike Soft Rubber).
pub(crate) static TROUGH_POSITIVE: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInk,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PositiveHi,
                    to: Token::PositiveLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInkHover,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PositiveHoverHi,
                    to: Token::PositiveHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInkHover,
            layers: POSITIVE_PRESSED,
        },
        StateLook {
            border: Token::PositiveSheen,
            ink: Token::PositiveInkHover,
            layers: POSITIVE_PRESSED,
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
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const NEGATIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::NegativePressHi,
        to: Token::NegativePressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
];

/// CNC Trough Negative (Smoked Crimson) key (prototype lines 1614-1621 and
/// 1718-1756; bordered in CNC Trough).
pub(crate) static TROUGH_NEGATIVE: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInk,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::NegativeHi,
                    to: Token::NegativeLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInkHover,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::NegativeHoverHi,
                    to: Token::NegativeHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInkHover,
            layers: NEGATIVE_PRESSED,
        },
        StateLook {
            border: Token::NegativeSheen,
            ink: Token::NegativeInkHover,
            layers: NEGATIVE_PRESSED,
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
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

/// CNC Trough focus ring settle fade (90 ms ease-out on keyboard focus-in).
const TROUGH_RING_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition {
        ms: 90,
        curve: Curve::EaseOut,
        sweep: Sweep::Fade(0b001),
    },
];

pub(crate) static TROUGH_FOCUS_RING: Recipe = Recipe {
    motion: TROUGH_RING_MOTION,
    ..Recipe::ring(&[Layer::Ring {
        grow: 4.0,
        width: 2.0,
        token: Token::Accent,
    }])
};

pub(crate) static TROUGH_FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 2.0,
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

pub(crate) static TROUGH_DECK: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bg))], Token::Text);

/// Recessed milled bezel bay (prototype lines 1634-1637 and 1760-1764):
/// radius 11, crisp `BezelRim` 1 pt border, recessed dark inset shadow and
/// sigma-0 bottom catch-line.
pub(crate) static TROUGH_BAY: Recipe = Recipe::uniform(
    CornerRadii::all(11.0),
    1.0,
    StateLook {
        border: Token::BezelRim,
        ink: Token::Text,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        ],
    },
    &BAY_LAYOUT,
);

/// Machined raised chassis slab: radius 10, `Hairline` border, vertical
/// 180-degree gradient and crisp sigma-0 top specular chamfer.
pub(crate) static TROUGH_RAISED: Recipe = Recipe::uniform(
    CornerRadii::all(10.0),
    1.0,
    StateLook {
        border: Token::Hairline,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
            Layer::Outer(Shade::new(0.0, -1.0, 1.0, Token::ShadowLift)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    &RAISED_LAYOUT,
);

/// Machined floating panel: radius 12, `FloatRim` border, vertical gradient
/// and sigma-0 top specular catch-line.
pub(crate) static TROUGH_FLOAT: Recipe = Recipe::uniform(
    CornerRadii::all(12.0),
    1.0,
    StateLook {
        border: Token::FloatRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 24.0, 25.0, Token::FloatShadowDeep).spread(-10.0)),
            Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::FloatHi,
                to: Token::FloatLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::FloatRim)),
        ],
    },
    &FLOAT_LAYOUT,
);
