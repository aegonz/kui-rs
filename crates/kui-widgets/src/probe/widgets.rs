//! The probe's recipes for the other catalog-0 parts.

use crate::feel::{
    CornerRadii, Corners, EdgeInsets, Fill, Layer, Layout, MOTIONS, Press, Recipe, STATES, Shade,
    Size, StateLook, Transition,
};
use crate::probe::kernel::BAY_LAYOUT;
use crate::theme::Token;

static PROBE_MARK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(2.0, 2.0),
};

static PROBE_COMPACT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 8.0,
        bottom: 4.0,
        left: 8.0,
    },
    min: Size::new(24.0, 24.0),
};

static PROBE_LED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

pub(crate) static PROBE_ROW: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::RowHover))], Token::Text);
pub(crate) static PROBE_ROW_MARK: Recipe = Recipe::uniform(
    CornerRadii::ZERO,
    0.0,
    StateLook {
        border: Token::Clear,
        ink: Token::Text,
        layers: &[Layer::Face(Fill::Flat(Token::Hairline))],
    },
    &PROBE_MARK_LAYOUT,
);
pub(crate) static PROBE_TABLE_HEAD: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::HeadShadow))], Token::Text);
pub(crate) static PROBE_MICRO_KEY: Recipe = Recipe::uniform(
    CornerRadii::all(8.0),
    1.0,
    StateLook {
        border: Token::RaiseRim,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Flat(Token::RaiseHi)),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::ShadowLift)),
        ],
    },
    &PROBE_COMPACT_LAYOUT,
);
pub(crate) static PROBE_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);
pub(crate) static PROBE_HINT: Recipe = Recipe::uniform(
    CornerRadii::all(6.0),
    1.0,
    StateLook {
        border: Token::Hairline,
        ink: Token::Muted,
        layers: &[Layer::Face(Fill::Flat(Token::RaiseLo))],
    },
    &PROBE_COMPACT_LAYOUT,
);
pub(crate) static PROBE_SEGMENT: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 0.0,
    seam_w: 1.0,
    states: [StateLook {
        border: Token::Clear,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Flat(Token::RaiseHi)),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::ShadowLift)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    }; STATES],
    layout: &PROBE_COMPACT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) static PROBE_CHIP: Recipe = Recipe::uniform(
    CornerRadii::all(8.0),
    1.0,
    StateLook {
        border: Token::Hairline,
        ink: Token::Text,
        layers: &[Layer::Face(Fill::Flat(Token::RaiseHi))],
    },
    &PROBE_COMPACT_LAYOUT,
);
pub(crate) static PROBE_LED: Recipe = Recipe::uniform(
    CornerRadii::all(4.0),
    0.0,
    StateLook {
        border: Token::Clear,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::AccentGlow)),
            Layer::Face(Fill::Flat(Token::Accent)),
        ],
    },
    &PROBE_LED_LAYOUT,
);
pub(crate) static PROBE_READOUT: Recipe = {
    let normal = StateLook {
        border: Token::PressRim,
        ink: Token::Text,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
        ],
    };
    let refused = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
            Layer::Ring {
                grow: 0.0,
                width: 2.0,
                token: Token::Danger,
            },
        ],
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, refused],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
};
