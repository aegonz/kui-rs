//! Segment cushions, grouped and strip segments, and the segment focus ring.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, StateLook,
    Transition,
};

use crate::widgets::{
    COMPACT_LAYOUT, SMOKED_NEG, SMOKED_POS, SMOKED_WARN, STRIP_SEG_LAYOUT, SmokedPalette,
    plain_part,
};

// Cushion shells (in-row group, standalone group, windowed strip)

/// In-row segmented group cushion (`Part::SEGMENT_GROUP_IN_ROW`, prototype `:1874`,
/// soft-rubber §2 :67, MT-D6 §5/§8): keeps standalone group radius 13 with
/// compact in-row shadows `(2, 3, σ3)` / `(-1.5, -1.5, σ2)` / `(±1, ±1, σ1)`.
pub(crate) static RUBBER_SEG_GROUP_IN_ROW: Recipe = plain_part(
    13.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(2.0, 3.0, 3.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.0, -1.0, 1.0, Token::KeyShadeGroup)),
    ],
    &Layout::NONE,
);

/// Standalone segmented group cushion (`Part::SEGMENT_GROUP`, prototype
/// `:1366-1370`, soft-rubber §2 :65): radius 13, drop `(3.5, 4.5, σ5)`, lift
/// `(-2.5, -2.5, σ3.5)`, mirrored inners `(±1.5, ±1.5, σ1.5)`.
pub(crate) static RUBBER_SEG_GROUP: Recipe = plain_part(
    13.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(3.5, 4.5, 5.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.5, -2.5, 3.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShadeGroup)),
    ],
    &Layout::NONE,
);

/// Windowed strip cushion (`Part::STRIP`, prototype `:1929-1933`, soft-rubber
/// §2 :66): radius 11, drop `(3, 4, σ4.5)`, lift `(-2, -2, σ3)`, mirrored
/// inners `(±1.5, ±1.5, σ1.5)` with `KeyShadeStrip`.
pub(crate) static RUBBER_STRIP: Recipe = plain_part(
    11.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShadeStrip)),
    ],
    &Layout::NONE,
);

/// Flush inside focus ring for segments and action pads (`Part::SEGMENT_RING`,
/// prototype `:1862-1864`, soft-rubber §3 :115): `grow: 0.0`, 2 pt `Accent`,
/// instant motion.
pub(crate) static RUBBER_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);

// Positioned segments (`seam_w: 1.0`, `KeySeam`)

const SEG_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

pub(crate) const SEG_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: SEG_INTERLOCK,
};

const GROUP_SEG_NEUTRAL_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 3.5, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

/// Neutral group segment (`Part::GROUP_SEGMENT`, prototype `:1372-1418`,
/// soft-rubber §2 :71-73): radius 12, transparent idle face with 1 pt left
/// `KeyLiftSeam` catch-line and right `KeySeam`, hover gradient, and
/// `(4.5, 5.5, σ5.5)` / `(-3, -3, σ3.5)` pressed/selected inners.
pub(crate) static RUBBER_GROUP_SEG: Recipe = Recipe {
    radius: Corners::all(12.0),
    border_w: 0.0,
    seam_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::Text,
            layers: &[
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::Clear,
                }),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: GROUP_SEG_NEUTRAL_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: GROUP_SEG_NEUTRAL_PRESSED,
        },
        SEG_DISABLED,
        SEG_DISABLED,
        SEG_DISABLED,
    ],
    layout: &COMPACT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) struct SmokedSegLayers {
    pub(crate) idle: [Layer; 3],
    pub(crate) hover: [Layer; 3],
    pub(crate) pressed: [Layer; 4],
}

pub(crate) const fn smoked_seg_layers(
    p: SmokedPalette,
    dark_in: Shade,
    light_in: Shade,
) -> SmokedSegLayers {
    SmokedSegLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(1.5, 1.5, 1.5, p.sheen)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(1.5, 1.5, 1.5, p.sheen)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.prs_hi,
                to: p.prs_lo,
            }),
            Layer::Inner(dark_in),
            Layer::Inner(light_in),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    }
}

const fn smoked_seg_recipe(
    radius: f32,
    p: SmokedPalette,
    layers: &'static SmokedSegLayers,
    layout: &'static Layout,
) -> Recipe {
    Recipe {
        radius: Corners::all(radius),
        border_w: 0.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.idle,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_hover,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.pressed,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_selected,
                layers: &layers.pressed,
            },
            SEG_DISABLED,
            SEG_DISABLED,
            SEG_DISABLED,
        ],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static GROUP_SEG_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::PositiveSheen),
);
static GROUP_SEG_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::NegativeSheen),
);
static GROUP_SEG_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::WarningSheen),
);

/// Smoked `GROUP_SEGMENT` finishes (`Positive`, `Negative`, `Warning`;
/// prototype `:1450-1466`, `:1506-1520`, soft-rubber §2 :76): inner sheen
/// `(1.5, 1.5, σ1.5)` replaces `KeyLiftSeam`, keeping `KeySeam` on trailing
/// edges.
pub(crate) static RUBBER_GROUP_SEG_POS: Recipe =
    smoked_seg_recipe(12.0, SMOKED_POS, &GROUP_SEG_POS_LAYERS, &COMPACT_LAYOUT);
pub(crate) static RUBBER_GROUP_SEG_NEG: Recipe =
    smoked_seg_recipe(12.0, SMOKED_NEG, &GROUP_SEG_NEG_LAYERS, &COMPACT_LAYOUT);
pub(crate) static RUBBER_GROUP_SEG_WARN: Recipe =
    smoked_seg_recipe(12.0, SMOKED_WARN, &GROUP_SEG_WARN_LAYERS, &COMPACT_LAYOUT);

const STRIP_SEG_NEUTRAL_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-2.0, -2.0, 2.5, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

/// Neutral windowed strip segment (`Part::STRIP_SEGMENT`, prototype `:1934-1952`,
/// soft-rubber §2 :75): radius 11, `KeyLiftStrip` catch-line, and
/// `(3, 4, σ4.5)` / `(-2, -2, σ2.5)` pressed/selected inners.
pub(crate) static RUBBER_STRIP_SEG: Recipe = Recipe {
    radius: Corners::all(11.0),
    border_w: 0.0,
    seam_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftStrip)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::Clear,
                }),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftStrip)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: STRIP_SEG_NEUTRAL_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: STRIP_SEG_NEUTRAL_PRESSED,
        },
        SEG_DISABLED,
        SEG_DISABLED,
        SEG_DISABLED,
    ],
    layout: &STRIP_SEG_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

static STRIP_SEG_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::PositiveSheen),
);
static STRIP_SEG_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::NegativeSheen),
);
static STRIP_SEG_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::WarningSheen),
);

pub(crate) static RUBBER_STRIP_SEG_POS: Recipe =
    smoked_seg_recipe(11.0, SMOKED_POS, &STRIP_SEG_POS_LAYERS, &STRIP_SEG_LAYOUT);
pub(crate) static RUBBER_STRIP_SEG_NEG: Recipe =
    smoked_seg_recipe(11.0, SMOKED_NEG, &STRIP_SEG_NEG_LAYERS, &STRIP_SEG_LAYOUT);
pub(crate) static RUBBER_STRIP_SEG_WARN: Recipe =
    smoked_seg_recipe(11.0, SMOKED_WARN, &STRIP_SEG_WARN_LAYERS, &STRIP_SEG_LAYOUT);
