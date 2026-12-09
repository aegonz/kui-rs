//! Table rows, row marks and the table header.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, StateLook,
    Transition,
};

use crate::widgets::{COMPACT_INSET, MARK_LAYOUT, plain_part};

// Table parts (MT-D3 §3.11)
pub(crate) const ROW_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bg))],
};

pub(crate) static TROUGH_ROW: Recipe = Recipe {
    radius: Corners::all(6.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        ROW_IDLE,
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[Layer::Face(Fill::Flat(Token::RowHover))],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Flat(Token::PressLo)),
                Layer::Inner(COMPACT_INSET),
            ],
        },
        StateLook {
            border: Token::AccentRing,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Flat(Token::AccentSoft)),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::Accent)),
            ],
        },
        ROW_IDLE,
        ROW_IDLE,
        ROW_IDLE,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

pub(crate) static TROUGH_MARK_TINT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Hairline))],
    &MARK_LAYOUT,
);
pub(crate) static TROUGH_MARK_PIVOT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[Layer::Face(Fill::Flat(Token::Accent))],
    &MARK_LAYOUT,
);
pub(crate) static TROUGH_MARK_STALE: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[Layer::Face(Fill::Flat(Token::Warning))],
    &MARK_LAYOUT,
);

pub(crate) static TROUGH_TABLE_HEAD: Recipe = Recipe::flat(
    &[Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::HeadShadow,
        to: Token::Clear,
    })],
    Token::Text,
);
