//! CNC Trough feel, Ceramic Field daylight scheme, and dual-row dark/light
//! accent palettes for KUI (ADR-055, WT2, `w-design.md` 2026-11-25 theme-crate
//! split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access and zero normal dependency on `kui-theme-rubber`. Each
//! exported part ([`CERAMIC_FIELD`], [`MACHINED_DARK`], [`PERSIMMON`],
//! [`GLACIER`], [`PLUM`], [`CLOUD`], [`CYAN`], and [`TROUGH`]) can be mixed
//! freely with any other theme crate's schemes, palettes, or feels, or
//! installed together via [`THEME_LIGHT`] or [`THEME_DARK`].

#![forbid(unsafe_code)]

use kui_widgets::feel::{
    CornerRadii, Corners, Curve, EdgeInsets, FINISHES, Fill, GradientAngle, Layer, Layout, MOTIONS,
    Press, Recipe, STATES, ScrollMetrics, Shade, Size, StateLook, Sweep, Transition,
};
use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{Feel, Palette, Scheme, Theme, Token};

/// Ceramic Field's light chrome token table (design prototype lines 38-61 and
/// light Smoked tokens at 1234-1259).
///
/// Every entry obeys its [`Token::is_opaque`] opacity class so records marked
/// opaque stay valid across dark/light scheme switches (in particular, the
/// prototype's `rgba(255,255,255,1.0)` hover rim is held at `0.99` inside
/// [`Token::RaiseRimHover`]'s translucent class).
const fn ceramic_field_chrome() -> [Srgb; CHROME_TOKENS] {
    use Token as T;
    let mut c = [Srgb::UNSET; CHROME_TOKENS];
    let bg = Srgb::hex(0xea_e7_e0);
    c[T::Bg as usize] = bg;
    c[T::BgEdge as usize] = Srgb::hex(0xe2_de_d6);
    c[T::Bay as usize] = Srgb::hex(0xf7_f6_f2);
    c[T::Slate as usize] = Srgb::hex(0xef_ec_e5);
    c[T::Oled as usize] = Srgb::hex(0x12_14_17);
    c[T::OledBorder as usize] = Srgb::white(0.08);
    c[T::Hairline as usize] = Srgb::rgba(21, 23, 28, 0.10);
    let seam = Srgb::hex(0xc5_c0_b4);
    c[T::Seam as usize] = seam;
    c[T::BezelBg as usize] = Srgb::hex(0xd5_d0_c6);
    c[T::BezelRim as usize] = Srgb::white(0.80);
    let raise_hi = Srgb::hex(0xf5_f3_ee);
    let raise_lo = Srgb::hex(0xe1_de_d6);
    let hover_hi = Srgb::hex(0xfa_f8_f4);
    let hover_lo = Srgb::hex(0xe7_e4_dc);
    c[T::RaiseHi as usize] = raise_hi;
    c[T::RaiseLo as usize] = raise_lo;
    c[T::RaiseHoverHi as usize] = hover_hi;
    c[T::RaiseHoverLo as usize] = hover_lo;
    c[T::RaiseRim as usize] = Srgb::white(0.92);
    // Prototype uses 1.0; clamped to 0.99 to preserve Token::RaiseRimHover's
    // translucent opacity class across dark/light scheme switches.
    c[T::RaiseRimHover as usize] = Srgb::white(0.99);
    c[T::ShadowDrop as usize] = Srgb::rgba(156, 151, 140, 0.66);
    let shadow_lift = Srgb::white(0.88);
    c[T::ShadowLift as usize] = shadow_lift;
    let press_hi = Srgb::hex(0xdb_d7_ce);
    let press_lo = Srgb::hex(0xec_e9_e2);
    c[T::PressHi as usize] = press_hi;
    c[T::PressLo as usize] = press_lo;
    c[T::PressRim as usize] = Srgb::white(0.75);
    c[T::ShadowInsetDark as usize] = Srgb::rgba(145, 140, 129, 0.72);
    c[T::ShadowInsetLight as usize] = Srgb::white(0.90);
    c[T::FloatHi as usize] = Srgb::hex(0xf4_f2_ec);
    c[T::FloatLo as usize] = Srgb::hex(0xe7_e4_dc);
    c[T::FloatRim as usize] = Srgb::white(0.94);
    c[T::FloatShadowDeep as usize] = Srgb::rgba(72, 68, 60, 0.28);
    c[T::FloatShadowTight as usize] = Srgb::rgba(72, 68, 60, 0.16);
    c[T::Backdrop as usize] = Srgb::rgba(20, 22, 26, 0.44);
    c[T::TextStrong as usize] = Srgb::hex(0x14_16_1c);
    c[T::Text as usize] = Srgb::hex(0x2c_31_3b);
    c[T::Muted as usize] = Srgb::hex(0x62_69_75);
    c[T::MutedDim as usize] = Srgb::hex(0x8f_95_a0);
    let success = Srgb::hex(0x0b_8a_55);
    let danger = Srgb::hex(0xd9_38_29);
    c[T::SuccessHi as usize] = Srgb::hex(0x14_a3_67);
    c[T::Success as usize] = success;
    c[T::SuccessLo as usize] = Srgb::hex(0x07_69_40);
    c[T::SuccessInk as usize] = Srgb::hex(0xff_ff_ff);
    c[T::SuccessGlow as usize] = success.fade(0.32);
    c[T::SuccessSoft as usize] = success.fade(0.10);
    let warning = Srgb::rgba(0xb5, 0x7e, 0x16, 1.0);
    c[T::Warning as usize] = warning;
    c[T::WarningGlow as usize] = warning.fade(0.30);
    c[T::WarningSoft as usize] = warning.fade(0.11);
    c[T::DangerHi as usize] = Srgb::hex(0xeb_50_42);
    c[T::Danger as usize] = danger;
    c[T::DangerLo as usize] = Srgb::hex(0xa9_26_1b);
    c[T::DangerGlow as usize] = danger.fade(0.30);
    c[T::DangerSoft as usize] = danger.fade(0.10);
    c[T::ScrollTrack as usize] = Srgb::hex(0xdb_d7_ce);
    c[T::ScrollThumb as usize] = Srgb::hex(0xc0_bb_b0);
    c[T::ScrollThumbHover as usize] = Srgb::hex(0xae_aa_9e);
    c[T::ChartGrid as usize] = Srgb::rgba(21, 23, 28, 0.075);
    c[T::ChartText as usize] = Srgb::hex(0x5d_64_70);
    c[T::ChartMean as usize] = Srgb::hex(0x02_84_c7);
    c[T::RowBg as usize] = Srgb::hex(0xf7_f6_f2);
    c[T::RowAlt as usize] = Srgb::hex(0xf0_ed_e6);
    c[T::RowTint as usize] = Srgb::hex(0xea_e6_dc);
    c[T::RowHover as usize] = Srgb::hex(0xe5_e1_d6);
    c[T::StickyBg as usize] = bg;
    c[T::PinShadow as usize] = Srgb::rgba(84, 78, 68, 0.22);
    c[T::HeadShadow as usize] = Srgb::rgba(84, 78, 68, 0.24);
    // Elevated key shading solved on Ceramic Field so Rubber + Ceramic Field
    // mixes cleanly without dark-ground artefacts (prototype line 1258).
    c[T::KeyFaceHi as usize] = raise_hi.mix(0.82, bg);
    c[T::KeyFaceLo as usize] = raise_lo.mix(0.90, bg);
    c[T::KeyLift as usize] = shadow_lift;
    c[T::KeyShade as usize] = Srgb::rgba(145, 140, 129, 0.16);
    c[T::KeyShadeGroup as usize] = Srgb::rgba(145, 140, 129, 0.15);
    c[T::KeyShadeStrip as usize] = Srgb::rgba(145, 140, 129, 0.14);
    c[T::KeySeam as usize] = seam.fade(0.36);
    c[T::KeyLiftSeam as usize] = shadow_lift.fade(0.75);
    c[T::KeyLiftStrip as usize] = shadow_lift.fade(0.70);
    c[T::TintShade as usize] = Srgb::rgba(145, 140, 129, 0.18);
    // Light Smoked emerald (Positive) and crimson (Negative) (prototype lines 1235-1257).
    c[T::PositiveHi as usize] = success.mix(0.13, raise_hi);
    c[T::PositiveLo as usize] = success.mix(0.05, raise_lo);
    c[T::PositiveHoverHi as usize] = success.mix(0.19, hover_hi);
    c[T::PositiveHoverLo as usize] = success.mix(0.08, hover_lo);
    c[T::PositivePressHi as usize] = success.mix(0.12, press_hi);
    c[T::PositivePressLo as usize] = success.mix(0.05, press_lo);
    c[T::PositiveInk as usize] = Srgb::hex(0x06_5f_3a);
    c[T::PositiveInkHover as usize] = Srgb::hex(0x04_47_2b);
    c[T::PositiveSheen as usize] = Srgb::white(0.85);
    c[T::NegativeHi as usize] = danger.mix(0.10, raise_hi);
    c[T::NegativeLo as usize] = danger.mix(0.04, raise_lo);
    c[T::NegativeHoverHi as usize] = danger.mix(0.15, hover_hi);
    c[T::NegativeHoverLo as usize] = danger.mix(0.06, hover_lo);
    c[T::NegativePressHi as usize] = danger.mix(0.09, press_hi);
    c[T::NegativePressLo as usize] = danger.mix(0.04, press_lo);
    c[T::NegativeInk as usize] = Srgb::hex(0x99_1b_1b);
    c[T::NegativeInkHover as usize] = Srgb::hex(0x7f_1d_1d);
    c[T::NegativeSheen as usize] = Srgb::white(0.85);
    // Light Smoked amber (Warning): warning hue over raise/hover/press at emerald's percentages (MT-D6 §6).
    c[T::WarningHi as usize] = warning.mix(0.13, raise_hi);
    c[T::WarningLo as usize] = warning.mix(0.05, raise_lo);
    c[T::WarningHoverHi as usize] = warning.mix(0.19, hover_hi);
    c[T::WarningHoverLo as usize] = warning.mix(0.08, hover_lo);
    c[T::WarningPressHi as usize] = warning.mix(0.12, press_hi);
    c[T::WarningPressLo as usize] = warning.mix(0.05, press_lo);
    c[T::WarningInk as usize] = Srgb::hex(0x78_4c_0a);
    c[T::WarningInkHover as usize] = Srgb::hex(0x5c_38_06);
    c[T::WarningSheen as usize] = Srgb::white(0.85);
    c
}

