//! The form controls' parts: the checkbox's box, a radio button's circle,
//! and the groove, fill and knob of a switch, a slider and a progress bar.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Curve, EdgeInsets, Fill, GradientAngle, Layer, Layout, MOTIONS, Motion, Press, Recipe,
    Shade, Size, StateLook, Sweep, Transition,
};

use crate::kernel::INTERLOCK;

/// A checkbox's box: 18 points square, no padding (the catalog's room).
static CHECK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(18.0, 18.0),
};

/// The off box: a small recessed well, as the interlock is, but on the
/// pressed face's stops so it reads as a place to click, not as disabled.
const CHECK_WELL: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(1.5, 2.0, 2.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::ShadowInsetLight)),
];

/// The on box: the accent's face, lit from the top left.
const CHECK_FILLED: &[Layer] = &[
    Layer::Outer(Shade::new(1.0, 1.5, 2.0, Token::ShadowDrop)),
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::AccentHi,
        to: Token::AccentLo,
    }),
    Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight)),
];

/// The off look in every state: a well, its rim lit on hover, deeper
/// when held, the interlock when disabled.
const fn check_off(selected: StateLook) -> [StateLook; 7] {
    [
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: CHECK_WELL,
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: CHECK_WELL,
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: INTERLOCK,
        },
        selected,
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
    ]
}

/// A box drawn `selected` (on or mixed): the accent face with its glyph
/// in the accent's ink.
const CHECK_ON: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::AccentInk,
    layers: CHECK_FILLED,
};

/// The checkbox's box, off (`Part::CHECK`, `Finish::Neutral`): a recessed
/// well of radius 5 with a hairline rim; selected, the accent's face.
pub(crate) static RUBBER_CHECK: Recipe = Recipe {
    radius: Corners::all(5.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: check_off(CHECK_ON),
    layout: &CHECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// The checkbox's box, on or mixed (`Part::CHECK`, `Finish::Primary`): the
/// accent's face, drawn `selected` whatever the pointer does (an on box
/// shows no hover or press); disabled, the interlock, its glyph muted.
pub(crate) static RUBBER_CHECK_PRIMARY: Recipe = Recipe {
    radius: Corners::all(5.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        CHECK_ON,
        CHECK_ON,
        CHECK_ON,
        CHECK_ON,
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Muted,
            layers: INTERLOCK,
        },
    ],
    layout: &CHECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// The groove of a switch, a slider and a progress bar, whatever their
/// thickness: no size of its own (the catalog's room), its ends round.
static GROOVE_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(4.0, 4.0),
};

/// Radii past any control's half height: the ends of a groove are round
/// at every thickness.
const ROUND: Corners = Corners::all(32.0);

/// A part with one look, and another when it is disabled, refused or
/// blocked: a groove and its fill never answer the pointer themselves.
const fn still(look: StateLook, off: StateLook, layout: &'static Layout) -> Recipe {
    Recipe {
        radius: ROUND,
        border_w: 1.0,
        seam_w: 0.0,
        states: [look, look, look, look, off, off, off],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

/// The groove (`Part::TRACK`): a recessed well, as the
/// checkbox's.
pub(crate) static RUBBER_TRACK: Recipe = still(
    StateLook {
        border: Token::Hairline,
        ink: Token::Muted,
        layers: CHECK_WELL,
    },
    StateLook {
        border: Token::Clear,
        ink: Token::Muted,
        layers: INTERLOCK,
    },
    &GROOVE_LAYOUT,
);

/// The fill's look when its control is disabled: muted, so on still shows
/// apart from off.
const FILL_OFF: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Muted,
    layers: &[Layer::Face(Fill::Flat(Token::MutedDim))],
};

/// A working control's fill: `face` inside an edge line of `edge`. In every
/// scheme and palette one of the two stands 3 to 1 from the groove, which
/// `tests/contrast.rs` of the trough theme computes. The keys' smoked faces
/// do not: a bar over its limit looked empty.
const fn lit(edge: Token, face: &'static [Layer]) -> Recipe {
    still(
        StateLook {
            border: edge,
            ink: Token::Muted,
            layers: face,
        },
        FILL_OFF,
        &FILL_LAYOUT,
    )
}

/// A face from `from` to `to`, lit as the checkbox's box is.
const fn shaded(from: Token, to: Token) -> Layer {
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from,
        to,
    })
}

