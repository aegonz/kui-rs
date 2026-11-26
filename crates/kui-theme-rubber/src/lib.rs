//! Soft Rubber feel, Dark Titanium scheme, and Persimmon palette for KUI
//! (ADR-055, `w-design.md` 2026-11-25 theme-crate split).
//!
//! Built solely on `kui-widgets`'s public theme and feel APIs, with zero
//! private access. Each part ([`DARK_TITANIUM`], [`PERSIMMON`], [`RUBBER`])
//! can be mixed freely with any other theme crate's schemes, palettes, or
//! feels, or installed together via [`THEME`].

#![forbid(unsafe_code)]

use kui_core::layout::{EdgeInsets, Size};
use kui_core::paint::CornerRadii;
use kui_widgets::feel::{
    Curve, FINISHES, Fill, Layer, Layout, MOTIONS, Press, Recipe, STATES, ScrollMetrics, Shade,
    StateLook, Sweep, Transition,
};
use kui_widgets::theme::{CHROME_TOKENS, PALETTE_TOKENS, Srgb};
use kui_widgets::{Feel, Palette, Scheme, Theme, Token};

/// White at straight alpha `alpha`.
const fn white(alpha: f32) -> Srgb {
    Srgb::rgba(255, 255, 255, alpha)
}

/// Black at straight alpha `alpha`.
const fn black(alpha: f32) -> Srgb {
    Srgb::rgba(0, 0, 0, alpha)
}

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
    c[T::OledBorder as usize] = white(0.06);
    c[T::Hairline as usize] = white(0.07);
    c[T::Seam as usize] = Srgb::hex(0x07_08_0b);
    c[T::BezelBg as usize] = Srgb::hex(0x0b_0d_10);
    c[T::BezelRim as usize] = white(0.07);
    c[T::RaiseHi as usize] = Srgb::hex(0x1f_22_2a);
    c[T::RaiseLo as usize] = Srgb::hex(0x15_17_1c);
    c[T::RaiseHoverHi as usize] = Srgb::hex(0x26_2a_34);
    c[T::RaiseHoverLo as usize] = Srgb::hex(0x18_1b_21);
    c[T::RaiseRim as usize] = white(0.085);
    c[T::RaiseRimHover as usize] = white(0.16);
    c[T::ShadowDrop as usize] = black(0.64);
    c[T::ShadowLift as usize] = white(0.045);
    c[T::PressHi as usize] = Srgb::hex(0x0d_0f_13);
    c[T::PressLo as usize] = Srgb::hex(0x15_18_1e);
    c[T::PressRim as usize] = white(0.055);
    c[T::ShadowInsetDark as usize] = black(0.82);
    c[T::ShadowInsetLight as usize] = white(0.045);
    c[T::FloatHi as usize] = Srgb::hex(0x1c_1f_26);
    c[T::FloatLo as usize] = Srgb::hex(0x13_15_1a);
    c[T::FloatRim as usize] = white(0.11);
    c[T::FloatShadowDeep as usize] = black(0.82);
    c[T::FloatShadowTight as usize] = black(0.55);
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
    c[T::ChartGrid as usize] = white(0.05);
    c[T::ChartText as usize] = Srgb::hex(0x8b_94_a4);
    c[T::ChartVwap as usize] = Srgb::hex(0x38_bd_f8);
    c[T::RowBg as usize] = Srgb::hex(0x0c_0e_11);
    c[T::RowAlt as usize] = Srgb::hex(0x10_13_18);
    c[T::RowItm as usize] = Srgb::hex(0x12_16_1e);
    c[T::RowHover as usize] = Srgb::hex(0x19_1d_26);
    c[T::StickyBg as usize] = Srgb::hex(0x11_14_19);
    c[T::PinShadow as usize] = black(0.68);
    c[T::HeadShadow as usize] = black(0.72);
    // Soft Rubber.
    let bg = c[T::Bg as usize];
    c[T::RubFaceHi as usize] = c[T::RaiseHi as usize].mix(0.82, bg);
    c[T::RubFaceLo as usize] = c[T::RaiseLo as usize].mix(0.90, bg);
    let lift = white(0.08);
    c[T::RubLift as usize] = lift;
    c[T::RubShade as usize] = black(0.16);
    c[T::RubShadeGroup as usize] = black(0.15);
    c[T::RubShadeStrip as usize] = black(0.14);
    c[T::RubSeam as usize] = c[T::Seam as usize].fade(0.36);
    c[T::RubLiftSeam as usize] = lift.fade(0.75);
    c[T::RubLiftStrip as usize] = lift.fade(0.70);
    c[T::SmkShade as usize] = black(0.18);
    // Smoked emerald and crimson: rest / hover / press mixes over the
    // raise, hover and press faces.
    let (raise_hi, raise_lo) = (c[T::RaiseHi as usize], c[T::RaiseLo as usize]);
    let (hover_hi, hover_lo) = (c[T::RaiseHoverHi as usize], c[T::RaiseHoverLo as usize]);
    let (press_hi, press_lo) = (c[T::PressHi as usize], c[T::PressLo as usize]);
    c[T::SmkEmHi as usize] = success.mix(0.15, raise_hi);
    c[T::SmkEmLo as usize] = success.mix(0.05, raise_lo);
    c[T::SmkEmHovHi as usize] = success.mix(0.24, hover_hi);
    c[T::SmkEmHovLo as usize] = success.mix(0.09, hover_lo);
    c[T::SmkEmPrsHi as usize] = success.mix(0.12, press_hi);
    c[T::SmkEmPrsLo as usize] = success.mix(0.05, press_lo);
    c[T::SmkEmInk as usize] = Srgb::hex(0x86_ef_ac);
    c[T::SmkEmInkHov as usize] = Srgb::hex(0xdc_fc_e7);
    c[T::SmkEmSheen as usize] = Srgb::rgba(74, 222, 128, 0.16);
    c[T::SmkCrHi as usize] = danger.mix(0.13, raise_hi);
    c[T::SmkCrLo as usize] = danger.mix(0.04, raise_lo);
    c[T::SmkCrHovHi as usize] = danger.mix(0.21, hover_hi);
    c[T::SmkCrHovLo as usize] = danger.mix(0.08, hover_lo);
    c[T::SmkCrPrsHi as usize] = danger.mix(0.10, press_hi);
    c[T::SmkCrPrsLo as usize] = danger.mix(0.04, press_lo);
    c[T::SmkCrInk as usize] = Srgb::hex(0xfd_a4_af);
    c[T::SmkCrInkHov as usize] = Srgb::hex(0xff_e4_e6);
    c[T::SmkCrSheen as usize] = Srgb::rgba(255, 107, 118, 0.16);
    c
}