/// Standalone dark machined chrome token table (design prototype lines 13-37
/// and dark Smoked tokens at 1202-1233) so [`THEME_DARK`] needs no normal
/// dependency on `kui-theme-rubber`.
const fn machined_dark_chrome() -> [Srgb; CHROME_TOKENS] {
    use Token as T;
    let mut c = [Srgb::UNSET; CHROME_TOKENS];
    let bg = Srgb::hex(0x14_16_1a);
    c[T::Bg as usize] = bg;
    c[T::BgEdge as usize] = Srgb::hex(0x0f_11_15);
    c[T::Bay as usize] = Srgb::hex(0x0c_0e_11);
    c[T::Slate as usize] = Srgb::hex(0x11_13_18);
    c[T::Oled as usize] = Srgb::hex(0x09_0b_0e);
    c[T::OledBorder as usize] = Srgb::white(0.06);
    c[T::Hairline as usize] = Srgb::white(0.07);
    let seam = Srgb::hex(0x07_08_0b);
    c[T::Seam as usize] = seam;
    c[T::BezelBg as usize] = Srgb::hex(0x0b_0d_10);
    c[T::BezelRim as usize] = Srgb::white(0.07);
    let raise_hi = Srgb::hex(0x1f_22_2a);
    let raise_lo = Srgb::hex(0x15_17_1c);
    let hover_hi = Srgb::hex(0x26_2a_34);
    let hover_lo = Srgb::hex(0x18_1b_21);
    c[T::RaiseHi as usize] = raise_hi;
    c[T::RaiseLo as usize] = raise_lo;
    c[T::RaiseHoverHi as usize] = hover_hi;
    c[T::RaiseHoverLo as usize] = hover_lo;
    c[T::RaiseRim as usize] = Srgb::white(0.085);
    c[T::RaiseRimHover as usize] = Srgb::white(0.16);
    c[T::ShadowDrop as usize] = Srgb::black(0.64);
    c[T::ShadowLift as usize] = Srgb::white(0.045);
    let press_hi = Srgb::hex(0x0d_0f_13);
    let press_lo = Srgb::hex(0x15_18_1e);
    c[T::PressHi as usize] = press_hi;
    c[T::PressLo as usize] = press_lo;
    c[T::PressRim as usize] = Srgb::white(0.055);
    c[T::ShadowInsetDark as usize] = Srgb::black(0.82);
    c[T::ShadowInsetLight as usize] = Srgb::white(0.045);
    c[T::FloatHi as usize] = Srgb::hex(0x1c_1f_26);
    c[T::FloatLo as usize] = Srgb::hex(0x13_15_1a);
    c[T::FloatRim as usize] = Srgb::white(0.11);
    c[T::FloatShadowDeep as usize] = Srgb::black(0.82);
    c[T::FloatShadowTight as usize] = Srgb::black(0.55);
    c[T::Backdrop as usize] = Srgb::rgba(6, 7, 10, 0.72);
    c[T::TextStrong as usize] = Srgb::hex(0xf2_f4_f8);
    c[T::Text as usize] = Srgb::hex(0xd4_d9_e2);
    c[T::Muted as usize] = Srgb::hex(0x8b_94_a4);
    c[T::MutedDim as usize] = Srgb::hex(0x58_60_6e);
    let success = Srgb::hex(0x22_c5_5e);
    let danger = Srgb::hex(0xff_4d_5a);
    c[T::SuccessHi as usize] = Srgb::hex(0x3b_e0_7c);
    c[T::Success as usize] = success;
    c[T::SuccessLo as usize] = Srgb::hex(0x15_80_3d);
    c[T::SuccessInk as usize] = Srgb::hex(0x04_18_0b);
    c[T::SuccessGlow as usize] = success.fade(0.42);
    c[T::SuccessSoft as usize] = success.fade(0.12);
    let warning = Srgb::hex(0xe1_b4_54);
    c[T::Warning as usize] = warning;
    c[T::WarningGlow as usize] = warning.fade(0.36);
    c[T::WarningSoft as usize] = warning.fade(0.12);
    c[T::DangerHi as usize] = Srgb::hex(0xff_6b_76);
    c[T::Danger as usize] = danger;
    c[T::DangerLo as usize] = Srgb::hex(0xc8_1e_3a);
    c[T::DangerGlow as usize] = danger.fade(0.38);
    c[T::DangerSoft as usize] = danger.fade(0.12);
    c[T::ScrollTrack as usize] = Srgb::hex(0x0a_0c_0f);
    c[T::ScrollThumb as usize] = Srgb::hex(0x27_2c_36);
    c[T::ScrollThumbHover as usize] = Srgb::hex(0x36_3e_4d);
    c[T::ChartGrid as usize] = Srgb::white(0.05);
    c[T::ChartText as usize] = Srgb::hex(0x8b_94_a4);
    c[T::ChartMean as usize] = Srgb::hex(0x38_bd_f8);
    c[T::RowBg as usize] = Srgb::hex(0x0c_0e_11);
    c[T::RowAlt as usize] = Srgb::hex(0x10_13_18);
    c[T::RowTint as usize] = Srgb::hex(0x12_16_1e);
    c[T::RowHover as usize] = Srgb::hex(0x19_1d_26);
    c[T::StickyBg as usize] = Srgb::hex(0x11_14_19);
    c[T::PinShadow as usize] = Srgb::black(0.68);
    c[T::HeadShadow as usize] = Srgb::black(0.72);
    let lift = Srgb::white(0.08);
    c[T::KeyFaceHi as usize] = raise_hi.mix(0.82, bg);
    c[T::KeyFaceLo as usize] = raise_lo.mix(0.90, bg);
    c[T::KeyLift as usize] = lift;
    c[T::KeyShade as usize] = Srgb::black(0.16);
    c[T::KeyShadeGroup as usize] = Srgb::black(0.15);
    c[T::KeyShadeStrip as usize] = Srgb::black(0.14);
    c[T::KeySeam as usize] = seam.fade(0.36);
    c[T::KeyLiftSeam as usize] = lift.fade(0.75);
    c[T::KeyLiftStrip as usize] = lift.fade(0.70);
    c[T::TintShade as usize] = Srgb::black(0.18);
    c[T::PositiveHi as usize] = success.mix(0.15, raise_hi);
    c[T::PositiveLo as usize] = success.mix(0.05, raise_lo);
    c[T::PositiveHoverHi as usize] = success.mix(0.24, hover_hi);
    c[T::PositiveHoverLo as usize] = success.mix(0.09, hover_lo);
    c[T::PositivePressHi as usize] = success.mix(0.12, press_hi);
    c[T::PositivePressLo as usize] = success.mix(0.05, press_lo);
    c[T::PositiveInk as usize] = Srgb::hex(0x86_ef_ac);
    c[T::PositiveInkHover as usize] = Srgb::hex(0xdc_fc_e7);
    c[T::PositiveSheen as usize] = Srgb::rgba(74, 222, 128, 0.16);
    c[T::NegativeHi as usize] = danger.mix(0.13, raise_hi);
    c[T::NegativeLo as usize] = danger.mix(0.04, raise_lo);
    c[T::NegativeHoverHi as usize] = danger.mix(0.21, hover_hi);
    c[T::NegativeHoverLo as usize] = danger.mix(0.08, hover_lo);
    c[T::NegativePressHi as usize] = danger.mix(0.10, press_hi);
    c[T::NegativePressLo as usize] = danger.mix(0.04, press_lo);
    c[T::NegativeInk as usize] = Srgb::hex(0xfd_a4_af);
    c[T::NegativeInkHover as usize] = Srgb::hex(0xff_e4_e6);
    c[T::NegativeSheen as usize] = Srgb::rgba(255, 107, 118, 0.16);
    // Dark Smoked amber (Warning), matching DARK_TITANIUM (MT-D6 §6).
    c[T::WarningHi as usize] = warning.mix(0.15, raise_hi);
    c[T::WarningLo as usize] = warning.mix(0.05, raise_lo);
    c[T::WarningHoverHi as usize] = warning.mix(0.24, hover_hi);
    c[T::WarningHoverLo as usize] = warning.mix(0.09, hover_lo);
    c[T::WarningPressHi as usize] = warning.mix(0.12, press_hi);
    c[T::WarningPressLo as usize] = warning.mix(0.05, press_lo);
    c[T::WarningInk as usize] = Srgb::hex(0xf5_d0_7a);
    c[T::WarningInkHover as usize] = Srgb::hex(0xfe_f3_c7);
    c[T::WarningSheen as usize] = Srgb::rgba(245, 208, 122, 0.16);
    c
}

