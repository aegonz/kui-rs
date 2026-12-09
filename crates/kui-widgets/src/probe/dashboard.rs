//! The probe's look of the dashboard catalog: the action pad is the one part
//! with a recipe of its own (the half row and center cell reuse the row's,
//! the action bay the bay's).

use crate::dashboard::CATALOG;
use crate::feel::{
    CatalogLook, Corners, Fill, Layer, MOTIONS, PartRow, Press, Recipe, Shade, StateLook,
    Transition,
};
use crate::probe::kernel::{KEY_LAYOUT, PROBE_BAY};
use crate::probe::widgets::PROBE_ROW;
use crate::theme::Token;

static PROBE_ACTION_PAD: Recipe = {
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

/// The probe's rows for the dashboard catalog, by local index.
static ROWS: [Option<PartRow>; 4] = [
    Some(PartRow::all(&PROBE_ROW)),
    Some(PartRow::all(&PROBE_ROW)),
    Some(PartRow::all(&PROBE_BAY)),
    Some(PartRow::all(&PROBE_ACTION_PAD)),
];

/// The probe's look of the dashboard catalog, which [`super::FEEL`] holds.
pub static DASHBOARD: CatalogLook = CatalogLook::new(&CATALOG, &ROWS);
