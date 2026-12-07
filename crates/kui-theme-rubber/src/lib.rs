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
    Press, Recipe, STATES, ScrollMetrics, Shade, Size, StateLook, Sweep, Transition,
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
    c[T::ChartVwap as usize] = Srgb::hex(0x38_bd_f8);
    c[T::RowBg as usize] = Srgb::hex(0x0c_0e_11);
    c[T::RowAlt as usize] = Srgb::hex(0x10_13_18);
    c[T::RowItm as usize] = Srgb::hex(0x12_16_1e);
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
// MT-11b-1 minimal placeholder recipes for the 19 added parts (MT-D6 §2, §6).
// Full plain recipes land in MT-11b-2 and Soft Rubber values in MT-11c.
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

const fn seg_part(radius: f32, ink: Token, layers: &'static [Layer]) -> Recipe {
    Recipe {
        radius: Corners::all(radius),
        border_w: 0.0,
        seam_w: 1.0,
        states: [StateLook {
            border: Token::Clear,
            ink,
            layers,
        }; STATES],
        layout: &COMPACT_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

const PAD_REFUSED: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PressHi)),
    Layer::Seam {
        token: Token::KeySeam,
    },
    Layer::Ring {
        grow: 0.0,
        width: 2.0,
        token: Token::Danger,
    },
];

const fn pad_part(ink: Token, layers: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::Clear,
        ink,
        layers,
    };
    let refused = StateLook {
        border: Token::Clear,
        ink: Token::Danger,
        layers: PAD_REFUSED,
    };
    Recipe {
        radius: Corners::all(13.0),
        border_w: 0.0,
        seam_w: 1.0,
        states: [normal, normal, normal, normal, normal, normal, refused],
        layout: &KEY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

const fn readout_part(idle: &'static [Layer], refused: &'static [Layer]) -> Recipe {
    let normal = StateLook {
        border: Token::PressRim,
        ink: Token::Text,
        layers: idle,
    };
    let ref_look = StateLook {
        border: Token::Danger,
        ink: Token::Danger,
        layers: refused,
    };
    Recipe {
        radius: Corners::all(10.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [normal, normal, normal, normal, normal, normal, ref_look],
        layout: &BAY_LAYOUT,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    }
}

static RUBBER_ROW: Recipe = Recipe::flat(&[Layer::Face(Fill::Flat(Token::RowHover))], Token::Text);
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
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Seam))],
    &MARK_LAYOUT,
);
static RUBBER_MARK_STALE: Recipe = plain_part(
    0.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Warning))],
    &MARK_LAYOUT,
);
static RUBBER_TABLE_HEAD: Recipe =
    Recipe::flat(&[Layer::Face(Fill::Flat(Token::HeadShadow))], Token::Text);
// Standalone MicroKey scales like RUBBER_KEY (MT-D6 §2, §11 test 9b).
static RUBBER_MICRO_KEY: Recipe = Recipe {
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    ..plain_part(
        8.0,
        0.0,
        Token::Clear,
        Token::TextStrong,
        &[Layer::Face(Fill::Flat(Token::KeyFaceHi))],
        &COMPACT_LAYOUT,
    )
};
static RUBBER_STRIP_KEY: Recipe = plain_part(
    11.0,
    0.0,
    Token::Clear,
    Token::TextStrong,
    &[Layer::Face(Fill::Flat(Token::KeyFaceHi))],
    &COMPACT_LAYOUT,
);
static RUBBER_CUSHION: Recipe = plain_part(
    13.0,
    0.0,
    Token::Clear,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::Bay))],
    &Layout::NONE,
);
static RUBBER_SEGMENT_RING: Recipe = Recipe::ring(&[Layer::Ring {
    grow: 0.0,
    width: 2.0,
    token: Token::Accent,
}]);
static RUBBER_HINT: Recipe = plain_part(
    6.0,
    1.0,
    Token::RaiseRim,
    Token::Muted,
    &[Layer::Face(Fill::Flat(Token::KeyFaceLo))],
    &COMPACT_LAYOUT,
);

const SEG_N: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::KeyFaceHi)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];
const SEG_P: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PositiveHi)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];
const SEG_X: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::NegativeHi)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];
const SEG_W: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::WarningHi)),
    Layer::Seam {
        token: Token::KeySeam,
    },
];

static RUBBER_GROUP_SEG: Recipe = seg_part(12.0, Token::TextStrong, SEG_N);
static RUBBER_GROUP_SEG_POS: Recipe = seg_part(12.0, Token::PositiveInk, SEG_P);
static RUBBER_GROUP_SEG_NEG: Recipe = seg_part(12.0, Token::NegativeInk, SEG_X);
static RUBBER_GROUP_SEG_WARN: Recipe = seg_part(12.0, Token::WarningInk, SEG_W);

