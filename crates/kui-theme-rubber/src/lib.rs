//! Soft Rubber feel, Dark Titanium scheme, and Persimmon palette for KUI
//! (ADR-055, `w-design.md` 2026-11-25 theme-crate split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access. Each part ([`DARK_TITANIUM`], [`PERSIMMON`], [`RUBBER`])
//! can be mixed freely with any other theme crate's schemes, palettes, or
//! feels, or installed together via [`THEME`].

#![forbid(unsafe_code)]

use kui_widgets::feel::{
    CornerRadii, Corners, Curve, EdgeInsets, FINISHES, Fill, GradientAngle, Layer, Layout, MOTIONS,
    Press, Recipe, ScrollMetrics, Shade, Size, StateLook, Sweep, Transition,
};
use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{Feel, Palette, Scheme, Theme, Token};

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

/// A standalone key's room: 12 pt across and 6 pt down, at least 30 pt square.
static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

/// Soft Rubber's spring-back curve.
const SPRING: Curve = Curve::Bezier([0.22, 1.0, 0.36, 1.0]);

/// The rubber key's motions.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: SPRING,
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

/// The Primary dome's motions.
const DOME_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: SPRING,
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

/// Soft Rubber's recessed interlock: every control's disabled and blocked look.
const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// The rubber key held down: depth only.
const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.5, -3.5, 4.0, Token::ShadowInsetLight)),
];

/// Soft Rubber's neutral key, radius 13, transparent 1 pt border.
static RUBBER_KEY: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: KEY_PRESSED,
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
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

const DOME_GLOW: Shade = Shade::new(0.0, 8.0, 10.0, Token::AccentGlow).spread(-4.0);
const DOME_DROP: Shade = Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop);
const DOME_LIGHT: Shade = Shade::new(0.0, 1.0, 0.5, Token::PrimaryLight);

const DOME_PRESSED: &[Layer] = &[
    Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::AccentGlow)),
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(160.0),
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::PrimaryInset)),
];

/// Solid Primary accent dome, radius 13 under Soft Rubber.
static RUBBER_DOME: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(160.0),
                    from: Token::AccentHi,
                    to: Token::AccentLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(160.0),
                    from: Token::PrimaryHovHi,
                    to: Token::PrimaryHovLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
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
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: DOME_MOTION,
};

const RUBBER_POSITIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PositivePressHi,
        to: Token::PositivePressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 4.0, Token::PositiveSheen)),
];

/// Soft Rubber × Smoked Emerald (`Finish::Positive`) key: radius 13, borderless
/// pillowed chassis with emerald tint, hover glow, and sheen.
static RUBBER_POSITIVE: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInk,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::PositiveHi,
                    to: Token::PositiveLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::PositiveSheen)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::TintShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
                Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::SuccessGlow).spread(-5.0)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::PositiveHoverHi,
                    to: Token::PositiveHoverLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::PositiveSheen)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: RUBBER_POSITIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::PositiveInkHover,
            layers: RUBBER_POSITIVE_PRESSED,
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
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

const RUBBER_NEGATIVE_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::NegativePressHi,
        to: Token::NegativePressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 4.0, Token::NegativeSheen)),
];

/// Soft Rubber × Smoked Crimson (`Finish::Negative`) key: radius 13, borderless
/// pillowed chassis with crimson tint, hover glow, and sheen.
static RUBBER_NEGATIVE: Recipe = Recipe {
    radius: Corners::all(13.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInk,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::NegativeHi,
                    to: Token::NegativeLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::NegativeSheen)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::TintShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::KeyLift)),
                Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::DangerGlow).spread(-5.0)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::NegativeHoverHi,
                    to: Token::NegativeHoverLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::NegativeSheen)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: RUBBER_NEGATIVE_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::NegativeInkHover,
            layers: RUBBER_NEGATIVE_PRESSED,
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
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

/// Focus ring settle fade (110 ms ease on keyboard focus-in).
const RING_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: Curve::Ease,
        sweep: Sweep::Fade(0b001),
    },
];

static FOCUS_RING: Recipe = Recipe {
    motion: RING_MOTION,
    ..Recipe::ring(&[Layer::Ring {
        grow: 4.0,
        width: 2.0,
        token: Token::Accent,
    }])
};