/// Dark Titanium, the dark chrome scheme with Soft Rubber and Smoked tokens.
pub const DARK_TITANIUM: Scheme = Scheme::new("Dark Titanium", true, dark_titanium_chrome());

/// Persimmon, the dark accent palette.
pub const PERSIMMON: Palette = Palette::new("Persimmon", persimmon_tokens());

const fn persimmon_tokens() -> [Srgb; PALETTE_TOKENS] {
    [
        Srgb::hex(0xff_55_1a),
        Srgb::hex(0xff_71_3d),
        Srgb::hex(0xd9_3e_08),
        Srgb::rgba(255, 85, 26, 0.16),
        Srgb::rgba(255, 85, 26, 0.44),
        Srgb::rgba(255, 85, 26, 0.82),
        Srgb::hex(0x12_08_04),
    ]
}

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

/// A ring takes no room: it is drawn outside its control.
static RING_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

/// Soft Rubber's spring-back curve.
const SPRING: Curve = Curve::Bezier([0.22, 1.0, 0.36, 1.0]);

/// The rubber key's motions.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 150,
        curve: SPRING,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 130,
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
        ms: 120,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// Soft Rubber's recessed interlock: every control's disabled and blocked look.
const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: 155.0,
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// The rubber key held down: depth only.
const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: 145.0,
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.5, -3.5, 4.0, Token::ShadowInsetLight)),
];

