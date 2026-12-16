//! The form controls' parts: the checkbox's box.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, EdgeInsets, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, Size,
    StateLook, Transition,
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