static FIELD_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 3.0,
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

static RUBBER_DECK: Recipe = Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bg))], Token::Text);

static RUBBER_BAY: Recipe = Recipe::uniform(
    CornerRadii::all(10.0),
    1.0,
    StateLook {
        border: Token::PressRim,
        ink: Token::Text,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
            Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::ShadowInsetLight)),
        ],
    },
    &BAY_LAYOUT,
);

static RUBBER_RAISED: Recipe = Recipe::uniform(
    CornerRadii::all(12.0),
    1.0,
    StateLook {
        border: Token::RaiseRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(5.0, 7.0, 8.0, Token::ShadowDrop)),
            Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: Token::RaiseHi,
                to: Token::RaiseLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
        ],
    },
    &RAISED_LAYOUT,
);

static RUBBER_FLOAT: Recipe = Recipe::uniform(
    CornerRadii::all(14.0),
    1.0,
    StateLook {
        border: Token::FloatRim,
        ink: Token::Text,
        layers: &[
            Layer::Outer(Shade::new(0.0, 24.0, 25.0, Token::FloatShadowDeep).spread(-10.0)),
            Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(155.0),
                from: Token::FloatHi,
                to: Token::FloatLo,
            }),
            Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::FloatRim)),
        ],
    },
    &FLOAT_LAYOUT,
);

// ---------------------------------------------------------------------------
// Soft Rubber × Smoked recipes for the 19 MT-11b parts (MT-11c, RD:1012).
//
// Source of values: the design prototype
// (sha256 `f765fbe4735e00882c305cf4d208fbd9e19b06601d56b34515205285d246bd45`,
// 2026-11-23 01:29 EST) as translated in
// `docs/v2/plan/designs/2026-11-23-soft-rubber-translation.md` (§2–§5) and
// constrained by `MT-D6` (§2, §4–§6, §8, Q1–Q5) and `MT-D3` (§3.11).
//
// Zero new tokens are added (MT-D6 Q3), every new recipe keeps instant motion
// (`[Transition::INSTANT; MOTIONS]`) and `EffectSet::NONE` until S-anim
// (MT-D6 §11 test 9). Recorded deviations for the owner's look (RA4):
// - `MicroKey` hover keeps micro-scale shadows `(3, 4, σ4)` / `(-2, -2, σ2.5)`
//   rather than the CSS's doubled key-size hover shadows (soft-rubber §2 :60),
//   and uses the recessed interlock when disabled (soft-rubber §3 :114).
// - `GroupSegment` / `StripSegment` neutral hover uses `RaiseHoverHi -> Clear`
//   instead of an unlisted 68% alpha-mix token (MT-D6 Q3).
// - `HalfRow` hover uses `RaiseHoverHi -> RowHover` instead of an unlisted
//   42% mix token (MT-D6 Q3).
// - `Hint` disabled uses the recessed interlock tokens rather than 48% opacity
//   (MT-D6 Q3, RD:588).
// - `RowMark` Neutral tint uses `Token::Hairline` instead of an unlisted 26%
//   `Muted` token (MT-D6 §8, Q3); `Primary` is `Accent` (pivot, Q4) and
//   `Warning` is `Warning` (stale), sharing `MARK_LAYOUT`'s 2 pt width.
// - `Readout` toned top edge uses `PositiveInk`/`NegativeInk` directly rather
//   than an unlisted 70% alpha token (MT-D6 §8, Q3).
// - `StripKey` hover/pressed/disabled, `Chip`/`Led` five-finish rows,
//   `Warning` segment/pad columns, and `ActionPad`/`Readout` `Refused` (2 pt
//   flush `Danger` ring clearing MT-D6 §11 test 4b) fill the §8 addendum items
//   on existing tokens.
// ---------------------------------------------------------------------------

