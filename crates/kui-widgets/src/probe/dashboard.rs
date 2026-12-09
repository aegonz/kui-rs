//! The probe's action pad, the one dashboard part with a recipe of its own (the
//! half row and center cell reuse the row's, the action bay the bay's).

use crate::feel::{Corners, Fill, Layer, MOTIONS, Press, Recipe, Shade, StateLook, Transition};
use crate::probe::kernel::KEY_LAYOUT;
use crate::theme::Token;

pub(crate) static PROBE_ACTION_PAD: Recipe = {
    let normal = StateLook {
        border: Token::Clear,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Flat(Token::RaiseHi)),
            Layer::Inner(Shade::new(2.0, 3.0, 3.0, Token::ShadowInsetDark)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    let refused = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: &[
            Layer::Face(Fill::Flat(Token::PressHi)),
            Layer::Inner(Shade::new(2.0, 3.0, 3.0, Token::ShadowInsetDark)),
            Layer::Seam {
                token: Token::KeySeam,
            },
            Layer::Ring {
                grow: 0.0,
                width: 2.0,
                token: Token::Danger,
            },
        ],
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 0.0,
        seam_w: 1.0,
        states: [normal, normal, normal, normal, normal, normal, refused],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
};
