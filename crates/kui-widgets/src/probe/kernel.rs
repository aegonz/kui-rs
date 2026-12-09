//! The probe's recipes for the seven kernel parts every feel gives.

use crate::feel::{
    CornerRadii, Corners, EdgeInsets, Fill, Layer, Layout, MOTIONS, Press, Recipe, Shade, Size,
    StateLook, Transition,
};
use crate::theme::Token;

pub(crate) static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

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

const KEY_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PressHi)),
    Layer::Inner(Shade::new(2.0, 3.0, 3.0, Token::ShadowInsetDark)),
];

const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PressHi)),
    Layer::Inner(Shade::new(4.0, 5.0, 5.0, Token::ShadowInsetDark)),
];

pub(crate) static PROBE_KEY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::RaiseRim,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(4.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::ShadowLift)),
                Layer::Face(Fill::Flat(Token::RaiseHi)),
            ],
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.5, -2.5, 3.5, Token::ShadowLift)),
                Layer::Face(Fill::Flat(Token::RaiseHoverHi)),
            ],
        },
        StateLook {
            border: Token::PressRim,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::PressRim,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.985,
        dy: 0.0,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) static PROBE_PRIMARY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 6.0, 8.0, Token::AccentGlow)),
                Layer::Outer(Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Face(Fill::Flat(Token::AccentHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 6.0, 8.0, Token::AccentGlow)),
                Layer::Outer(Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Face(Fill::Flat(Token::PrimaryHovHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 0.0, 6.0, Token::AccentGlow)),
                Layer::Face(Fill::Flat(Token::PrimaryPrsHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 0.0, 6.0, Token::AccentGlow)),
                Layer::Face(Fill::Flat(Token::PrimaryPrsHi)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) static PROBE_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 4.0,
    width: 2.0,
    token: Token::Accent,
}]);

pub(crate) static PROBE_FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 3.0,
    width: 2.0,
    token: Token::Accent,
}]);

pub(crate) static PROBE_DECK: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bg))], Token::Text);

pub(crate) static PROBE_BAY: Recipe = Recipe::uniform(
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

pub(crate) static PROBE_RAISED: Recipe = Recipe::uniform(
    CornerRadii::all(12.0),
    1.0,
    StateLook {
        border: Token::RaiseRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(4.0, 6.0, 7.0, Token::ShadowDrop)),
            Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
            Layer::Face(Fill::Flat(Token::RaiseHi)),
        ],
    },
    &RAISED_LAYOUT,
);

pub(crate) static PROBE_FLOAT: Recipe = Recipe::uniform(
    CornerRadii::all(14.0),
    1.0,
    StateLook {
        border: Token::FloatRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 16.0, 18.0, Token::FloatShadowDeep).spread(-6.0)),
            Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
            Layer::Face(Fill::Flat(Token::FloatHi)),
        ],
    },
    &FLOAT_LAYOUT,
);