static MARK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(2.0, 2.0),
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
        right: 9.0,
        bottom: 4.0,
        left: 9.0,
    },
    min: Size::new(58.0, 26.0),
};
static STRIP_KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 0.0,
        right: 12.0,
        bottom: 0.0,
        left: 12.0,
    },
    min: Size::new(24.0, 26.0),
};
static HINT_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 2.0,
        right: 4.0,
        bottom: 2.0,
        left: 4.0,
    },
    min: Size::new(16.0, 15.0),
};
static LED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::new(8.0, 8.0),
};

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
struct SmokedPalette {
    hi: Token,
    lo: Token,
    hov_hi: Token,
    hov_lo: Token,
    prs_hi: Token,
    prs_lo: Token,
    sheen: Token,
    ink: Token,
    ink_hover: Token,
    ink_selected: Token,
}

const PAD_PAL_NEUTRAL: SmokedPalette = SmokedPalette {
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
const SMOKED_POS: SmokedPalette = SmokedPalette {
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
const SMOKED_NEG: SmokedPalette = SmokedPalette {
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
const SMOKED_WARN: SmokedPalette = SmokedPalette {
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

const ROW_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
};
const ROW_DIM: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
};

/// Generic table row well (`Part::Row`, prototype `:2171-2185`, soft-rubber §5):
/// radius 8, hover `RowHover`, pressed/selected 160° sunken well.
static RUBBER_ROW: Recipe = Recipe {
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

/// Two-sided table half-row channel (`Part::HalfRow`, prototype `:1997-2021`,
/// soft-rubber §5): radius 6; hover gradient with top `KeyLift` / bottom
/// `Hairline` lines; pressed sunken `(0, 2, σ3)` + bottom `KeyLift`; selected
/// sunken channel ending in `AccentPressLo` with side `(2, 0, σ2.5)` and 3 pt
/// `Accent` inner index edge.
static RUBBER_HALF_ROW: Recipe = Recipe {
    radius: Corners::all(6.0),
    border_w: 0.0,
    seam_w: 0.0,
    states: [
        ROW_IDLE,
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RowHover,
                }),
                Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::KeyLift)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::Hairline)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::PressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::AccentPressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(2.0, 0.0, 2.5, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
                Layer::Inner(Shade::new(-3.0, 0.0, 0.0, Token::Accent)),
            ],
        },
        ROW_DIM,
        ROW_DIM,
        ROW_DIM,
    ],
    layout: &Layout::NONE,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const CENTER_IDLE: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::TextStrong,
    layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
};

/// Selected centre cell of a two-sided row (`Part::CenterCell`, prototype `:2032-2037`,
/// soft-rubber §5): sunken 180° `PressHi -> PressLo` with `(0, 2, σ3)` inset
/// and bottom `KeyLift` line, Persimmon `Accent` numeral.
static RUBBER_CENTER_CELL: Recipe = Recipe {
    radius: Corners::ZERO,
    border_w: 0.0,
    seam_w: 0.0,
    states: [
        CENTER_IDLE,
        CENTER_IDLE,
        CENTER_IDLE,
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(180.0),
                    from: Token::PressHi,
                    to: Token::PressLo,
                }),
                Layer::Inner(Shade::new(0.0, 2.0, 3.0, Token::ShadowInsetDark)),
                Layer::Inner(Shade::new(0.0, -1.0, 0.0, Token::KeyLift)),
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

/// Table row marks (`Part::RowMark`, MT-D6 §6, §8, Q3, Q4): Neutral = tint
/// mark (`Hairline` deviation for 26% `Muted`), Primary = pivot edge
/// (`Accent`), Warning = stale edge (`Warning`), sharing `MARK_LAYOUT`'s 2 pt
/// width.
static RUBBER_MARK_TINT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Hairline))],
    &MARK_LAYOUT,
);
static RUBBER_MARK_PIVOT: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[Layer::Face(Fill::Flat(Token::Accent))],
    &MARK_LAYOUT,
);
static RUBBER_MARK_STALE: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[Layer::Face(Fill::Flat(Token::Warning))],
    &MARK_LAYOUT,
);

/// Scrolled sticky table-header drop shadow (`Part::TableHead`, prototype
/// `:1968`, soft-rubber §5): `(0, 8, σ7, spread -6, HeadShadow)`.
static RUBBER_TABLE_HEAD: Recipe = Recipe::flat(
    &[Layer::Outer(
        Shade::new(0.0, 8.0, 7.0, Token::HeadShadow).spread(-6.0),
    )],
    Token::Text,
);