/// Soft Rubber's neutral key, radius 13, transparent 1 pt border.
static RUBBER_KEY: Recipe = Recipe {
    radius: CornerRadii::all(13.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::RubLift)),
                Layer::Face(Fill::Gradient {
                    angle: 145.0,
                    from: Token::RubFaceHi,
                    to: Token::RubFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::RubLift)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::RubShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::RubLift)),
                Layer::Face(Fill::Gradient {
                    angle: 145.0,
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::RubLift)),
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
        angle: 160.0,
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::PrimaryInset)),
];

/// Solid Primary accent dome, radius 13 under Soft Rubber.
static RUBBER_DOME: Recipe = Recipe {
    radius: CornerRadii::all(13.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: 160.0,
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
                    angle: 160.0,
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
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: DOME_MOTION,
};

const RING_LAYERS: &[Layer] = &[Layer::Ring {
    grow: 4.0,
    width: 2.0,
    token: Token::Accent,
}];

const RING_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Accent,
    layers: RING_LAYERS,
};

static FOCUS_RING: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [RING_LOOK; STATES],
    layout: &RING_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

static DECK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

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

const DECK_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bg))],
};

static RUBBER_DECK: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [DECK_LOOK; STATES],
    layout: &DECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const BAY_LOOK: StateLook = StateLook {
    border: Token::PressRim,
    ink: Token::Text,
    layers: &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::ShadowInsetLight)),
    ],
};

static RUBBER_BAY: Recipe = Recipe {
    radius: CornerRadii::all(10.0),
    border_w: 1.0,
    states: [BAY_LOOK; STATES],
    layout: &BAY_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const RAISED_LOOK: StateLook = StateLook {
    border: Token::RaiseRim,
    ink: Token::Text,
    layers: &[
        Layer::Outer(Shade::new(5.0, 7.0, 8.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
        Layer::Face(Fill::Gradient {
            angle: 145.0,
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
};

static RUBBER_RAISED: Recipe = Recipe {
    radius: CornerRadii::all(12.0),
    border_w: 1.0,
    states: [RAISED_LOOK; STATES],
    layout: &RAISED_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const FLOAT_LOOK: StateLook = StateLook {
    border: Token::FloatRim,
    ink: Token::Text,
    layers: &[
        Layer::Outer(Shade::new(0.0, 24.0, 25.0, Token::FloatShadowDeep).spread(-10.0)),
        Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
        Layer::Face(Fill::Gradient {
            angle: 155.0,
            from: Token::FloatHi,
            to: Token::FloatLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::FloatRim)),
    ],
};

static RUBBER_FLOAT: Recipe = Recipe {
    radius: CornerRadii::all(14.0),
    border_w: 1.0,
    states: [FLOAT_LOOK; STATES],
    layout: &FLOAT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Soft Rubber's default scrollbar metrics: 6 pt pill track/thumb inset 2 pt
/// from the port edge with a 24 pt minimum thumb length.
pub const RUBBER_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Soft Rubber, the tactile material feel. The Smoked finishes draw the
/// neutral key until they have recipes of their own.
pub static RUBBER: Feel = Feel::new(
    "Soft Rubber",
    [
        [&RUBBER_KEY, &RUBBER_DOME, &RUBBER_KEY, &RUBBER_KEY],
        [&FOCUS_RING; FINISHES],
        [&RUBBER_DECK; FINISHES],
        [&RUBBER_BAY; FINISHES],
        [&RUBBER_RAISED; FINISHES],
        [&RUBBER_FLOAT; FINISHES],
    ],
    RUBBER_SCROLL_METRICS,
);

/// Compile-time budget check: Soft Rubber stays within `kui-widgets`'s part caps.
const _: () = assert!(RUBBER.fits(), "RUBBER stays within its parts' caps");

/// Complete Soft Rubber bundle: [`DARK_TITANIUM`] chrome, [`PERSIMMON`] accent,
/// and [`RUBBER`] feel.
pub const THEME: Theme = Theme::new(DARK_TITANIUM, PERSIMMON, &RUBBER);
