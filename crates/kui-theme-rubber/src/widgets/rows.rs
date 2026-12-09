//! Table rows, row marks and the table header.

use kui_widgets::Token;
use kui_widgets::feel::{
    Corners, Fill, GradientAngle, Layer, Layout, MOTIONS, Press, Recipe, Shade, StateLook,
    Transition,
};

use crate::widgets::{MARK_LAYOUT, plain_part};

// Table parts (MT-D3 §3.11; prototype :1968, :1991-2037, :2171-2185)

const ROW_WELL_LAYERS: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(160.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.0, 2.0, 2.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::KeyLift)),
];

pub(crate) const ROW_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
};
pub(crate) const ROW_DIM: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
};

/// Generic table row well (`Part::ROW`, prototype `:2171-2185`, soft-rubber §5):
/// radius 8, hover `RowHover`, pressed/selected 160° sunken well.
pub(crate) static RUBBER_ROW: Recipe = Recipe {
    radius: Corners::all(8.0),
    border_w: 0.0,
    seam_w: 0.0,
    states: [
        ROW_IDLE,
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[Layer::Face(Fill::Flat(Token::RowHover))],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: ROW_WELL_LAYERS,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: ROW_WELL_LAYERS,
        },
        ROW_DIM,
        ROW_DIM,
        ROW_DIM,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Table row marks (`Part::ROW_MARK`, MT-D6 §6, §8, Q3, Q4): Neutral = tint
/// mark (`Hairline` deviation for 26% `Muted`), Primary = pivot edge
/// (`Accent`), Warning = stale edge (`Warning`), sharing `MARK_LAYOUT`'s 2 pt
/// width.
pub(crate) static RUBBER_MARK_TINT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Hairline))],
    &MARK_LAYOUT,
);
pub(crate) static RUBBER_MARK_PIVOT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[Layer::Face(Fill::Flat(Token::Accent))],
    &MARK_LAYOUT,
);
pub(crate) static RUBBER_MARK_STALE: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[Layer::Face(Fill::Flat(Token::Warning))],
    &MARK_LAYOUT,
);

/// Scrolled sticky table-header drop shadow (`Part::TABLE_HEAD`, prototype
/// `:1968`, soft-rubber §5): `(0, 8, σ7, spread -6, HeadShadow)`.
pub(crate) static RUBBER_TABLE_HEAD: Recipe = Recipe::flat(
    &[Layer::Outer(
        Shade::new(0.0, 8.0, 7.0, Token::HeadShadow).spread(-6.0),
    )],
    Token::Text,
);