/// Ceramic Field, the warm daylight chrome scheme (`is_dark() == false`) with
/// light-ground Smoked and Soft Rubber tokens solved against `#eae7e0`.
pub const CERAMIC_FIELD: Scheme = Scheme::new("Ceramic Field", false, ceramic_field_chrome());

/// Machined Dark, the dark titanium chrome scheme (`is_dark() == true`) paired
/// with [`TROUGH`] in [`THEME_DARK`] without depending on `kui-theme-rubber`.
pub const MACHINED_DARK: Scheme = Scheme::new("Machined Dark", true, machined_dark_chrome());

/// Assemble a full 17-token accent block row with CNC Trough's `brightness(1.06)`
/// hover, `brightness(0.94)` press, and Primary rim/light/inset tokens.
///
/// Apps creating custom brand palettes can pass dark and light rows built with
/// this helper to [`Palette::new`] so Primary hover and pressed faces derive
/// consistently from the brand hue.
pub const fn accent_row(
    accent: Srgb,
    hi: Srgb,
    lo: Srgb,
    soft: Srgb,
    glow: Srgb,
    ring: Srgb,
    ink: Srgb,
) -> [Srgb; ACCENT_TOKENS] {
    [
        accent,
        hi,
        lo,
        soft,
        glow,
        ring,
        ink,
        Srgb::UNSET,
        hi.brightness(1.06),
        lo.brightness(1.06),
        lo.brightness(0.94),
        accent.brightness(0.94),
        Srgb::white(0.28),
        Srgb::white(0.42),
        Srgb::black(0.32),
        Srgb::white(0.38),
        Srgb::black(0.44),
    ]
}

