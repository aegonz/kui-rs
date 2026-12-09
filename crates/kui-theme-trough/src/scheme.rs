//! Ceramic Field and Machined Dark, CNC Trough's chrome schemes, and its five
//! accent palettes.

use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{Palette, Scheme, Token};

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
/// and dark Smoked tokens at 1202-1233) so [`THEME_DARK`](crate::THEME_DARK) needs no normal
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
/// with [`TROUGH`](crate::TROUGH) in [`THEME_DARK`](crate::THEME_DARK) without
/// depending on `kui-theme-rubber`.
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