/// Micro button (`Part::MicroKey`, prototype `:1314-1355`, soft-rubber §2 :60):
/// radius 8, micro shadows `(3, 4, σ4)` / `(-2, -2, σ2.5)` / `(1, 1, σ1)` kept
/// on hover (recorded deviation), key-depth pressed/selected with `scale 0.982`
/// applied immediately on `row(0)` (instant motion until S-anim), and recessed
/// interlock when disabled.
static RUBBER_MICRO_KEY: Recipe = Recipe {
    radius: Corners::all(8.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: KEY_PRESSED,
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
    layout: &COMPACT_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

// Cushion shells (in-row group, standalone group, windowed strip, action bay)

/// In-row segmented group cushion (`Part::SegmentGroupInRow`, prototype `:1874`,
/// soft-rubber §2 :67, MT-D6 §5/§8): keeps standalone group radius 13 with
/// compact in-row shadows `(2, 3, σ3)` / `(-1.5, -1.5, σ2)` / `(±1, ±1, σ1)`.
static RUBBER_SEG_GROUP_IN_ROW: Recipe = plain_part(
    13.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(2.0, 3.0, 3.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.0, -1.0, 1.0, Token::KeyShadeGroup)),
    ],
    &Layout::NONE,
);

/// Standalone segmented group cushion (`Part::SegmentGroup`, prototype
/// `:1366-1370`, soft-rubber §2 :65): radius 13, drop `(3.5, 4.5, σ5)`, lift
/// `(-2.5, -2.5, σ3.5)`, mirrored inners `(±1.5, ±1.5, σ1.5)`.
static RUBBER_SEG_GROUP: Recipe = plain_part(
    13.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(3.5, 4.5, 5.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.5, -2.5, 3.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShadeGroup)),
    ],
    &Layout::NONE,
);

/// Windowed strip cushion (`Part::Strip`, prototype `:1929-1933`, soft-rubber
/// §2 :66): radius 11, drop `(3, 4, σ4.5)`, lift `(-2, -2, σ3)`, mirrored
/// inners `(±1.5, ±1.5, σ1.5)` with `KeyShadeStrip`.
static RUBBER_STRIP: Recipe = plain_part(
    11.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
        Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::KeyShadeStrip)),
    ],
    &Layout::NONE,
);

const STRIP_KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-2.0, -2.0, 2.5, Token::ShadowInsetLight)),
];

/// Windowed strip page key (`Part::StripKey`, prototype `:1954-1963`,
/// soft-rubber §2 :66, MT-D6 §8, Q1): `Strip` cushion without under-shade at
/// idle (radius 11), `Press::NONE` (0 Props on press/release per Test 9b),
/// outside `FocusRing`.
static RUBBER_STRIP_KEY: Recipe = Recipe {
    radius: Corners::all(11.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::Text,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::KeyFaceHi,
                    to: Token::KeyFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(3.0, 4.0, 4.5, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::KeyLift)),
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: STRIP_KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: STRIP_KEY_PRESSED,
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
    layout: &STRIP_KEY_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Action bay cushion (`Part::ActionBay`, prototype `:1523-1528`, soft-rubber
/// §2 :68): radius 14, drop `(5, 6, σ7)`, lift `(-3.5, -3.5, σ4.5)`, inner
/// `(1.5, 1.5, σ1.5, KeyLift)`.
static RUBBER_ACTION_BAY: Recipe = plain_part(
    14.0,
    1.0,
    Token::Clear,
    Token::Text,
    &[
        Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(145.0),
            from: Token::KeyFaceHi,
            to: Token::KeyFaceLo,
        }),
        Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::KeyLift)),
    ],
    &Layout::NONE,
);

/// Flush inside focus ring for segments and action pads (`Part::SegmentRing`,
/// prototype `:1862-1864`, soft-rubber §3 :115): `grow: 0.0`, 2 pt `Accent`,
/// instant motion.
static RUBBER_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);

const HINT_IDLE: StateLook = StateLook {
    border: Token::PressRim,
    ink: Token::Muted,
    layers: &[
        Layer::Outer(Shade::new(0.0, 1.0, 0.0, Token::ShadowLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(160.0),
            from: Token::PressHi,
            to: Token::PressLo,
        }),
        Layer::Inner(Shade::new(1.5, 2.0, 2.0, Token::ShadowInsetDark)),
    ],
};
const HINT_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: INTERLOCK,
};