const fn faded_accent_row(
    accent: Srgb,
    hi: Srgb,
    lo: Srgb,
    soft_alpha: f32,
    glow: Srgb,
    ring_alpha: f32,
    ink: Srgb,
) -> [Srgb; ACCENT_TOKENS] {
    accent_row(
        accent,
        hi,
        lo,
        accent.fade(soft_alpha),
        glow,
        accent.fade(ring_alpha),
        ink,
    )
}

/// Persimmon (dual dark/light rows; identical to `kui_theme_rubber::PERSIMMON`
/// without depending on `kui-theme-rubber`).
pub const PERSIMMON: Palette = Palette::new(
    "Persimmon",
    faded_accent_row(
        Srgb::hex(0xff_55_1a),
        Srgb::hex(0xff_71_3d),
        Srgb::hex(0xd9_3e_08),
        0.16,
        Srgb::rgba(255, 85, 26, 0.44),
        0.82,
        Srgb::hex(0x12_08_04),
    ),
    faded_accent_row(
        Srgb::hex(0xff_4d_00),
        Srgb::hex(0xff_69_26),
        Srgb::hex(0xd4_3e_00),
        0.13,
        Srgb::rgba(255, 77, 0, 0.34),
        0.82,
        Srgb::hex(0xff_ff_ff),
    ),
);

/// Glacier (alpine blue on dark schemes, deep cobalt with white ink on light
/// schemes; prototype lines 73-81).
pub const GLACIER: Palette = Palette::new(
    "Glacier",
    faded_accent_row(
        Srgb::hex(0x68_b5_ff),
        Srgb::hex(0x8e_c8_ff),
        Srgb::hex(0x3d_8d_e0),
        0.16,
        Srgb::rgba(104, 181, 255, 0.42),
        0.82,
        Srgb::hex(0x07_13_21),
    ),
    faded_accent_row(
        Srgb::hex(0x22_66_b8),
        Srgb::hex(0x34_7c_d4),
        Srgb::hex(0x17_4c_8f),
        0.13,
        Srgb::rgba(34, 102, 184, 0.30),
        0.82,
        Srgb::hex(0xff_ff_ff),
    ),
);

/// Plum (violet on dark schemes, deep violet with white ink on light schemes;
/// prototype lines 82-90).
pub const PLUM: Palette = Palette::new(
    "Plum",
    faded_accent_row(
        Srgb::hex(0xb2_8c_ff),
        Srgb::hex(0xc8_ab_ff),
        Srgb::hex(0x8b_5c_f6),
        0.16,
        Srgb::rgba(178, 140, 255, 0.42),
        0.82,
        Srgb::hex(0x12_09_21),
    ),
    faded_accent_row(
        Srgb::hex(0x6d_4c_d1),
        Srgb::hex(0x83_63_e5),
        Srgb::hex(0x55_35_b5),
        0.13,
        Srgb::rgba(109, 76, 209, 0.30),
        0.82,
        Srgb::hex(0xff_ff_ff),
    ),
);

/// Cloud (monochrome ceramic on dark schemes, monochrome graphite with ceramic
/// ink on light schemes; prototype lines 91-99).
///
/// The dark row overrides seven Primary tokens relative to [`accent_row`]
/// (`PrimaryHovHi`, `PrimaryHovLo`, `PrimaryRim`, `PrimaryRimHover`,
/// `PrimaryRimPress`, `PrimaryLight`, and `PrimaryInset` — contrast overrides
/// beyond the HTML prototype) so hovering and pressing a white ceramic Primary
/// key shift visibly instead of clamping at `#ffffff`.
pub const CLOUD: Palette = Palette::new(
    "Cloud",
    [
        Srgb::hex(0xec_ea_e4),
        Srgb::hex(0xff_ff_ff),
        Srgb::hex(0xcb_c7_be),
        Srgb::hex(0xec_ea_e4).fade(0.14),
        Srgb::white(0.28),
        Srgb::hex(0xec_ea_e4).fade(0.72),
        Srgb::hex(0x11_12_15),
        Srgb::UNSET,
        Srgb::hex(0xf0_ee_e8),
        Srgb::hex(0xd6_d2_c8),
        Srgb::hex(0xcb_c7_be).brightness(0.94),
        Srgb::hex(0xec_ea_e4).brightness(0.94),
        Srgb::black(0.18),
        Srgb::black(0.36),
        Srgb::black(0.42),
        Srgb::white(0.50),
        Srgb::black(0.32),
    ],
    faded_accent_row(
        Srgb::hex(0x22_25_2b),
        Srgb::hex(0x34_39_42),
        Srgb::hex(0x11_13_17),
        0.11,
        Srgb::rgba(34, 37, 43, 0.22),
        0.72,
        Srgb::hex(0xf7_f6_f2),
    ),
);

