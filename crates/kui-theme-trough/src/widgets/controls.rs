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

/// The off box: a machined pocket, lit from above, with a crisp inner
/// shadow along its top edge.
const CHECK_POCKET: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(0.0, 1.5, 2.0, Token::ShadowInsetDark)),
];

/// The on box: the accent's face with its 1 point top chamfer.
const CHECK_FILLED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::AccentHi,
        to: Token::AccentLo,
    }),
    Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight)),
];

/// A box drawn `selected` (on or mixed): the accent face, its rim the
/// accent's ring, its glyph in the accent's ink.
const CHECK_ON: StateLook = StateLook {
    border: Token::AccentRing,
    ink: Token::AccentInk,
    layers: CHECK_FILLED,
};

/// The disabled box, on or off: the interlock, its glyph muted.
const CHECK_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Muted,
    layers: INTERLOCK,
};

/// The checkbox's box, off (`Part::CHECK`, `Finish::Neutral`): a pocket of
/// radius 4 with a hairline rim, lit on hover; selected, the accent's face.
pub(crate) static TROUGH_CHECK: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: CHECK_POCKET,
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: CHECK_POCKET,
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: INTERLOCK,
        },
        CHECK_ON,
        CHECK_DISABLED,
        CHECK_DISABLED,
        CHECK_DISABLED,
    ],
    layout: &CHECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// The checkbox's box, on or mixed (`Part::CHECK`, `Finish::Primary`): the
/// accent's face, drawn `selected` whatever the pointer does (an on box
/// shows no hover or press); disabled, the interlock, its glyph muted.
pub(crate) static TROUGH_CHECK_PRIMARY: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        CHECK_ON,
        CHECK_ON,
        CHECK_ON,
        CHECK_ON,
        CHECK_DISABLED,
        CHECK_DISABLED,
        CHECK_DISABLED,
    ],
    layout: &CHECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};