/// Recessed hint keycap socket (`Part::Hint`, prototype `:1262-1267`,
/// soft-rubber §2 :90, MT-D6 Q3): radius 4, 160° `PressHi -> PressLo`, 1 pt
/// `PressRim` border, inner `(1.5, 2, σ2, ShadowInsetDark)` and 1 pt bottom
/// `ShadowLift`; disabled uses the recessed interlock (no opacity fade).
static RUBBER_HINT: Recipe = Recipe {
    radius: Corners::all(4.0),
    border_w: 1.0,
    seam_w: 0.0,
    states: [
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_IDLE,
        HINT_DISABLED,
        HINT_DISABLED,
        HINT_DISABLED,
    ],
    layout: &HINT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

// Positioned segments and action pads (`seam_w: 1.0`, `KeySeam`)

const SEG_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

const SEG_DISABLED: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::MutedDim,
    layers: SEG_INTERLOCK,
};

const GROUP_SEG_NEUTRAL_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.0, -3.0, 3.5, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

/// Neutral group segment (`Part::GroupSegment`, prototype `:1372-1418`,
/// soft-rubber §2 :71-73): radius 12, transparent idle face with 1 pt left
/// `KeyLiftSeam` catch-line and right `KeySeam`, hover gradient, and
/// `(4.5, 5.5, σ5.5)` / `(-3, -3, σ3.5)` pressed/selected inners.
static RUBBER_GROUP_SEG: Recipe = Recipe {
    radius: Corners::all(12.0),
    border_w: 0.0,
    seam_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::Text,
            layers: &[
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::Clear,
                }),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftSeam)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: GROUP_SEG_NEUTRAL_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: GROUP_SEG_NEUTRAL_PRESSED,
        },
        SEG_DISABLED,
        SEG_DISABLED,
        SEG_DISABLED,
    ],
    layout: &COMPACT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

struct SmokedSegLayers {
    idle: [Layer; 3],
    hover: [Layer; 3],
    pressed: [Layer; 4],
}

const fn smoked_seg_layers(p: SmokedPalette, dark_in: Shade, light_in: Shade) -> SmokedSegLayers {
    SmokedSegLayers {
        idle: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.hi,
                to: p.lo,
            }),
            Layer::Inner(Shade::new(1.5, 1.5, 1.5, p.sheen)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        hover: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.hov_hi,
                to: p.hov_lo,
            }),
            Layer::Inner(Shade::new(1.5, 1.5, 1.5, p.sheen)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
        pressed: [
            Layer::Face(Fill::Gradient {
                angle: GradientAngle::deg(145.0),
                from: p.prs_hi,
                to: p.prs_lo,
            }),
            Layer::Inner(dark_in),
            Layer::Inner(light_in),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    }
}

const fn smoked_seg_recipe(
    radius: f32,
    p: SmokedPalette,
    layers: &'static SmokedSegLayers,
    layout: &'static Layout,
) -> Recipe {
    Recipe {
        radius: Corners::all(radius),
        border_w: 0.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.idle,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_hover,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.pressed,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_selected,
                layers: &layers.pressed,
            },
            SEG_DISABLED,
            SEG_DISABLED,
            SEG_DISABLED,
        ],
        layout,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static GROUP_SEG_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::PositiveSheen),
);
static GROUP_SEG_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::NegativeSheen),
);
static GROUP_SEG_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(4.5, 5.5, 5.5, Token::ShadowInsetDark),
    Shade::new(-2.5, -2.5, 3.0, Token::WarningSheen),
);

/// Smoked `GroupSegment` finishes (`Positive`, `Negative`, `Warning`;
/// prototype `:1450-1466`, `:1506-1520`, soft-rubber §2 :76): inner sheen
/// `(1.5, 1.5, σ1.5)` replaces `KeyLiftSeam`, keeping `KeySeam` on trailing
/// edges.
static RUBBER_GROUP_SEG_POS: Recipe =
    smoked_seg_recipe(12.0, SMOKED_POS, &GROUP_SEG_POS_LAYERS, &COMPACT_LAYOUT);