/// Cyan (electric sky cyan on dark schemes, deep teal-cyan with white ink on
/// light schemes; prototype lines 100-108).
pub const CYAN: Palette = Palette::new(
    "Cyan",
    faded_accent_row(
        Srgb::hex(0x38_bd_f8),
        Srgb::hex(0x67_d2_ff),
        Srgb::hex(0x02_84_c7),
        0.16,
        Srgb::rgba(56, 189, 248, 0.42),
        0.82,
        Srgb::hex(0x04_16_21),
    ),
    faded_accent_row(
        Srgb::hex(0x05_78_ad),
        Srgb::hex(0x0e_90_cc),
        Srgb::hex(0x03_5c_86),
        0.13,
        Srgb::rgba(5, 120, 173, 0.30),
        0.82,
        Srgb::hex(0xff_ff_ff),
    ),
);

/// A standalone CNC key's room: 12 pt across and 6 pt down, at least 30 pt
/// square (shared by all four finishes of [`Part::Key`](kui_widgets::Part::Key)).
static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

/// CNC Trough's crisp vertical key travel (`transform: translateY(0.5px)`).
const TROUGH_PRESS: Press = Press {
    scale: 1.0,
    dy: 0.5,
};

/// CNC Trough's control motions: 0 ms press-in (prototype audit fix A),
/// 110 ms eased release and ink settle.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// Recessed solid disabled/blocked interlock (prototype lines 1791-1798).
const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// CNC neutral key depressed into its bezel (prototype lines 1583-1586,
/// audit fix B lines 1834-1855: crisp vertical inset shadow, zero glow halo).
const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
];

/// CNC Trough neutral key: radius 10, crisp 1 pt machined border (`Hairline`
/// at rest, `RaiseRimHover` on hover, `AccentRing` when latched), centered
/// vertical drop shadow and 1 pt sigma-0 top specular chamfer.
static TROUGH_KEY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        // Idle (prototype lines 1565-1572).
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
            ],
        },
        // Hover (prototype lines 1573-1577).
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            ],
        },
        // Pressed: depth only, ink stays TextStrong, hairline border (audit fix B).
        StateLook {
            border: Token::Hairline,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        // Selected / latched: accent ink + AccentRing border (audit fix B).
        StateLook {
            border: Token::AccentRing,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        // Disabled.
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        // Blocked.
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        // Refused (non-refusable part copies Blocked).
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const PRIMARY_GLOW: Shade = Shade::new(0.0, 6.0, 8.0, Token::AccentGlow).spread(-3.0);
const PRIMARY_DROP: Shade = Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop);
const PRIMARY_CHAMFER: Shade = Shade::new(0.0, 1.0, 0.0, Token::PrimaryLight);

const PRIMARY_PRESSED: &[Layer] = &[
    Layer::Outer(Shade::new(0.0, 0.0, 5.0, Token::AccentGlow)),
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::PrimaryInset)),
];

/// CNC Trough Primary accent key: radius 10, vertical 180-degree accent
/// gradient, 1 pt machined rim, and sigma-0 top specular chamfer.
static TROUGH_PRIMARY: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(PRIMARY_GLOW),
                Layer::Outer(PRIMARY_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::AccentHi,
                    to: Token::AccentLo,
                }),
                Layer::Inner(PRIMARY_CHAMFER),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(PRIMARY_GLOW),
                Layer::Outer(PRIMARY_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PrimaryHovHi,
                    to: Token::PrimaryHovLo,
                }),
                Layer::Inner(PRIMARY_CHAMFER),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: PRIMARY_PRESSED,
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: PRIMARY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const TINTED_DROP: Shade = Shade::new(0.0, 2.0, 2.5, Token::ShadowDrop);

const POSITIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::PositivePressHi,
        to: Token::PositivePressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
];

/// CNC Trough Positive (Smoked Emerald) key (prototype lines 1614-1621 and
/// 1684-1716; bordered in CNC Trough, unlike Soft Rubber).
static TROUGH_POSITIVE: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInk,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PositiveHi,
                    to: Token::PositiveLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInkHover,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PositiveHoverHi,
                    to: Token::PositiveHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::PositiveInkHover,
            layers: POSITIVE_PRESSED,
        },
        StateLook {
            border: Token::PositiveSheen,
            ink: Token::PositiveInkHover,
            layers: POSITIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

const NEGATIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::NegativePressHi,
        to: Token::NegativePressLo,
    }),
    Layer::Inner(Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
];

/// CNC Trough Negative (Smoked Crimson) key (prototype lines 1614-1621 and
/// 1718-1756; bordered in CNC Trough).
static TROUGH_NEGATIVE: Recipe = Recipe {
    radius: Corners::all(10.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInk,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::NegativeHi,
                    to: Token::NegativeLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInkHover,
            layers: &[
                Layer::Outer(TINTED_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::NegativeHoverHi,
                    to: Token::NegativeHoverLo,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Hairline,
            ink: Token::NegativeInkHover,
            layers: NEGATIVE_PRESSED,
        },
        StateLook {
            border: Token::NegativeSheen,
            ink: Token::NegativeInkHover,
            layers: NEGATIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: TROUGH_PRESS,
    motion: KEY_MOTION,
};

/// CNC Trough focus ring settle fade (90 ms ease-out on keyboard focus-in).
const TROUGH_RING_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition {
        ms: 90,
        curve: Curve::EaseOut,
        sweep: Sweep::Fade(0b001),
    },
];

static TROUGH_FOCUS_RING: Recipe = Recipe {
    motion: TROUGH_RING_MOTION,
    ..Recipe::ring(&[Layer::Ring {
        grow: 4.0,
        width: 2.0,
        token: Token::Accent,
    }])
};

static TROUGH_FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 2.0,
    width: 2.0,
    token: Token::Accent,
}]);

static BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(8.0),
    min: Size::ZERO,
};

static RAISED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

static FLOAT_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

static TROUGH_DECK: Recipe = Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bg))], Token::Text);

/// Recessed milled bezel bay (prototype lines 1634-1637 and 1760-1764):
/// radius 11, crisp `BezelRim` 1 pt border, recessed dark inset shadow and
/// sigma-0 bottom catch-line.
static TROUGH_BAY: Recipe = Recipe::uniform(
    CornerRadii::all(11.0),
    1.0,
    StateLook {
        border: Token::BezelRim,
        ink: Token::Text,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        ],
    },
    &BAY_LAYOUT,
);

/// Machined raised chassis slab: radius 10, `Hairline` border, vertical
/// 180-degree gradient and crisp sigma-0 top specular chamfer.
static TROUGH_RAISED: Recipe = Recipe::uniform(
    CornerRadii::all(10.0),
    1.0,
    StateLook {
        border: Token::Hairline,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 3.0, 3.5, Token::ShadowDrop)),
            Layer::Outer(Shade::new(0.0, -1.0, 1.0, Token::ShadowLift)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    &RAISED_LAYOUT,
);

