//! The pop-ups' surfaces: the popover's card, a menu's highlight and a
//! tooltip's card.

use kui_widgets::Token;
use kui_widgets::feel::{
    CornerRadii, EdgeInsets, Fill, GradientAngle, Layer, Layout, Recipe, Shade, Size, StateLook,
};

/// A popover's padding: 12 points on every side.
static POPOVER_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

/// The card of a popover, a menu, a sheet and an alert (`Part::POPOVER`):
/// the machined floating panel's look (radius 12, `FloatRim` border, deep
/// and tight drops, the vertical `FloatHi` to `FloatLo` face and its top
/// catch-line), in a row of its own so that the pop-ups can change it alone.
pub(crate) static TROUGH_POPOVER: Recipe = Recipe::uniform(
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
    &POPOVER_LAYOUT,
);

/// A menu's highlighted row (`Part::MENU_ITEM`): the rows' `RowHover` wash,
/// radius 4.0, under the label's normal `Text` ink. Every state looks the
/// same: a menu draws only the highlight with it.
pub(crate) static TROUGH_MENU_ITEM: Recipe = Recipe::uniform(
    CornerRadii::all(4.0),
    0.0,
    StateLook {
        border: Token::Clear,
        ink: Token::Text,
        layers: &[Layer::Face(Fill::Flat(Token::RowHover))],
    },
    &Layout::NONE,
);

/// A tooltip's padding: 8 points across, 4 down.
static TOOLTIP_LAYOUT: Layout = Layout {
    insets: EdgeInsets::symmetric(8.0, 4.0),
    min: Size::ZERO,
};

/// A tooltip's card (`Part::TOOLTIP`): a small float card (radius 4.0,
/// `FloatRim` border, the flat `FloatHi` face) with the tight drop alone. A
/// tooltip is small and short-lived, and the deep drop of the popover's card
/// would shade a box several times its size.
pub(crate) static TROUGH_TOOLTIP: Recipe = Recipe::uniform(
    CornerRadii::all(4.0),
    1.0,
    StateLook {
        border: Token::FloatRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 2.0, 4.0, Token::FloatShadowTight)),
            Layer::Face(Fill::Flat(Token::FloatHi)),
        ],
    },
    &TOOLTIP_LAYOUT,
);