static RUBBER_GROUP_SEG_NEG: Recipe =
    smoked_seg_recipe(12.0, SMOKED_NEG, &GROUP_SEG_NEG_LAYERS, &COMPACT_LAYOUT);
static RUBBER_GROUP_SEG_WARN: Recipe =
    smoked_seg_recipe(12.0, SMOKED_WARN, &GROUP_SEG_WARN_LAYERS, &COMPACT_LAYOUT);

const STRIP_SEG_NEUTRAL_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(145.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-2.0, -2.0, 2.5, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

/// Neutral windowed strip segment (`Part::StripSegment`, prototype `:1934-1952`,
/// soft-rubber §2 :75): radius 11, `KeyLiftStrip` catch-line, and
/// `(3, 4, σ4.5)` / `(-2, -2, σ2.5)` pressed/selected inners.
static RUBBER_STRIP_SEG: Recipe = Recipe {
    radius: Corners::all(11.0),
    border_w: 0.0,
    seam_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftStrip)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Face(Fill::Gradient {
                    angle: GradientAngle::deg(145.0),
                    from: Token::RaiseHoverHi,
                    to: Token::Clear,
                }),
                Layer::Inner(Shade::new(1.0, 0.0, 0.0, Token::KeyLiftStrip)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: STRIP_SEG_NEUTRAL_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: STRIP_SEG_NEUTRAL_PRESSED,
        },
        SEG_DISABLED,
        SEG_DISABLED,
        SEG_DISABLED,
    ],
    layout: &STRIP_SEG_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

static STRIP_SEG_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::PositiveSheen),
);
static STRIP_SEG_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::NegativeSheen),
);
static STRIP_SEG_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(3.0, 4.0, 4.5, Token::ShadowInsetDark),
    Shade::new(-2.0, -2.0, 2.5, Token::WarningSheen),
);

static RUBBER_STRIP_SEG_POS: Recipe =
    smoked_seg_recipe(11.0, SMOKED_POS, &STRIP_SEG_POS_LAYERS, &STRIP_SEG_LAYOUT);
static RUBBER_STRIP_SEG_NEG: Recipe =
    smoked_seg_recipe(11.0, SMOKED_NEG, &STRIP_SEG_NEG_LAYERS, &STRIP_SEG_LAYOUT);
static RUBBER_STRIP_SEG_WARN: Recipe =
    smoked_seg_recipe(11.0, SMOKED_WARN, &STRIP_SEG_WARN_LAYERS, &STRIP_SEG_LAYOUT);

const PAD_REFUSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: GradientAngle::deg(155.0),
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
    Layer::Seam {
        token: Token::KeySeam,
    },
    Layer::Ring {
        grow: 0.0,
        width: 2.0,
        token: Token::Danger,
    },
];

const fn pad_recipe(p: SmokedPalette, layers: &'static SmokedSegLayers) -> Recipe {
    let refused = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: PAD_REFUSED,
    };
    Recipe {
        radius: Corners::all(13.0),
        border_w: 0.0,
        seam_w: 1.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.idle,
            },
            // Soft Rubber action-pad hover changes face only: no ink change, no glow (soft-rubber §2 :78).
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.hover,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink,
                layers: &layers.pressed,
            },
            StateLook {
                border: Token::Clear,
                ink: p.ink_selected,
                layers: &layers.pressed,
            },
            SEG_DISABLED,
            SEG_DISABLED,
            refused,
        ],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static PAD_NEUTRAL_LAYERS: SmokedSegLayers = smoked_seg_layers(
    PAD_PAL_NEUTRAL,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::ShadowInsetLight),
);
static PAD_POS_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_POS,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::PositiveSheen),
);
static PAD_NEG_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_NEG,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::NegativeSheen),
);
static PAD_WARN_LAYERS: SmokedSegLayers = smoked_seg_layers(
    SMOKED_WARN,
    Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark),
    Shade::new(-3.0, -3.0, 4.0, Token::WarningSheen),
);