/// Machined floating panel: radius 12, `FloatRim` border, vertical gradient
/// and sigma-0 top specular catch-line.
static TROUGH_FLOAT: Recipe = Recipe::uniform(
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
    &FLOAT_LAYOUT,
);

// ---------------------------------------------------------------------------
// CNC Trough plain material recipes for the 19 MT-11b parts (MT-D6 §2, §4–§6,
// MT-D3 §3.11). Every new recipe has instant motion and `EffectSet::NONE`.
// ---------------------------------------------------------------------------

static MARK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(3.0, 2.0),
};
static COMPACT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 8.0,
        bottom: 4.0,
        left: 8.0,
    },
    min: Size::new(24.0, 24.0),
};
static STRIP_SEG_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 4.0,
        right: 10.0,
        bottom: 4.0,
        left: 10.0,
    },
    min: Size::new(32.0, 26.0),
};
static HINT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 2.0,
        right: 6.0,
        bottom: 2.0,
        left: 6.0,
    },
    min: Size::new(18.0, 18.0),
};
static CUSHION_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(2.0),
    min: Size::ZERO,
};
static LED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

const COMPACT_DROP: Shade = Shade::new(0.0, 1.5, 2.0, Token::ShadowDrop);
const COMPACT_INSET: Shade = Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark);
const PAD_INSET: Shade = Shade::new(0.0, 3.0, 4.0, Token::ShadowInsetDark);

const fn plain_part(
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
struct SegPalette {
    hi: Token,
    lo: Token,
    hov_hi: Token,
    hov_lo: Token,
    press_hi: Token,
    press_lo: Token,
    sheen: Token,
    sel_border: Token,
    ink: Token,
    ink_hover: Token,
    ink_selected: Token,
}

const SEG_PAL_NEUTRAL: SegPalette = SegPalette {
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
const SEG_PAL_POSITIVE: SegPalette = SegPalette {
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
const SEG_PAL_NEGATIVE: SegPalette = SegPalette {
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
const SEG_PAL_WARNING: SegPalette = SegPalette {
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

struct SegLayers {
    idle: [Layer; 3],
    hover: [Layer; 3],
    pressed: [Layer; 3],
    selected: [Layer; 4],
}

const fn seg_layers(p: SegPalette) -> SegLayers {
    SegLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            Layer::Seam { token: Token::Seam },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(COMPACT_INSET),
            Layer::Seam { token: Token::Seam },
        ],
        selected: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(COMPACT_INSET),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, p.sel_border)),
            Layer::Seam { token: Token::Seam },
        ],
    }
}

const SEG_DISABLED_LAYERS: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(COMPACT_INSET),
    Layer::Seam { token: Token::Seam },
];

const fn seg_recipe(
    radius: f32,
    p: SegPalette,
    layers: &'static SegLayers,
    layout: &'static Layout,
) -> Recipe {
    let disabled = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: SEG_DISABLED_LAYERS,
    };
    Recipe {
        radius: Corners::all(radius),
        border_w: 1.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Hairline,
                ink: p.ink,
                layers: &layers.idle,
            },
            StateLook {
                border: Token::RaiseRimHover,
                ink: p.ink_hover,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Hairline,
                ink: p.ink_hover,
                layers: &layers.pressed,
            },
            StateLook {
                border: p.sel_border,
                ink: p.ink_selected,
                layers: &layers.selected,
            },
            disabled,
            disabled,
            disabled,
        ],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

struct PadLayers {
    idle: [Layer; 4],
    hover: [Layer; 4],
    pressed: [Layer; 3],
    selected: [Layer; 4],
}

const fn pad_layers(p: SegPalette) -> PadLayers {
    PadLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
            Layer::Inner(Shade::new(1.0, 0.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
            Layer::Inner(Shade::new(1.0, 0.0, 0.0, p.sheen)),
            Layer::Seam { token: Token::Seam },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(PAD_INSET),
            Layer::Seam { token: Token::Seam },
        ],
        selected: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: p.press_hi,
                to: p.press_lo,
            }),
            Layer::Inner(PAD_INSET),
            Layer::Inner(Shade::new(0.0, -1.0, 0.0, p.sel_border)),
            Layer::Seam { token: Token::Seam },
        ],
    }
}

const PAD_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(Shade::new(2.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    Layer::Seam { token: Token::Seam },
];

const PAD_REFUSED: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::BezelBg)),
    Layer::Inner(Shade::new(2.0, 3.0, 4.0, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    Layer::Seam { token: Token::Seam },
    Layer::Ring {
        grow: 0.0,
        width: 2.0,
        token: Token::Danger,
    },
];

const fn pad_recipe(p: SegPalette, layers: &'static PadLayers) -> Recipe {
    let blocked = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: PAD_INTERLOCK,
    };
    let refused = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: PAD_REFUSED,
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 1.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Hairline,
                ink: p.ink,
                layers: &layers.idle,
            },
            StateLook {
                border: Token::RaiseRimHover,
                ink: p.ink_hover,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Hairline,
                ink: p.ink_hover,
                layers: &layers.pressed,
            },
            StateLook {
                border: p.sel_border,
                ink: p.ink_selected,
                layers: &layers.selected,
            },
            blocked,
            blocked,
            refused,
        ],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

const fn readout_recipe(ink: Token, idle: &'static [Layer], refused: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::BezelRim,
        ink,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(9.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

// Table parts (MT-D3 §3.11)
const ROW_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bg))],
};

static TROUGH_ROW: Recipe = Recipe {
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

static TROUGH_HALF_ROW: Recipe = Recipe {
    radius: Corners::all(4.0),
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
                Layer::Face(Fill::Flat(Token::PressHi)),
                Layer::Inner(COMPACT_INSET),
            ],
        },
        StateLook {
            border: Token::AccentRing,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Flat(Token::AccentSoft)),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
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

const CENTER_IDLE: StateLook = StateLook {
    border: Token::Hairline,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bay))],
};

static TROUGH_CENTER_CELL: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
        StateLook {
            border: Token::AccentRing,
            ink: Token::Accent,
            layers: &[
                Layer::Face(Fill::Flat(Token::AccentSoft)),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Accent)),
            ],
        },
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

static TROUGH_MARK_TINT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Hairline))],
    &MARK_LAYOUT,
);
static TROUGH_MARK_PIVOT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[Layer::Face(Fill::Flat(Token::Accent))],
    &MARK_LAYOUT,
);
static TROUGH_MARK_STALE: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[Layer::Face(Fill::Flat(Token::Warning))],
    &MARK_LAYOUT,
);