/// A fill takes the box its control gives it (the catalog's room).
static FILL_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

/// The filled share of a groove (`Part::FILL`), plain: a quiet grey.
pub(crate) static RUBBER_FILL: Recipe = still(
    StateLook {
        border: Token::Clear,
        ink: Token::Muted,
        layers: &[Layer::Face(Fill::Flat(Token::Muted))],
    },
    FILL_OFF,
    &FILL_LAYOUT,
);
/// The fill of a switch that is on, and of a progress bar: the checkbox's
/// face when it is on. Its edge is the accent's low end, as a light scheme's
/// accent is too close to the groove by itself.
pub(crate) static RUBBER_FILL_PRIMARY: Recipe = lit(
    Token::AccentLo,
    &[
        shaded(Token::AccentHi, Token::AccentLo),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight)),
    ],
);
/// The fill of what went well.
pub(crate) static RUBBER_FILL_POS: Recipe =
    lit(Token::Clear, &[shaded(Token::Success, Token::SuccessLo)]);
/// The fill over its limit.
pub(crate) static RUBBER_FILL_NEG: Recipe =
    lit(Token::Clear, &[shaded(Token::Danger, Token::DangerLo)]);
/// The fill near its limit. A light scheme's amber is too close to the
/// groove by itself, so its ink draws the edge.
pub(crate) static RUBBER_FILL_WARN: Recipe = lit(
    Token::WarningInk,
    &[Layer::Face(Fill::Flat(Token::Warning))],
);

/// The knob's look on a control that is off limits: its own face with no
/// shadow and a faint edge, flat on the groove. Not the groove's gradient, or
/// its side, which says on or off, could not be seen.
const KNOB_OFF: StateLook = StateLook {
    border: Token::MutedDim,
    ink: Token::Muted,
    layers: &[Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::KeyFaceHi,
        to: Token::KeyFaceLo,
    })],
};

/// A switch's or slider's knob (`Part::THUMB`): a small rubber dome that
/// stands off the groove, lit on hover and flatter when held. Its edge is a
/// line in the text's ink: its face is nearly the groove's in a dark scheme,
/// and too close to the accent in a light one. A switch's knob slides over
/// its `Select` time.
pub(crate) static RUBBER_THUMB: Recipe = Recipe {
    radius: ROUND,
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Text,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(1.0, 1.5, 2.0, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(0.5, 1.0, 0.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::TextStrong,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(1.0, 1.5, 2.0, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(0.5, 1.0, 0.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::TextStrong,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceLo,
                    to: Token::KeyFaceHi,
                }),
                Layer::Inner(Shade::new(0.5, 1.0, 0.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Text,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(1.0, 1.5, 2.0, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(0.5, 1.0, 0.5, Token::KeyLift)),
            ],
        },
        KNOB_OFF,
        KNOB_OFF,
        KNOB_OFF,
    ],
    layout: &CHECK_LAYOUT,
    press: Press::NONE,
    motion: {
        let mut motion = [Transition::INSTANT; MOTIONS];
        motion[Motion::Select as usize] = Transition {
            ms: 110,
            curve: Curve::EaseOut,
            sweep: Sweep::Flip,
        };
        motion
    },
};

/// A radio button's circle, not chosen (`Part::RADIO`, `Finish::Neutral`):
/// the checkbox's box, round.
pub(crate) static RUBBER_RADIO: Recipe = Recipe {
    radius: Corners::all(9.0),
    ..RUBBER_CHECK
};

/// The chosen row's circle (`Part::RADIO`, `Finish::Primary`): the
/// checkbox's box when on, round, its dot in the accent's ink.
pub(crate) static RUBBER_RADIO_PRIMARY: Recipe = Recipe {
    radius: Corners::all(9.0),
    ..RUBBER_CHECK_PRIMARY
};
