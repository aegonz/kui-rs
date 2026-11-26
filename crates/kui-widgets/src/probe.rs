//! Neutral probe scheme, palette, feel, and theme for `kui-widgets`'s own
//! tests, doctests, and `ab` benchmarks (no named product look).

use kui_core::layout::{EdgeInsets, Size};
use kui_core::paint::CornerRadii;

use crate::feel::{
    FINISHES, Feel, Fill, Layer, Layout, MOTIONS, Press, Recipe, STATES, ScrollMetrics, Shade,
    StateLook, Transition,
};
use crate::look::Theme;
use crate::theme::{ALL, CHROME_TOKENS, PALETTE_TOKENS, Palette, Scheme, Srgb, Token};

/// Build a valid neutral chrome table matching every token's opacity class.
const fn neutral_chrome() -> [Srgb; CHROME_TOKENS] {
    let mut c = [Srgb::UNSET; CHROME_TOKENS];
    let mut i = 0;
    while i < CHROME_TOKENS {
        let token = ALL[i];
        c[i] = if token.is_opaque() {
            Srgb::hex(0x20_24_28)
        } else {
            Srgb::rgba(255, 255, 255, 0.12)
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
    c[Token::ShadowDrop as usize] = Srgb::rgba(0, 0, 0, 0.50);
    c[Token::ShadowLift as usize] = Srgb::rgba(255, 255, 255, 0.06);
    c[Token::ShadowInsetDark as usize] = Srgb::rgba(0, 0, 0, 0.65);
    c[Token::ShadowInsetLight as usize] = Srgb::rgba(255, 255, 255, 0.06);
    c[Token::FloatShadowDeep as usize] = Srgb::rgba(0, 0, 0, 0.70);
    c[Token::FloatShadowTight as usize] = Srgb::rgba(0, 0, 0, 0.45);
    c
}

/// Neutral probe chrome scheme.
pub const SCHEME: Scheme = Scheme::new("Probe", true, neutral_chrome());

/// Neutral probe accent palette.
pub const PALETTE: Palette = Palette::new(
    "Probe",
    [
        Srgb::hex(0x3b_82_f6),
        Srgb::hex(0x60_a5_fa),
        Srgb::hex(0x25_63_eb),
        Srgb::rgba(59, 130, 246, 0.16),
        Srgb::rgba(59, 130, 246, 0.44),
        Srgb::rgba(59, 130, 246, 0.80),
        Srgb::hex(0x08_10_1c),
    ],
);

const _: () = assert!(PALETTE_TOKENS == 7);

static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

static RING_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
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

const KEY_INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PressHi)),
    Layer::Inner(Shade::new(2.0, 3.0, 3.0, Token::ShadowInsetDark)),
];

const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Flat(Token::PressHi)),
    Layer::Inner(Shade::new(4.0, 5.0, 5.0, Token::ShadowInsetDark)),
];

static PROBE_KEY: Recipe = Recipe {
    radius: CornerRadii::all(10.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::RaiseRim,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(4.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.0, -2.0, 3.0, Token::ShadowLift)),
                Layer::Face(Fill::Flat(Token::RaiseHi)),
            ],
        },
        StateLook {
            border: Token::RaiseRimHover,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-2.5, -2.5, 3.5, Token::ShadowLift)),
                Layer::Face(Fill::Flat(Token::RaiseHoverHi)),
            ],
        },
        StateLook {
            border: Token::PressRim,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::PressRim,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.985,
        dy: 0.0,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

static PROBE_PRIMARY: Recipe = Recipe {
    radius: CornerRadii::all(10.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 6.0, 8.0, Token::AccentGlow)),
                Layer::Outer(Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Face(Fill::Flat(Token::AccentHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 6.0, 8.0, Token::AccentGlow)),
                Layer::Outer(Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop)),
                Layer::Face(Fill::Flat(Token::PrimaryHovHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 0.0, 6.0, Token::AccentGlow)),
                Layer::Face(Fill::Flat(Token::PrimaryPrsHi)),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(Shade::new(0.0, 0.0, 6.0, Token::AccentGlow)),
                Layer::Face(Fill::Flat(Token::PrimaryPrsHi)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: KEY_INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: [Transition::INSTANT; MOTIONS],
};

const RING_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Accent,
    layers: &[Layer::Ring {
        grow: 4.0,
        width: 2.0,
        token: Token::Accent,
    }],
};

static PROBE_RING: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [RING_LOOK; STATES],
    layout: &RING_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const DECK_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bg))],
};

static PROBE_DECK: Recipe = Recipe {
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

static PROBE_BAY: Recipe = Recipe {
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
        Layer::Outer(Shade::new(4.0, 6.0, 7.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
        Layer::Face(Fill::Flat(Token::RaiseHi)),
    ],
};

static PROBE_RAISED: Recipe = Recipe {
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
        Layer::Outer(Shade::new(0.0, 16.0, 18.0, Token::FloatShadowDeep).spread(-6.0)),
        Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
        Layer::Face(Fill::Flat(Token::FloatHi)),
    ],
};

static PROBE_FLOAT: Recipe = Recipe {
    radius: CornerRadii::all(14.0),
    border_w: 1.0,
    states: [FLOAT_LOOK; STATES],
    layout: &FLOAT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Neutral probe scrollbar metrics.
pub const SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Neutral probe feel used by `kui-widgets` tests, doctests, and `ab` loads.
pub static FEEL: Feel = Feel::new(
    "Probe",
    [
        [&PROBE_KEY, &PROBE_PRIMARY, &PROBE_KEY, &PROBE_KEY],
        [&PROBE_RING; FINISHES],
        [&PROBE_DECK; FINISHES],
        [&PROBE_BAY; FINISHES],
        [&PROBE_RAISED; FINISHES],
        [&PROBE_FLOAT; FINISHES],
    ],
    SCROLL_METRICS,
);

const _: () = assert!(FEEL.fits(), "probe feel stays within its parts' caps");

/// Neutral probe theme bundle.
pub const THEME: Theme = Theme::new(SCHEME, PALETTE, &FEEL);