/// Action pads (`Part::ActionPad`, prototype `:1529-1552`, `:2150-2161`,
/// soft-rubber §2 :77-80, MT-D6 §4, §8): radius 13, `seam_w: 1.0`, face-only
/// hover, key-depth pressed/staged `(5, 6, σ6.5)` + `(-3, -3, σ4)`, solid
/// recessed interlock when blocked, and interlock + 2 pt flush `Danger` ring
/// when refused.
static RUBBER_ACTION_PAD: Recipe = pad_recipe(PAD_PAL_NEUTRAL, &PAD_NEUTRAL_LAYERS);
static RUBBER_ACTION_PAD_POS: Recipe = pad_recipe(SMOKED_POS, &PAD_POS_LAYERS);
static RUBBER_ACTION_PAD_NEG: Recipe = pad_recipe(SMOKED_NEG, &PAD_NEG_LAYERS);
static RUBBER_ACTION_PAD_WARN: Recipe = pad_recipe(SMOKED_WARN, &PAD_WARN_LAYERS);

// Status chips & LEDs (all five finishes toned; §8 addendum on existing tokens)

const fn chip_layers(angle: f32, from: Token, to: Token, inner: Token) -> [Layer; 4] {
    [
        Layer::Outer(Shade::new(3.0, 4.0, 4.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-2.0, -2.0, 2.5, Token::KeyLift)),
        Layer::Face(Fill::Gradient {
            angle: GradientAngle::deg(angle),
            from,
            to,
        }),
        Layer::Inner(Shade::new(1.0, 1.0, 1.0, inner)),
    ]
}

static CHIP_LAYERS_NEUTRAL: [Layer; 4] =
    chip_layers(145.0, Token::KeyFaceHi, Token::KeyFaceLo, Token::KeyLift);
static CHIP_LAYERS_PRIMARY: [Layer; 4] =
    chip_layers(160.0, Token::AccentHi, Token::AccentLo, Token::PrimaryLight);
static CHIP_LAYERS_POS: [Layer; 4] = chip_layers(
    145.0,
    Token::PositiveHi,
    Token::PositiveLo,
    Token::PositiveSheen,
);
static CHIP_LAYERS_NEG: [Layer; 4] = chip_layers(
    145.0,
    Token::NegativeHi,
    Token::NegativeLo,
    Token::NegativeSheen,
);
static CHIP_LAYERS_WARN: [Layer; 4] = chip_layers(
    145.0,
    Token::WarningHi,
    Token::WarningLo,
    Token::WarningSheen,
);

static RUBBER_CHIP: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::Text,
    &CHIP_LAYERS_NEUTRAL,
    &HINT_LAYOUT,
);
static RUBBER_CHIP_PRIMARY: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::AccentInk,
    &CHIP_LAYERS_PRIMARY,
    &HINT_LAYOUT,
);
static RUBBER_CHIP_POS: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::PositiveInk,
    &CHIP_LAYERS_POS,
    &HINT_LAYOUT,
);
static RUBBER_CHIP_NEG: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::NegativeInk,
    &CHIP_LAYERS_NEG,
    &HINT_LAYOUT,
);
static RUBBER_CHIP_WARN: Recipe = plain_part(
    8.0,
    0.0,
    Token::Clear,
    Token::WarningInk,
    &CHIP_LAYERS_WARN,
    &HINT_LAYOUT,
);

static RUBBER_LED: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Muted,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 3.0, Token::ShadowLift)),
        Layer::Face(Fill::Flat(Token::Muted)),
    ],
    &LED_LAYOUT,
);
static RUBBER_LED_PRIMARY: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Accent,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::AccentGlow)),
        Layer::Face(Fill::Flat(Token::Accent)),
    ],
    &LED_LAYOUT,
);
static RUBBER_LED_POS: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Success,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::SuccessGlow)),
        Layer::Face(Fill::Flat(Token::Success)),
    ],
    &LED_LAYOUT,
);
static RUBBER_LED_NEG: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Danger,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::DangerGlow)),
        Layer::Face(Fill::Flat(Token::Danger)),
    ],
    &LED_LAYOUT,
);
static RUBBER_LED_WARN: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Warning,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::WarningGlow)),
        Layer::Face(Fill::Flat(Token::Warning)),
    ],
    &LED_LAYOUT,
);

// Outcome readout wells (prototype `:2092-2097`, `:2164-2167`,
// soft-rubber §2 :100, MT-D6 §4, §8, Q3)

