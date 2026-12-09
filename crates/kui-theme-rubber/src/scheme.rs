//! Dark Titanium, Soft Rubber's chrome scheme, and the Persimmon accent palette.

use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{Palette, Scheme, Token};

/// Dark Titanium's chrome token table (design prototype lines 13-37 and
/// rubber / Smoked tokens at 1199-1259).
const fn dark_titanium_chrome() -> [Srgb; CHROME_TOKENS] {
    use Token as T;
    let mut c = [Srgb::UNSET; CHROME_TOKENS];
    c[T::Bg as usize] = Srgb::hex(0x14_16_1a);
    c[T::BgEdge as usize] = Srgb::hex(0x0f_11_15);
    c[T::Bay as usize] = Srgb::hex(0x0c_0e_11);
    c[T::Slate as usize] = Srgb::hex(0x11_13_18);
    c[T::Oled as usize] = Srgb::hex(0x09_0b_0e);
    c[T::OledBorder as usize] = Srgb::white(0.06);
    c[T::Hairline as usize] = Srgb::white(0.07);
    c[T::Seam as usize] = Srgb::hex(0x07_08_0b);
    c[T::BezelBg as usize] = Srgb::hex(0x0b_0d_10);
    c[T::BezelRim as usize] = Srgb::white(0.07);
    c[T::RaiseHi as usize] = Srgb::hex(0x1f_22_2a);
    c[T::RaiseLo as usize] = Srgb::hex(0x15_17_1c);
    c[T::RaiseHoverHi as usize] = Srgb::hex(0x26_2a_34);
    c[T::RaiseHoverLo as usize] = Srgb::hex(0x18_1b_21);
    c[T::RaiseRim as usize] = Srgb::white(0.085);
    c[T::RaiseRimHover as usize] = Srgb::white(0.16);
    c[T::ShadowDrop as usize] = Srgb::black(0.64);
    c[T::ShadowLift as usize] = Srgb::white(0.045);
    c[T::PressHi as usize] = Srgb::hex(0x0d_0f_13);
    c[T::PressLo as usize] = Srgb::hex(0x15_18_1e);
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
    // Soft Rubber key shading and seams.
    let bg = c[T::Bg as usize];
    c[T::KeyFaceHi as usize] = c[T::RaiseHi as usize].mix(0.82, bg);
    c[T::KeyFaceLo as usize] = c[T::RaiseLo as usize].mix(0.90, bg);
    let lift = Srgb::white(0.08);
    c[T::KeyLift as usize] = lift;
    c[T::KeyShade as usize] = Srgb::black(0.16);
    c[T::KeyShadeGroup as usize] = Srgb::black(0.15);
    c[T::KeyShadeStrip as usize] = Srgb::black(0.14);
    c[T::KeySeam as usize] = c[T::Seam as usize].fade(0.36);
    c[T::KeyLiftSeam as usize] = lift.fade(0.75);
    c[T::KeyLiftStrip as usize] = lift.fade(0.70);
    c[T::TintShade as usize] = Srgb::black(0.18);
    // Smoked emerald (Positive) and crimson (Negative): rest / hover / press
    // mixes over the raise, hover and press faces.
    let (raise_hi, raise_lo) = (c[T::RaiseHi as usize], c[T::RaiseLo as usize]);
    let (hover_hi, hover_lo) = (c[T::RaiseHoverHi as usize], c[T::RaiseHoverLo as usize]);
    let (press_hi, press_lo) = (c[T::PressHi as usize], c[T::PressLo as usize]);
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
    // Smoked amber (Warning): warning hue over raise, hover and press faces at emerald's percentages (MT-D6 §6).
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

/// Assemble a complete 17-token accent block row with Soft Rubber's
/// `brightness(1.06)` hover, `brightness(0.94)` press, and dome rim/light/inset
/// tokens.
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

/// Dark Titanium, the dark chrome scheme with Soft Rubber and Smoked tokens.
pub const DARK_TITANIUM: Scheme = Scheme::new("Dark Titanium", true, dark_titanium_chrome());

/// Persimmon, carrying both dark and light accent rows selected by
/// [`Scheme::is_dark`].
pub const PERSIMMON: Palette = Palette::new(
    "Persimmon",
    accent_row(
        Srgb::hex(0xff_55_1a),
        Srgb::hex(0xff_71_3d),
        Srgb::hex(0xd9_3e_08),
        Srgb::rgba(255, 85, 26, 0.16),
        Srgb::rgba(255, 85, 26, 0.44),
        Srgb::rgba(255, 85, 26, 0.82),
        Srgb::hex(0x12_08_04),
    ),
    accent_row(
        Srgb::hex(0xff_4d_00),
        Srgb::hex(0xff_69_26),
        Srgb::hex(0xd4_3e_00),
        Srgb::rgba(255, 77, 0, 0.13),
        Srgb::rgba(255, 77, 0, 0.34),
        Srgb::rgba(255, 77, 0, 0.82),
        Srgb::hex(0xff_ff_ff),
    ),
);
