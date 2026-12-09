//! The probe's neutral chrome scheme and accent palette.

use crate::theme::{ACCENT_TOKENS, ALL, CHROME_TOKENS, Palette, Scheme, Srgb, Token};

/// Build a valid neutral chrome table matching every token's opacity class.
const fn neutral_chrome() -> [Srgb; CHROME_TOKENS] {
    let mut c = [Srgb::UNSET; CHROME_TOKENS];
    let mut i = 0;
    while i < CHROME_TOKENS {
        let token = ALL[i];
        c[i] = if token.is_opaque() {
            Srgb::hex(0x20_24_28)
        } else {
            Srgb::white(0.12)
        };
        i += 1;
    }
    c[Token::Bg as usize] = Srgb::hex(0x16_18_1c);
    c[Token::Bay as usize] = Srgb::hex(0x0e_10_14);
    c[Token::RaiseHi as usize] = Srgb::hex(0x22_26_2c);
    c[Token::RaiseLo as usize] = Srgb::hex(0x18_1b_20);
    c[Token::RaiseHoverHi as usize] = Srgb::hex(0x2a_2f_38);
    c[Token::RaiseHoverLo as usize] = Srgb::hex(0x1c_20_26);
    c[Token::PressHi as usize] = Srgb::hex(0x10_12_15);
    c[Token::PressLo as usize] = Srgb::hex(0x16_19_1f);
    c[Token::FloatHi as usize] = Srgb::hex(0x20_24_2b);
    c[Token::FloatLo as usize] = Srgb::hex(0x16_19_1e);
    c[Token::TextStrong as usize] = Srgb::hex(0xf0_f2_f6);
    c[Token::Text as usize] = Srgb::hex(0xd0_d4_dc);
    c[Token::Muted as usize] = Srgb::hex(0x88_90_9c);
    c[Token::MutedDim as usize] = Srgb::hex(0x58_60_6c);
    c[Token::ScrollTrack as usize] = Srgb::hex(0x0c_0e_12);
    c[Token::ScrollThumb as usize] = Srgb::hex(0x30_36_40);
    c[Token::ScrollThumbHover as usize] = Srgb::hex(0x40_48_54);
    c[Token::ShadowDrop as usize] = Srgb::black(0.50);
    c[Token::ShadowLift as usize] = Srgb::white(0.06);
    c[Token::ShadowInsetDark as usize] = Srgb::black(0.65);
    c[Token::ShadowInsetLight as usize] = Srgb::white(0.06);
    c[Token::FloatShadowDeep as usize] = Srgb::black(0.70);
    c[Token::FloatShadowTight as usize] = Srgb::black(0.45);
    c
}

/// Build an accent row from its base 7 tokens plus standard hover/press/rim values.
const fn probe_accent_row(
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

/// Neutral probe chrome scheme.
pub const SCHEME: Scheme = Scheme::new("Probe", true, neutral_chrome());

/// Neutral probe accent palette (distinct dark and light rows).
pub const PALETTE: Palette = Palette::new(
    "Probe",
    probe_accent_row(
        Srgb::hex(0x3b_82_f6),
        Srgb::hex(0x60_a5_fa),
        Srgb::hex(0x25_63_eb),
        Srgb::rgba(59, 130, 246, 0.16),
        Srgb::rgba(59, 130, 246, 0.44),
        Srgb::rgba(59, 130, 246, 0.80),
        Srgb::hex(0x08_10_1c),
    ),
    probe_accent_row(
        Srgb::hex(0x25_63_eb),
        Srgb::hex(0x3b_82_f6),
        Srgb::hex(0x1d_4e_d8),
        Srgb::rgba(37, 99, 235, 0.13),
        Srgb::rgba(37, 99, 235, 0.32),
        Srgb::rgba(37, 99, 235, 0.80),
        Srgb::hex(0xff_ff_ff),
    ),
);