static TROUGH_TABLE_HEAD: Recipe = Recipe::flat(
    &[Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(180.0),
        from: Token::HeadShadow,
        to: Token::Clear,
    })],
    Token::Text,
);

const COMPACT_KEY_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: INTERLOCK,
};

const COMPACT_KEY_STATES: [StateLook; STATES] = [
    StateLook {
        border: Token::Hairline,
        ink: Token::TextStrong,
        layers: &[
            Layer::Outer(COMPACT_DROP),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    StateLook {
        border: Token::RaiseRimHover,
        ink: Token::TextStrong,
        layers: &[
            Layer::Outer(COMPACT_DROP),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::RaiseHoverHi,
                to: Token::RaiseHoverLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRimHover)),
        ],
    },
    StateLook {
        border: Token::Hairline,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PressHi,
                to: Token::PressLo,
            }),
            Layer::Inner(COMPACT_INSET),
        ],
    },
    StateLook {
        border: Token::AccentRing,
        ink: Token::Accent,
        layers: &[
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(180.0),
                from: Token::PressHi,
                to: Token::PressLo,
            }),
            Layer::Inner(COMPACT_INSET),
        ],
    },
    COMPACT_KEY_DISABLED,
    COMPACT_KEY_DISABLED,
    COMPACT_KEY_DISABLED,
];

static TROUGH_MICRO_KEY: Recipe = Recipe {
    radius: Corners::all(7.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: COMPACT_KEY_STATES,
    layout: &COMPACT_LAYOUT,
    press: TROUGH_PRESS,
    motion: [Transition::INSTANT; MOTIONS],
};

static TROUGH_STRIP_KEY: Recipe = Recipe {
    radius: Corners::all(8.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: COMPACT_KEY_STATES,
    layout: &COMPACT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

// Cushion bays (in-row group, standalone group, strip, action bay)
static TROUGH_SEG_GROUP_IN_ROW: Recipe = plain_part(
    9.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(0.0, 1.5, 2.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &Layout::NONE,
);
static TROUGH_SEG_GROUP: Recipe = plain_part(
    10.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 1.5, 2.5, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(1.5, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);
static TROUGH_STRIP: Recipe = plain_part(
    10.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 1.5, 2.5, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(1.5, 2.0, 3.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);
static TROUGH_ACTION_BAY: Recipe = plain_part(
    12.0,
    1.0,
    Token::BezelRim,
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 2.0, 3.0, Token::ShadowDrop)),
        Layer::Face(Fill::Flat(Token::BezelBg)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &CUSHION_LAYOUT,
);

static TROUGH_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);

const HINT_IDLE: StateLook = StateLook {
    border: Token::Hairline,
    ink: Token::Muted,
    layers: &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
    ],
};

static TROUGH_HINT: Recipe = Recipe {
    radius: Corners::all(5.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        COMPACT_KEY_DISABLED,
        COMPACT_KEY_DISABLED,
        COMPACT_KEY_DISABLED,
    ],
    layout: &HINT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

// Positioned segments & action pads
static SEG_LAYERS_N: SegLayers = seg_layers(SEG_PAL_NEUTRAL);
static SEG_LAYERS_P: SegLayers = seg_layers(SEG_PAL_POSITIVE);
static SEG_LAYERS_X: SegLayers = seg_layers(SEG_PAL_NEGATIVE);
static SEG_LAYERS_W: SegLayers = seg_layers(SEG_PAL_WARNING);

static TROUGH_GROUP_SEG: Recipe = seg_recipe(8.0, SEG_PAL_NEUTRAL, &SEG_LAYERS_N, &COMPACT_LAYOUT);
static TROUGH_GROUP_SEG_POS: Recipe =
    seg_recipe(8.0, SEG_PAL_POSITIVE, &SEG_LAYERS_P, &COMPACT_LAYOUT);
static TROUGH_GROUP_SEG_NEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEGATIVE, &SEG_LAYERS_X, &COMPACT_LAYOUT);
static TROUGH_GROUP_SEG_WARN: Recipe =
    seg_recipe(8.0, SEG_PAL_WARNING, &SEG_LAYERS_W, &COMPACT_LAYOUT);

static TROUGH_STRIP_SEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEUTRAL, &SEG_LAYERS_N, &STRIP_SEG_LAYOUT);
static TROUGH_STRIP_SEG_POS: Recipe =
    seg_recipe(8.0, SEG_PAL_POSITIVE, &SEG_LAYERS_P, &STRIP_SEG_LAYOUT);
static TROUGH_STRIP_SEG_NEG: Recipe =
    seg_recipe(8.0, SEG_PAL_NEGATIVE, &SEG_LAYERS_X, &STRIP_SEG_LAYOUT);
static TROUGH_STRIP_SEG_WARN: Recipe =
    seg_recipe(8.0, SEG_PAL_WARNING, &SEG_LAYERS_W, &STRIP_SEG_LAYOUT);

static PAD_LAYERS_N: PadLayers = pad_layers(SEG_PAL_NEUTRAL);
static PAD_LAYERS_P: PadLayers = pad_layers(SEG_PAL_POSITIVE);
static PAD_LAYERS_X: PadLayers = pad_layers(SEG_PAL_NEGATIVE);
static PAD_LAYERS_W: PadLayers = pad_layers(SEG_PAL_WARNING);

static TROUGH_ACTION_PAD: Recipe = pad_recipe(SEG_PAL_NEUTRAL, &PAD_LAYERS_N);
static TROUGH_ACTION_PAD_POS: Recipe = pad_recipe(SEG_PAL_POSITIVE, &PAD_LAYERS_P);
static TROUGH_ACTION_PAD_NEG: Recipe = pad_recipe(SEG_PAL_NEGATIVE, &PAD_LAYERS_X);
static TROUGH_ACTION_PAD_WARN: Recipe = pad_recipe(SEG_PAL_WARNING, &PAD_LAYERS_W);

// Status chips (all five finishes toned; each toned ink differs from Neutral's TextStrong)
static TROUGH_CHIP: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::TextStrong,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
    &HINT_LAYOUT,
);
static TROUGH_CHIP_PRIMARY: Recipe = plain_part(
    7.0,
    1.0,
    Token::PrimaryRim,
    Token::AccentInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::AccentHi,
            to: Token::AccentLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PrimaryRim)),
    ],
    &HINT_LAYOUT,
);
static TROUGH_CHIP_POS: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::PositiveHi,
            to: Token::PositiveLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::PositiveSheen)),
    ],
    &HINT_LAYOUT,
);
static TROUGH_CHIP_NEG: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::NegativeHi,
            to: Token::NegativeLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::NegativeSheen)),
    ],
    &HINT_LAYOUT,
);
static TROUGH_CHIP_WARN: Recipe = plain_part(
    7.0,
    1.0,
    Token::Hairline,
    Token::WarningInk,
    &[
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(180.0),
            from: Token::WarningHi,
            to: Token::WarningLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::WarningSheen)),
    ],
    &HINT_LAYOUT,
);