static RUBBER_STRIP_SEG: Recipe = seg_part(11.0, Token::TextStrong, SEG_N);
static RUBBER_STRIP_SEG_POS: Recipe = seg_part(11.0, Token::PositiveInk, SEG_P);
static RUBBER_STRIP_SEG_NEG: Recipe = seg_part(11.0, Token::NegativeInk, SEG_X);
static RUBBER_STRIP_SEG_WARN: Recipe = seg_part(11.0, Token::WarningInk, SEG_W);

static RUBBER_EXEC_PAD: Recipe = pad_part(Token::TextStrong, SEG_N);
static RUBBER_EXEC_PAD_POS: Recipe = pad_part(Token::PositiveInk, SEG_P);
static RUBBER_EXEC_PAD_NEG: Recipe = pad_part(Token::NegativeInk, SEG_X);
static RUBBER_EXEC_PAD_WARN: Recipe = pad_part(Token::WarningInk, SEG_W);

static RUBBER_CHIP: Recipe = plain_part(
    9.0,
    1.0,
    Token::Hairline,
    Token::Text,
    &[Layer::Face(Fill::Flat(Token::RaiseHi))],
    &COMPACT_LAYOUT,
);
static RUBBER_CHIP_PRIMARY: Recipe = plain_part(
    9.0,
    1.0,
    Token::AccentRing,
    Token::Accent,
    &[Layer::Face(Fill::Flat(Token::AccentSoft))],
    &COMPACT_LAYOUT,
);
static RUBBER_CHIP_POS: Recipe = plain_part(
    9.0,
    1.0,
    Token::PositiveSheen,
    Token::PositiveInk,
    &[Layer::Face(Fill::Flat(Token::PositiveHi))],
    &COMPACT_LAYOUT,
);
static RUBBER_CHIP_NEG: Recipe = plain_part(
    9.0,
    1.0,
    Token::NegativeSheen,
    Token::NegativeInk,
    &[Layer::Face(Fill::Flat(Token::NegativeHi))],
    &COMPACT_LAYOUT,
);
static RUBBER_CHIP_WARN: Recipe = plain_part(
    9.0,
    1.0,
    Token::WarningSheen,
    Token::WarningInk,
    &[Layer::Face(Fill::Flat(Token::WarningHi))],
    &COMPACT_LAYOUT,
);

static RUBBER_LED: Recipe = plain_part(
    4.0,
    0.0,
    Token::Clear,
    Token::Text,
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
    Token::Text,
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
    Token::Text,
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
    Token::Text,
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
    Token::Text,
    &[
        Layer::Outer(Shade::new(0.0, 0.0, 4.0, Token::WarningGlow)),
        Layer::Face(Fill::Flat(Token::Warning)),
    ],
    &LED_LAYOUT,
);

static RUBBER_READOUT: Recipe = readout_part(
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::Hairline)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::Hairline)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static RUBBER_READOUT_POS: Recipe = readout_part(
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::PositiveInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::PositiveInk)),
        Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Danger,
        },
    ],
);
static RUBBER_READOUT_NEG: Recipe = readout_part(
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::NegativeInk)),
    ],
    &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(2.0, 0.0, 0.0, Token::NegativeInk)),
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
/// Positive (Smoked Emerald) and Negative (Smoked Crimson) finishes.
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
        [&RUBBER_ROW; FINISHES],
        [&RUBBER_ROW; FINISHES],
        [
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_PIVOT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_TINT,
            &RUBBER_MARK_STALE,
        ],
        [&RUBBER_TABLE_HEAD; FINISHES],
        [&RUBBER_MICRO_KEY; FINISHES],
        [&RUBBER_CUSHION; FINISHES],
        [&RUBBER_CUSHION; FINISHES],
        [
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG,
            &RUBBER_GROUP_SEG_POS,
            &RUBBER_GROUP_SEG_NEG,
            &RUBBER_GROUP_SEG_WARN,
        ],
        [&RUBBER_SEGMENT_RING; FINISHES],
        [&RUBBER_HINT; FINISHES],
        [&RUBBER_CUSHION; FINISHES],
        [
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG,
            &RUBBER_STRIP_SEG_POS,
            &RUBBER_STRIP_SEG_NEG,
            &RUBBER_STRIP_SEG_WARN,
        ],
        [&RUBBER_STRIP_KEY; FINISHES],
        [&RUBBER_CUSHION; FINISHES],
        [
            &RUBBER_EXEC_PAD,
            &RUBBER_EXEC_PAD,
            &RUBBER_EXEC_PAD_POS,
            &RUBBER_EXEC_PAD_NEG,
            &RUBBER_EXEC_PAD_WARN,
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