const fn readout_recipe(ink: Token, idle: &'static [Layer], refused: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::Clear,
        ink,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 0.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static RUBBER_READOUT: Recipe = readout_recipe(
    Token::Text,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static RUBBER_READOUT_POS: Recipe = readout_recipe(
    Token::PositiveInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static RUBBER_READOUT_NEG: Recipe = readout_recipe(
    Token::NegativeInk,
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.5, 3.5, 4.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::KeyLift)),
        Layer::Inner(Shade::new(0.0, 2.0, 0.0, Token::NegativeInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);

/// Soft Rubber's default scrollbar metrics: 6 pt pill track/thumb inset 2 pt
/// from the port edge with a 24 pt minimum thumb length.
pub const RUBBER_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Soft Rubber, the tactile material feel, including pillowed borderless
/// Positive (Smoked Emerald), Negative (Smoked Crimson), and Warning (Smoked
/// Amber) finishes.
pub static RUBBER: Feel = Feel::new(
    "Soft Rubber",
    [
        [
            &RUBBER_KEY,
            &RUBBER_DOME,
            &RUBBER_POSITIVE,
            &RUBBER_NEGATIVE,
            &RUBBER_KEY,
        ],
        [&FOCUS_RING; FINISHES],
        [&FIELD_RING; FINISHES],
        [&RUBBER_DECK; FINISHES],
        [&RUBBER_BAY; FINISHES],
        [&RUBBER_RAISED; FINISHES],
        [&RUBBER_FLOAT; FINISHES],
        [&RUBBER_ROW; FINISHES],
        [&RUBBER_HALF_ROW; FINISHES],
        [&RUBBER_CENTER_CELL; FINISHES],
        [
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_PIVOT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_STALE,
        ],
        [&RUBBER_TABLE_HEAD; FINISHES],
        [&RUBBER_MICRO_KEY; FINISHES],
        [&RUBBER_SEG_GROUP_IN_ROW; FINISHES],
        [&RUBBER_SEG_GROUP; FINISHES],
        [
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG_POS,
            &RUBBER_GROUP_SEG_NEG,
            &RUBBER_GROUP_SEG_WARN,
        ],
        [&RUBBER_SEGMENT_RING; FINISHES],
        [&RUBBER_HINT; FINISHES],
        [&RUBBER_STRIP; FINISHES],
        [
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG_POS,
            &RUBBER_STRIP_SEG_NEG,
            &RUBBER_STRIP_SEG_WARN,
        ],
        [&RUBBER_STRIP_KEY; FINISHES],
        [&RUBBER_ACTION_BAY; FINISHES],
        [
            &RUBBER_ACTION_PAD,
            &RUBBER_ACTION_PAD,
            &RUBBER_ACTION_PAD_POS,
            &RUBBER_ACTION_PAD_NEG,
            &RUBBER_ACTION_PAD_WARN,
        ],
        [
            &RUBBER_CHIP,
            &RUBBER_CHIP_PRIMARY,
            &RUBBER_CHIP_POS,
            &RUBBER_CHIP_NEG,
            &RUBBER_CHIP_WARN,
        ],
        [
            &RUBBER_LED,
            &RUBBER_LED_PRIMARY,
            &RUBBER_LED_POS,
            &RUBBER_LED_NEG,
            &RUBBER_LED_WARN,
        ],
        [
            &RUBBER_READOUT,
            &RUBBER_READOUT,
            &RUBBER_READOUT_POS,
            &RUBBER_READOUT_NEG,
            &RUBBER_READOUT,
        ],
    ],
    RUBBER_SCROLL_METRICS,
);

/// Compile-time budget check: Soft Rubber stays within `kui-widgets`'s part caps.
const _: () = assert!(RUBBER.fits(), "RUBBER stays within its parts' caps");

/// Compile-time idle proof: Soft Rubber declares no ambient effects (§5 #2, §7.3 #4).
const _: () = assert!(RUBBER.idles(), "RUBBER idles at rest");

/// Complete Soft Rubber bundle: [`DARK_TITANIUM`] chrome, [`PERSIMMON`] accent,
/// and [`RUBBER`] feel.
pub const THEME: Theme = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