// Status LEDs (all five finishes toned; pip + glow)
static TROUGH_LED: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Muted,
    &[
        Layer::Face(Fill::Flat(Token::Muted)),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
    &LED_LAYOUT,
);
static TROUGH_LED_PRIMARY: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::AccentGlow)),
        Layer::Face(Fill::Flat(Token::Accent)),
    ],
    &LED_LAYOUT,
);
static TROUGH_LED_POS: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Success,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::SuccessGlow)),
        Layer::Face(Fill::Flat(Token::Success)),
    ],
    &LED_LAYOUT,
);
static TROUGH_LED_NEG: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Danger,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::DangerGlow)),
        Layer::Face(Fill::Flat(Token::Danger)),
    ],
    &LED_LAYOUT,
);
static TROUGH_LED_WARN: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::WarningGlow)),
        Layer::Face(Fill::Flat(Token::Warning)),
    ],
    &LED_LAYOUT,
);

// Outcome readout wells (refusable; Positive/Negative tone the 3 pt side edge)
static TROUGH_READOUT: Recipe = readout_recipe(
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static TROUGH_READOUT_POS: Recipe = readout_recipe(
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static TROUGH_READOUT_NEG: Recipe = readout_recipe(
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 3.0, 3.5, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::ShadowLift)),
        Layer::Inner(Shade::new(3.0, 0.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);

/// CNC Trough's machined slim scrollbar metrics: 5 pt groove/thumb inset 2 pt
/// from the port edge with a 28 pt minimum thumb length.
pub const TROUGH_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 5.0,
    inset: 2.0,
    min_thumb: 28.0,
};

/// CNC Trough, the machined titanium / ceramic material feel.
///
/// Uses bordered Positive/Negative finishes, crisp 10 pt corners, centered
/// vertical drops, flush field rings, and 1 pt sigma-0 specular catch-lines.
pub static TROUGH: Feel = Feel::new(
    "CNC Trough",
    [
        [
            &TROUGH_KEY,
            &TROUGH_PRIMARY,
            &TROUGH_POSITIVE,
            &TROUGH_NEGATIVE,
            &TROUGH_KEY,
        ],
        [&TROUGH_FOCUS_RING; FINISHES],
        [&TROUGH_FIELD_RING; FINISHES],
        [&TROUGH_DECK; FINISHES],
        [&TROUGH_BAY; FINISHES],
        [&TROUGH_RAISED; FINISHES],
        [&TROUGH_FLOAT; FINISHES],
        [&TROUGH_ROW; FINISHES],
        [&TROUGH_HALF_ROW; FINISHES],
        [&TROUGH_CENTER_CELL; FINISHES],
        [
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_PIVOT,
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_TINT,
            &TROUGH_MARK_STALE,
        ],
        [&TROUGH_TABLE_HEAD; FINISHES],
        [&TROUGH_MICRO_KEY; FINISHES],
        [&TROUGH_SEG_GROUP_IN_ROW; FINISHES],
        [&TROUGH_SEG_GROUP; FINISHES],
        [
            &TROUGH_GROUP_SEG,
            &TROUGH_GROUP_SEG,
            &TROUGH_GROUP_SEG_POS,
            &TROUGH_GROUP_SEG_NEG,
            &TROUGH_GROUP_SEG_WARN,
        ],
        [&TROUGH_SEGMENT_RING; FINISHES],
        [&TROUGH_HINT; FINISHES],
        [&TROUGH_STRIP; FINISHES],
        [
            &TROUGH_STRIP_SEG,
            &TROUGH_STRIP_SEG,
            &TROUGH_STRIP_SEG_POS,
            &TROUGH_STRIP_SEG_NEG,
            &TROUGH_STRIP_SEG_WARN,
        ],
        [&TROUGH_STRIP_KEY; FINISHES],
        [&TROUGH_ACTION_BAY; FINISHES],
        [
            &TROUGH_ACTION_PAD,
            &TROUGH_ACTION_PAD,
            &TROUGH_ACTION_PAD_POS,
            &TROUGH_ACTION_PAD_NEG,
            &TROUGH_ACTION_PAD_WARN,
        ],
        [
            &TROUGH_CHIP,
            &TROUGH_CHIP_PRIMARY,
            &TROUGH_CHIP_POS,
            &TROUGH_CHIP_NEG,
            &TROUGH_CHIP_WARN,
        ],
        [
            &TROUGH_LED,
            &TROUGH_LED_PRIMARY,
            &TROUGH_LED_POS,
            &TROUGH_LED_NEG,
            &TROUGH_LED_WARN,
        ],
        [
            &TROUGH_READOUT,
            &TROUGH_READOUT,
            &TROUGH_READOUT_POS,
            &TROUGH_READOUT_NEG,
            &TROUGH_READOUT,
        ],
    ],
    TROUGH_SCROLL_METRICS,
);

/// Compile-time budget check: CNC Trough stays within `kui-widgets`'s part caps.
const _: () = assert!(TROUGH.fits(), "TROUGH stays within its parts' caps");

/// Compile-time idle proof: CNC Trough declares no ambient effects (§5 #2, §7.3 #4).
const _: () = assert!(TROUGH.idles(), "TROUGH idles at rest");

/// Daylight CNC Trough bundle: [`CERAMIC_FIELD`] light chrome, [`PERSIMMON`]
/// accent (automatically selecting its light row), and [`TROUGH`] feel.
pub const THEME_LIGHT: Theme = Theme::new(CERAMIC_FIELD, PERSIMMON, &TROUGH);

/// Dark CNC Trough bundle: [`MACHINED_DARK`] dark chrome, [`GLACIER`] accent
/// (automatically selecting its dark row), and [`TROUGH`] feel.
pub const THEME_DARK: Theme = Theme::new(MACHINED_DARK, GLACIER, &TROUGH);
