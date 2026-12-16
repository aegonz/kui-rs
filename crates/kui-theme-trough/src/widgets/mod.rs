//! CNC Trough's recipes for `kui-widgets`' other catalog-0 parts, one file per
//! part group, and the layouts, shades, builder and segment palettes the groups
//! share.

use kui_widgets::Token;
use kui_widgets::feel::{CornerRadii, EdgeInsets, Layer, Layout, Recipe, Shade, Size, StateLook};

pub(crate) mod controls;
pub(crate) mod keys;
pub(crate) mod popups;
pub(crate) mod rows;
pub(crate) mod segments;
pub(crate) mod status;

// ---------------------------------------------------------------------------
// CNC Trough plain material recipes for the 19 MT-11b parts (MT-D6 §2, §4–§6,
// MT-D3 §3.11). Every new recipe has instant motion and `EffectSet::NONE`.
// The half row, center cell, action bay and action pads are in `panels.rs`.
// ---------------------------------------------------------------------------

pub(crate) static MARK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(3.0, 2.0),
};
pub(crate) static COMPACT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 8.0,
        bottom: 4.0,
        left: 8.0,
    },
    min: Size::new(24.0, 24.0),
};
pub(crate) static STRIP_SEG_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 10.0,
        bottom: 4.0,
        left: 10.0,
    },
    min: Size::new(32.0, 26.0),
};
pub(crate) static HINT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 2.0,
        right: 6.0,
        bottom: 2.0,
        left: 6.0,
    },
    min: Size::new(18.0, 18.0),
};
pub(crate) static CUSHION_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(2.0),
    min: Size::ZERO,
};
pub(crate) static LED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

pub(crate) const COMPACT_DROP: Shade = Shade::new(0.0, 1.5, 2.0, Token::ShadowDrop);
pub(crate) const COMPACT_INSET: Shade = Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark);
pub(crate) const PAD_INSET: Shade = Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark);

pub(crate) const fn plain_part(
    radius: f32,
    border_w: f32,
    border: Token,
    ink: Token,
    layers: &'static [Layer],
    layout: &'static Layout,
) -> Recipe {
    Recipe::uniform(
        CornerRadii::all(radius),
        border_w,
        StateLook {
            border,
            ink,
            layers,
        },
        layout,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct SegPalette {
    pub(crate) hi: Token,
    pub(crate) lo: Token,
    pub(crate) hov_hi: Token,
    pub(crate) hov_lo: Token,
    pub(crate) press_hi: Token,
    pub(crate) press_lo: Token,
    pub(crate) sheen: Token,
    pub(crate) sel_border: Token,
    pub(crate) ink: Token,
    pub(crate) ink_hover: Token,
    pub(crate) ink_selected: Token,
}

pub(crate) const SEG_PAL_NEUTRAL: SegPalette = SegPalette {
    hi: Token::RaiseHi,
    lo: Token::RaiseLo,
    hov_hi: Token::RaiseHoverHi,
    hov_lo: Token::RaiseHoverLo,
    press_hi: Token::PressHi,
    press_lo: Token::PressLo,
    sheen: Token::RaiseRim,
    sel_border: Token::AccentRing,
    ink: Token::TextStrong,
    ink_hover: Token::TextStrong,
    ink_selected: Token::Accent,
};
pub(crate) const SEG_PAL_POSITIVE: SegPalette = SegPalette {
    hi: Token::PositiveHi,
    lo: Token::PositiveLo,
    hov_hi: Token::PositiveHoverHi,
    hov_lo: Token::PositiveHoverLo,
    press_hi: Token::PositivePressHi,
    press_lo: Token::PositivePressLo,
    sheen: Token::PositiveSheen,
    sel_border: Token::PositiveSheen,
    ink: Token::PositiveInk,
    ink_hover: Token::PositiveInkHover,
    ink_selected: Token::PositiveInkHover,
};
pub(crate) const SEG_PAL_NEGATIVE: SegPalette = SegPalette {
    hi: Token::NegativeHi,
    lo: Token::NegativeLo,
    hov_hi: Token::NegativeHoverHi,
    hov_lo: Token::NegativeHoverLo,
    press_hi: Token::NegativePressHi,
    press_lo: Token::NegativePressLo,
    sheen: Token::NegativeSheen,
    sel_border: Token::NegativeSheen,
    ink: Token::NegativeInk,
    ink_hover: Token::NegativeInkHover,
    ink_selected: Token::NegativeInkHover,
};
pub(crate) const SEG_PAL_WARNING: SegPalette = SegPalette {
    hi: Token::WarningHi,
    lo: Token::WarningLo,
    hov_hi: Token::WarningHoverHi,
    hov_lo: Token::WarningHoverLo,
    press_hi: Token::WarningPressHi,
    press_lo: Token::WarningPressLo,
    sheen: Token::WarningSheen,
    sel_border: Token::WarningSheen,
    ink: Token::WarningInk,
    ink_hover: Token::WarningInkHover,
    ink_selected: Token::WarningInkHover,
};
