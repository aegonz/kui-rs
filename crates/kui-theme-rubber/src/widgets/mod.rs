//! Soft Rubber's recipes for `kui-widgets`' other catalog-0 parts, one file per
//! part group, and the layouts, builder and Smoked palettes the groups share.

use kui_widgets::Token;
use kui_widgets::feel::{CornerRadii, EdgeInsets, Layer, Layout, Recipe, Size, StateLook};

pub(crate) mod controls;
pub(crate) mod keys;
pub(crate) mod popups;
pub(crate) mod rows;
pub(crate) mod segments;
pub(crate) mod status;

// ---------------------------------------------------------------------------
// Soft Rubber × Smoked recipes for the 19 MT-11b parts (MT-11c, RD:1012).
// The half row, center cell, action bay and action pads are in `panels.rs`.
//
// Source of values: the design prototype
// (sha256 `f765fbe4735e00882c305cf4d208fbd9e19b06601d56b34515205285d246bd45`,
// 2026-11-23 01:29 EST) as translated in
// the Soft Rubber translation design (§2–§5) and
// constrained by `MT-D6` (§2, §4–§6, §8, Q1–Q5) and `MT-D3` (§3.11).
//
// Zero new tokens are added (MT-D6 Q3), every new recipe keeps instant motion
// (`[Transition::INSTANT; MOTIONS]`) and `EffectSet::NONE` until S-anim
// (MT-D6 §11 test 9). Recorded deviations for the owner's look (RA4):
// - `MICRO_KEY` hover keeps micro-scale shadows `(3, 4, σ4)` / `(-2, -2, σ2.5)`
//   rather than the CSS's doubled key-size hover shadows (soft-rubber §2 :60),
//   and uses the recessed interlock when disabled (soft-rubber §3 :114).
// - `GROUP_SEGMENT` / `STRIP_SEGMENT` neutral hover uses `RaiseHoverHi -> Clear`
//   instead of an unlisted 68% alpha-mix token (MT-D6 Q3).
// - `HALF_ROW` hover uses `RaiseHoverHi -> RowHover` instead of an unlisted
//   42% mix token (MT-D6 Q3).
// - `HINT` disabled uses the recessed interlock tokens rather than 48% opacity
//   (MT-D6 Q3, RD:588).
// - `ROW_MARK` Neutral tint uses `Token::Hairline` instead of an unlisted 26%
//   `Muted` token (MT-D6 §8, Q3); `Primary` is `Accent` (pivot, Q4) and
//   `Warning` is `Warning` (stale), sharing `MARK_LAYOUT`'s 2 pt width.
// - `READOUT` toned top edge uses `PositiveInk`/`NegativeInk` directly rather
//   than an unlisted 70% alpha token (MT-D6 §8, Q3).
// - `STRIP_KEY` hover/pressed/disabled, `CHIP`/`LED` five-finish rows,
//   `Warning` segment/pad columns, and `ACTION_PAD`/`READOUT` `Refused` (2 pt
//   flush `Danger` ring clearing MT-D6 §11 test 4b) fill the §8 addendum items
//   on existing tokens.
// ---------------------------------------------------------------------------

pub(crate) static MARK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(2.0, 2.0),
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
        right: 9.0,
        bottom: 4.0,
        left: 9.0,
    },
    min: Size::new(58.0, 26.0),
};
pub(crate) static STRIP_KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 0.0,
        right: 12.0,
        bottom: 0.0,
        left: 12.0,
    },
    min: Size::new(24.0, 26.0),
};
pub(crate) static HINT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 2.0,
        right: 4.0,
        bottom: 2.0,
        left: 4.0,
    },
    min: Size::new(16.0, 15.0),
};
pub(crate) static LED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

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
pub(crate) struct SmokedPalette {
    hi: Token,
    lo: Token,
    hov_hi: Token,
    hov_lo: Token,
    prs_hi: Token,
    prs_lo: Token,
    sheen: Token,
    pub(crate) ink: Token,
    ink_hover: Token,
    pub(crate) ink_selected: Token,
}

pub(crate) const PAD_PAL_NEUTRAL: SmokedPalette = SmokedPalette {
    hi: Token::KeyFaceHi,
    lo: Token::KeyFaceLo,
    hov_hi: Token::RaiseHoverHi,
    hov_lo: Token::RaiseLo,
    prs_hi: Token::PressHi,
    prs_lo: Token::PressLo,
    sheen: Token::KeyLift,
    ink: Token::TextStrong,
    ink_hover: Token::TextStrong,
    ink_selected: Token::Accent,
};
pub(crate) const SMOKED_POS: SmokedPalette = SmokedPalette {
    hi: Token::PositiveHi,
    lo: Token::PositiveLo,
    hov_hi: Token::PositiveHoverHi,
    hov_lo: Token::PositiveHoverLo,
    prs_hi: Token::PositivePressHi,
    prs_lo: Token::PositivePressLo,
    sheen: Token::PositiveSheen,
    ink: Token::PositiveInk,
    ink_hover: Token::PositiveInkHover,
    ink_selected: Token::PositiveInkHover,
};
pub(crate) const SMOKED_NEG: SmokedPalette = SmokedPalette {
    hi: Token::NegativeHi,
    lo: Token::NegativeLo,
    hov_hi: Token::NegativeHoverHi,
    hov_lo: Token::NegativeHoverLo,
    prs_hi: Token::NegativePressHi,
    prs_lo: Token::NegativePressLo,
    sheen: Token::NegativeSheen,
    ink: Token::NegativeInk,
    ink_hover: Token::NegativeInkHover,
    ink_selected: Token::NegativeInkHover,
};
pub(crate) const SMOKED_WARN: SmokedPalette = SmokedPalette {
    hi: Token::WarningHi,
    lo: Token::WarningLo,
    hov_hi: Token::WarningHoverHi,
    hov_lo: Token::WarningHoverLo,
    prs_hi: Token::WarningPressHi,
    prs_lo: Token::WarningPressLo,
    sheen: Token::WarningSheen,
    ink: Token::WarningInk,
    ink_hover: Token::WarningInkHover,
    ink_selected: Token::WarningInkHover,
};
