//! The theme's colours: tokens, the scheme and the palette that give them
//! values, and the palette blocks a widget's tokens resolve into.
//!
//! A widget names a [`Token`] (a role and a state), never a colour. The
//! window's palette holds two blocks: the **chrome** block, every token
//! the [`Scheme`] gives (surfaces, inks, shadows, the semantic hues), and
//! the **accent** block, the tokens the [`Palette`] gives with the scheme
//! (the accent family flips its ink with the scheme). A
//! [`Look`](crate::Look) carries the blocks a node's tokens resolve into,
//! so a scheme or palette switch rewrites palette slots and re-records
//! nothing.
//!
//! Values come from the design prototype
//! (`design-prototype.html`, sha256 `f765fbe4735e0088…`): the
//! dark scheme at its lines 13-37, Persimmon at 64-67, the rubber and
//! Smoked tokens at 1199-1259, the Primary dome at 170-185.
//!
//! **Blend space.** KUI blends in linear light and a browser blends CSS
//! colours in sRGB, so a translucent token's alpha is solved against the
//! colour it is drawn over ([`Token::backdrop`]: the background, or the
//! face a rim or light sits on) to give the same luminance there; one
//! alpha cannot match every backdrop. A `color-mix` over an opaque colour
//! is mixed in sRGB and baked opaque, which is exact.

use kui_records::{Paint, PaletteEntry};
use kui_types::{Color, srgb_to_linear};

/// A colour role and state: what a widget draws with, resolved through
/// its [`crate::Look`]'s blocks to a palette slot.
///
/// The tokens before [`Token::Accent`] are the chrome block's, given by a
/// [`Scheme`]; the rest are the accent block's, given by a [`Palette`]
/// with the scheme. [`Token::Clear`] is no colour: palette slot 0 at
/// alpha 0.
///
/// Each token has an opacity class ([`Token::is_opaque`]), fixed here: a
/// scheme or palette whose value breaks it does not build (a `const`
/// check of each built-in), so a record marked opaque stays opaque after
/// any switch.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Token {
    // Surfaces.
    Bg,
    BgEdge,
    Bay,
    Slate,
    Oled,
    OledBorder,
    Hairline,
    Seam,
    BezelBg,
    BezelRim,
    // The raised and pressed molds.
    RaiseHi,
    RaiseLo,
    RaiseHoverHi,
    RaiseHoverLo,
    RaiseRim,
    RaiseRimHover,
    ShadowDrop,
    ShadowLift,
    PressHi,
    PressLo,
    PressRim,
    ShadowInsetDark,
    ShadowInsetLight,
    FloatHi,
    FloatLo,
    FloatRim,
    FloatShadowDeep,
    FloatShadowTight,
    Backdrop,
    // Inks.
    TextStrong,
    Text,
    Muted,
    MutedDim,
    // The semantic hues.
    SuccessHi,
    Success,
    SuccessLo,
    SuccessInk,
    SuccessGlow,
    SuccessSoft,
    Warning,
    WarningGlow,
    WarningSoft,
    DangerHi,
    Danger,
    DangerLo,
    DangerGlow,
    DangerSoft,
    // Scrollbars, charts, rows.
    ScrollTrack,
    ScrollThumb,
    ScrollThumbHover,
    ChartGrid,
    ChartText,
    ChartVwap,
    RowBg,
    RowAlt,
    RowItm,
    RowHover,
    StickyBg,
    PinShadow,
    HeadShadow,
    // Soft Rubber.
    RubFaceHi,
    RubFaceLo,
    RubLift,
    RubShade,
    RubShadeGroup,
    RubShadeStrip,
    RubSeam,
    RubLiftSeam,
    RubLiftStrip,
    // Smoked emerald and crimson.
    SmkShade,
    SmkEmHi,
    SmkEmLo,
    SmkEmHovHi,
    SmkEmHovLo,
    SmkEmPrsHi,
    SmkEmPrsLo,
    SmkEmInk,
    SmkEmInkHov,
    SmkEmSheen,
    SmkCrHi,
    SmkCrLo,
    SmkCrHovHi,
    SmkCrHovLo,
    SmkCrPrsHi,
    SmkCrPrsLo,
    SmkCrInk,
    SmkCrInkHov,
    SmkCrSheen,
    // The accent block.
    Accent,
    AccentHi,
    AccentLo,
    AccentSoft,
    AccentGlow,
    AccentRing,
    AccentInk,
    /// `Accent` 7 % over `PressLo`: the selected chain half's end.
    AccentPressLo,
    /// The Primary dome's faces with the prototype's `brightness(1.06)`
    /// (hover) and `brightness(0.94)` (pressed) baked in.
    PrimaryHovHi,
    PrimaryHovLo,
    PrimaryPrsHi,
    PrimaryPrsLo,
    /// The Primary dome's rims and lights: white and black in the
    /// prototype (its lines 170-185), solved against the dome's faces they
    /// sit on, so they belong to the accent block.
    PrimaryRim,
    PrimaryRimHover,
    PrimaryRimPress,
    PrimaryLight,
    PrimaryInset,
    /// No colour: palette slot 0 at alpha 0.
    Clear,
}

/// The chrome block's length: the tokens before [`Token::Accent`].
pub const CHROME_TOKENS: usize = Token::Accent as usize;

/// The accent block's length.
pub const ACCENT_TOKENS: usize = Token::Clear as usize - CHROME_TOKENS;

/// The accent tokens a palette gives; the rest of the block is derived
/// from them and the scheme.
const PALETTE_TOKENS: usize = Token::AccentPressLo as usize - CHROME_TOKENS;

/// The first palette slot an app's own colours may use.
///
/// Slot 0, the theme's two ambient blocks and its fixed blocks
/// ([`crate::Themes::fixed_chrome`]) fit below it: room for four fixed
/// chrome blocks or many more accent ones.
pub const APP_SLOTS: u16 = 512;

const _: () = assert!(1 + CHROME_TOKENS + ACCENT_TOKENS <= APP_SLOTS as usize);

/// The tokens that are translucent, in either block; every other token
/// is opaque.
const TRANSLUCENT: &[Token] = &[
    Token::OledBorder,
    Token::Hairline,
    Token::BezelRim,
    Token::RaiseRim,
    Token::RaiseRimHover,
    Token::ShadowDrop,
    Token::ShadowLift,
    Token::PressRim,
    Token::ShadowInsetDark,
    Token::ShadowInsetLight,
    Token::FloatRim,
    Token::FloatShadowDeep,
    Token::FloatShadowTight,
    Token::Backdrop,
    Token::SuccessGlow,
    Token::SuccessSoft,
    Token::WarningGlow,
    Token::WarningSoft,
    Token::DangerGlow,
    Token::DangerSoft,
    Token::ChartGrid,
    Token::PinShadow,
    Token::HeadShadow,
    Token::RubLift,
    Token::RubShade,
    Token::RubShadeGroup,
    Token::RubShadeStrip,
    Token::RubSeam,
    Token::RubLiftSeam,
    Token::RubLiftStrip,
    Token::SmkShade,
    Token::SmkEmSheen,
    Token::SmkCrSheen,
    Token::PrimaryRim,
    Token::PrimaryRimHover,
    Token::PrimaryRimPress,
    Token::PrimaryLight,
    Token::PrimaryInset,
    Token::AccentSoft,
    Token::AccentGlow,
    Token::AccentRing,
];

impl Token {
    /// Whether the token is opaque in every scheme and palette: a record
    /// filled with it may carry the `OPAQUE` hint.
    pub const fn is_opaque(self) -> bool {
        if matches!(self, Self::Clear) {
            return false;
        }
        let mut i = 0;
        while i < TRANSLUCENT.len() {
            if TRANSLUCENT[i] as u16 == self as u16 {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether it is in the accent block.
    pub const fn is_accent(self) -> bool {
        (self as usize) >= CHROME_TOKENS && !matches!(self, Self::Clear)
    }

    /// The colour a translucent token's alpha is solved against: the
    /// Primary dome's face for its rims and lights, the background for
    /// the rest.
    pub const fn backdrop(self) -> Self {
        match self {
            Self::PrimaryRim | Self::PrimaryLight => Self::AccentHi,
            Self::PrimaryRimHover => Self::PrimaryHovHi,
            Self::PrimaryRimPress | Self::PrimaryInset => Self::PrimaryPrsHi,
            _ => Self::Bg,
        }
    }
}

/// A colour as the prototype writes it: sRGB, with a straight alpha kept
/// as a float (an 8-bit alpha would step 0.4 %, and a solved alpha is
/// often below 1 %).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Srgb {
    /// Red, green and blue, 0-255.
    pub rgb: [u8; 3],
    /// Straight alpha, 0-1.
    pub alpha: f32,
}

impl Srgb {
    /// A value not set yet: a theme left with one does not build.
    const UNSET: Self = Self {
        rgb: [0; 3],
        alpha: -1.0,
    };

    /// An opaque colour, `0xRRGGBB`.
    pub const fn hex(rgb: u32) -> Self {
        Self {
            rgb: [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8],
            alpha: 1.0,
        }
    }

    /// `rgba(r, g, b, alpha)`.
    pub const fn rgba(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        Self {
            rgb: [r, g, b],
            alpha,
        }
    }

    /// This colour at `alpha` times its own alpha: CSS's
    /// `color-mix(in srgb, c p%, transparent)`.
    pub const fn fade(self, alpha: f32) -> Self {
        Self {
            rgb: self.rgb,
            alpha: self.alpha * alpha,
        }
    }

    /// CSS's `color-mix(in srgb, self p, base)`, with both opaque: mixed
    /// in sRGB and opaque, which matches the browser exactly.
    pub const fn mix(self, p: f32, base: Self) -> Self {
        let mut rgb = [0; 3];
        let mut i = 0;
        while i < 3 {
            let v = self.rgb[i] as f32 * p + base.rgb[i] as f32 * (1.0 - p);
            rgb[i] = (v + 0.5) as u8;
            i += 1;
        }
        Self { rgb, alpha: 1.0 }
    }

    /// CSS's `filter: brightness(k)` on an opaque colour, in sRGB,
    /// clamped.
    pub const fn brightness(self, k: f32) -> Self {
        let mut rgb = [0; 3];
        let mut i = 0;
        while i < 3 {
            let v = self.rgb[i] as f32 * k + 0.5;
            rgb[i] = if v >= 255.0 { 255 } else { v as u8 };
            i += 1;
        }
        Self { rgb, alpha: 1.0 }
    }

    /// The colour, opaque, as kui-types has it (an app's clear colour).
    pub const fn color(self) -> Color {
        Color::rgb(self.rgb[0], self.rgb[1], self.rgb[2])
    }

    const fn is_opaque(self) -> bool {
        self.alpha >= 1.0
    }

    /// Its channels in linear light, by kui-types' transfer (the
    /// renderer's and the oracle's).
    fn linear(self) -> [f32; 3] {
        self.rgb.map(|c| srgb_to_linear(f32::from(c) / 255.0))
    }
}

/// Linear luminance.
fn luminance([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// The palette entry for `c` drawn over `backdrop` (opaque): opaque
/// colours convert directly; a translucent one gets the alpha that gives,
/// blended in linear light over the backdrop, the luminance the browser's
/// sRGB blend gives there. Where no alpha in (0, 1) does (the blend's
/// luminance is not between the two colours', as for a hue over a grey of
/// about its luminance), it keeps its CSS alpha.
fn entry(c: Srgb, backdrop: Srgb) -> PaletteEntry {
    let lin = c.linear();
    if c.is_opaque() {
        return PaletteEntry {
            rgba: [lin[0], lin[1], lin[2], 1.0],
        };
    }
    let a = c.alpha.clamp(0.0, 1.0);
    let css = std::array::from_fn(|i| {
        let v = a * f32::from(c.rgb[i]) + (1.0 - a) * f32::from(backdrop.rgb[i]);
        srgb_to_linear(v / 255.0)
    });
    let (yc, yb, yt) = (luminance(lin), luminance(backdrop.linear()), luminance(css));
    let solved = (yt - yb) / (yc - yb);
    let solved = if solved.is_finite() && solved > 0.0 && solved < 1.0 {
        solved
    } else {
        a
    };
    PaletteEntry {
        rgba: [lin[0] * solved, lin[1] * solved, lin[2] * solved, solved],
    }
}

/// A scheme: the chrome block's values, every chrome token's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scheme {
    /// Its name.
    pub name: &'static str,
    /// Whether it is dark. A palette has a row per kind; the built-in
    /// palettes give the dark row only, until a light scheme exists.
    pub dark: bool,
    chrome: [Srgb; CHROME_TOKENS],
}

impl Scheme {
    /// Dark Titanium, the prototype's dark scheme (lines 13-37), with the
    /// rubber and Smoked tokens (lines 1199-1259).
    pub const DARK_TITANIUM: Self = Self {
        name: "Dark Titanium",
        dark: true,
        chrome: dark_titanium(),
    };

    /// `token`'s value; `None` for an accent token or [`Token::Clear`].
    pub const fn value(&self, token: Token) -> Option<Srgb> {
        if token.is_accent() || matches!(token, Token::Clear) {
            None
        } else {
            Some(self.chrome[token as usize])
        }
    }

    /// The window's layer background: [`Token::Bg`], for its clear colour
    /// and the layer behind every segment.
    pub const fn layer_background(&self) -> Color {
        self.chrome[Token::Bg as usize].color()
    }

    /// The chrome block's palette entries, in token order, each
    /// translucent one solved against its [`Token::backdrop`].
    pub fn entries(&self) -> [PaletteEntry; CHROME_TOKENS] {
        std::array::from_fn(|i| entry(self.chrome[i], self.chrome[token_at(i).backdrop() as usize]))
    }

    /// A scheme named `name` with this one's values, to change with
    /// [`Self::with`]: an app's variant, registered with
    /// [`crate::Themes::add_scheme`].
    pub const fn derive(&self, name: &'static str) -> Self {
        Self { name, ..*self }
    }

    /// This scheme with `value` for chrome token `token`. The tokens a
    /// built-in scheme mixes from this one keep their values.
    ///
    /// # Panics
    ///
    /// When `token` is not a chrome token, or `value` breaks its opacity
    /// class ([`Token::is_opaque`]) or has an alpha outside 0-1: a
    /// `const` or `static` scheme does not build.
    #[must_use]
    pub const fn with(mut self, token: Token, value: Srgb) -> Self {
        assert!(
            !token.is_accent() && !matches!(token, Token::Clear),
            "a scheme gives the chrome tokens only"
        );
        assert!(
            value.alpha >= 0.0 && value.alpha <= 1.0 && token.is_opaque() == value.is_opaque(),
            "a value breaks its token's opacity class"
        );
        self.chrome[token as usize] = value;
        self
    }
}

/// A palette: the accent family. It holds the dark row; a light row comes
/// with the light schemes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Its name.
    pub name: &'static str,
    dark: [Srgb; PALETTE_TOKENS],
}

impl Palette {
    /// Persimmon (the prototype's lines 64-67), dark row.
    pub const PERSIMMON: Self = Self {
        name: "Persimmon",
        dark: [
            Srgb::hex(0xff_55_1a),
            Srgb::hex(0xff_71_3d),
            Srgb::hex(0xd9_3e_08),
            Srgb::rgba(255, 85, 26, 0.16),
            Srgb::rgba(255, 85, 26, 0.44),
            Srgb::rgba(255, 85, 26, 0.82),
            Srgb::hex(0x12_08_04),
        ],
    };

    /// A palette named `name` with this one's values, to change with
    /// [`Self::with`]: an app's variant, registered with
    /// [`crate::Themes::add_palette`].
    pub const fn derive(&self, name: &'static str) -> Self {
        Self { name, ..*self }
    }

    /// This palette with `value` for `token`, one of the accent tokens a
    /// palette gives ([`Token::Accent`] to [`Token::AccentInk`]); the
    /// rest of its block is derived from them.
    ///
    /// # Panics
    ///
    /// When `token` is not one a palette gives, or `value` breaks its
    /// opacity class or has an alpha outside 0-1: a `const` or `static`
    /// palette does not build.
    #[must_use]
    pub const fn with(mut self, token: Token, value: Srgb) -> Self {
        assert!(
            token.is_accent() && acc(token) < PALETTE_TOKENS,
            "a palette gives the accent family's own tokens only"
        );
        assert!(
            value.alpha >= 0.0 && value.alpha <= 1.0 && token.is_opaque() == value.is_opaque(),
            "a value breaks its token's opacity class"
        );
        self.dark[acc(token)] = value;
        self
    }

    /// The accent block's values with `scheme`: the palette's own and
    /// those derived from them and the scheme.
    pub const fn block(&self, scheme: &Scheme) -> [Srgb; ACCENT_TOKENS] {
        let row = &self.dark;
        let mut out = [Srgb::UNSET; ACCENT_TOKENS];
        let mut i = 0;
        while i < PALETTE_TOKENS {
            out[i] = row[i];
            i += 1;
        }
        let accent = row[acc(Token::Accent)];
        let hi = row[acc(Token::AccentHi)];
        let lo = row[acc(Token::AccentLo)];
        let press_lo = scheme.chrome[Token::PressLo as usize];
        out[acc(Token::AccentPressLo)] = accent.mix(0.07, press_lo);
        out[acc(Token::PrimaryHovHi)] = hi.brightness(1.06);
        out[acc(Token::PrimaryHovLo)] = lo.brightness(1.06);
        out[acc(Token::PrimaryPrsHi)] = lo.brightness(0.94);
        out[acc(Token::PrimaryPrsLo)] = accent.brightness(0.94);
        out[acc(Token::PrimaryRim)] = white(0.28);
        out[acc(Token::PrimaryRimHover)] = white(0.42);
        out[acc(Token::PrimaryRimPress)] = black(0.32);
        out[acc(Token::PrimaryLight)] = white(0.38);
        out[acc(Token::PrimaryInset)] = black(0.44);
        out
    }

    /// The accent block's palette entries with `scheme`, in token order,
    /// each translucent one solved against its [`Token::backdrop`].
    pub fn entries(&self, scheme: &Scheme) -> [PaletteEntry; ACCENT_TOKENS] {
        let block = self.block(scheme);
        std::array::from_fn(|i| {
            let backdrop = token_at(CHROME_TOKENS + i).backdrop();
            let under = if backdrop.is_accent() {
                block[acc(backdrop)]
            } else {
                scheme.chrome[backdrop as usize]
            };
            entry(block[i], under)
        })
    }
}

/// A chrome block: the first of the [`CHROME_TOKENS`] palette slots a
/// look's chrome tokens resolve from. A type of its own, so an accent
/// block cannot stand in for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChromeBlock(u16);

impl ChromeBlock {
    /// The ambient chrome block, which follows the window's scheme: slot
    /// 1 on, after slot 0 (clear).
    pub const AMBIENT: Self = Self(1);

    /// Its first slot.
    pub const fn base(self) -> u16 {
        self.0
    }

    /// The block from slot `base`.
    pub(crate) const fn at(base: u16) -> Self {
        Self(base)
    }
}

/// An accent block: the first of the [`ACCENT_TOKENS`] palette slots a
/// look's accent tokens resolve from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AccentBlock(u16);

impl AccentBlock {
    /// The ambient accent block, which follows the window's palette and
    /// scheme: after the ambient chrome block.
    pub const AMBIENT: Self = Self(ChromeBlock::AMBIENT.0 + CHROME_TOKENS as u16);

    /// Its first slot.
    pub const fn base(self) -> u16 {
        self.0
    }

    /// The block from slot `base`.
    pub(crate) const fn at(base: u16) -> Self {
        Self(base)
    }
}

/// The first slot after the ambient blocks: where fixed blocks go.
pub(crate) const FIXED_SLOTS: u16 = AccentBlock::AMBIENT.0 + ACCENT_TOKENS as u16;

/// An accent token's index in its block.
const fn acc(token: Token) -> usize {
    token as usize - CHROME_TOKENS
}

/// White at `alpha`.
const fn white(alpha: f32) -> Srgb {
    Srgb::rgba(255, 255, 255, alpha)
}

/// Black at `alpha`.
const fn black(alpha: f32) -> Srgb {
    Srgb::rgba(0, 0, 0, alpha)
}

/// The palette slot of `token` with these blocks, at full alpha;
/// [`Paint::CLEAR`] for [`Token::Clear`].
pub(crate) const fn paint(token: Token, chrome: ChromeBlock, accent: AccentBlock) -> Paint {
    match token {
        Token::Clear => Paint::CLEAR,
        _ if token.is_accent() => Paint::slot(accent.0 + (token as u16 - CHROME_TOKENS as u16)),
        _ => Paint::slot(chrome.0 + token as u16),
    }
}

/// A label's role: the size and weight its text takes from the theme, so
/// no label names a size (kui-text's `TextStyle` is what a role resolves
/// to). A switchable type scale is a later axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextRole {
    /// Running text: 13 pt, regular.
    #[default]
    Body,
    /// Code and identifiers: 12 pt monospace.
    Mono,
    /// Prices and sizes: 12 pt monospace, tabular figures.
    Numeric,
    /// Captions and table heads: 11 pt.
    Caption,
    /// Panel titles: 15 pt, semibold.
    Heading,
}

impl TextRole {
    /// Its size in points.
    pub const fn size(self) -> f32 {
        match self {
            Self::Body => 13.0,
            Self::Mono | Self::Numeric => 12.0,
            Self::Caption => 11.0,
            Self::Heading => 15.0,
        }
    }

    /// Whether it is monospace.
    pub const fn mono(self) -> bool {
        matches!(self, Self::Mono | Self::Numeric)
    }
}

/// Stops the build unless every value of a block, whose first token is
/// at index `first`, is set and in its token's opacity class.
const fn check_block(values: &[Srgb], first: usize) {
    let mut i = 0;
    while i < values.len() {
        let v = values[i];
        assert!(v.alpha >= 0.0, "a token has no value");
        assert!(
            token_at(first + i).is_opaque() == v.is_opaque(),
            "a value breaks its token's opacity class"
        );
        i += 1;
    }
}

const _: () = check_block(&Scheme::DARK_TITANIUM.chrome, 0);
const _: () = check_block(
    &Palette::PERSIMMON.block(&Scheme::DARK_TITANIUM),
    CHROME_TOKENS,
);

/// The token at index `i` of the enum (below [`Token::Clear`]): `ALL`
/// is in token order, checked below.
const fn token_at(i: usize) -> Token {
    ALL[i]
}

/// Every token but [`Token::Clear`], in order.
pub const ALL: [Token; CHROME_TOKENS + ACCENT_TOKENS] = {
    use Token as T;
    [
        T::Bg,
        T::BgEdge,
        T::Bay,
        T::Slate,
        T::Oled,
        T::OledBorder,
        T::Hairline,
        T::Seam,
        T::BezelBg,
        T::BezelRim,
        T::RaiseHi,
        T::RaiseLo,
        T::RaiseHoverHi,
        T::RaiseHoverLo,
        T::RaiseRim,
        T::RaiseRimHover,
        T::ShadowDrop,
        T::ShadowLift,
        T::PressHi,
        T::PressLo,
        T::PressRim,
        T::ShadowInsetDark,
        T::ShadowInsetLight,
        T::FloatHi,
        T::FloatLo,
        T::FloatRim,
        T::FloatShadowDeep,
        T::FloatShadowTight,
        T::Backdrop,
        T::TextStrong,
        T::Text,
        T::Muted,
        T::MutedDim,
        T::SuccessHi,
        T::Success,
        T::SuccessLo,
        T::SuccessInk,
        T::SuccessGlow,
        T::SuccessSoft,
        T::Warning,
        T::WarningGlow,
        T::WarningSoft,
        T::DangerHi,
        T::Danger,
        T::DangerLo,
        T::DangerGlow,
        T::DangerSoft,
        T::ScrollTrack,
        T::ScrollThumb,
        T::ScrollThumbHover,
        T::ChartGrid,
        T::ChartText,
        T::ChartVwap,
        T::RowBg,
        T::RowAlt,
        T::RowItm,
        T::RowHover,
        T::StickyBg,
        T::PinShadow,
        T::HeadShadow,
        T::RubFaceHi,
        T::RubFaceLo,
        T::RubLift,
        T::RubShade,
        T::RubShadeGroup,
        T::RubShadeStrip,
        T::RubSeam,
        T::RubLiftSeam,
        T::RubLiftStrip,
        T::SmkShade,
        T::SmkEmHi,
        T::SmkEmLo,
        T::SmkEmHovHi,
        T::SmkEmHovLo,
        T::SmkEmPrsHi,
        T::SmkEmPrsLo,
        T::SmkEmInk,
        T::SmkEmInkHov,
        T::SmkEmSheen,
        T::SmkCrHi,
        T::SmkCrLo,
        T::SmkCrHovHi,
        T::SmkCrHovLo,
        T::SmkCrPrsHi,
        T::SmkCrPrsLo,
        T::SmkCrInk,
        T::SmkCrInkHov,
        T::SmkCrSheen,
        T::Accent,
        T::AccentHi,
        T::AccentLo,
        T::AccentSoft,
        T::AccentGlow,
        T::AccentRing,
        T::AccentInk,
        T::AccentPressLo,
        T::PrimaryHovHi,
        T::PrimaryHovLo,
        T::PrimaryPrsHi,
        T::PrimaryPrsLo,
        T::PrimaryRim,
        T::PrimaryRimHover,
        T::PrimaryRimPress,
        T::PrimaryLight,
        T::PrimaryInset,
    ]
};

const _: () = {
    let mut i = 0;
    while i < ALL.len() {
        assert!(ALL[i] as usize == i, "ALL is in token order");
        i += 1;
    }
};

/// The dark scheme's chrome values.
const fn dark_titanium() -> [Srgb; CHROME_TOKENS] {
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
    // The float shadow's two layers (line 24); their geometry is the
    // feel's Float part, the same in both schemes.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_tokens_are_opaque_entries() {
        let s = Scheme::DARK_TITANIUM;
        let chrome = s.entries();
        let accent = Palette::PERSIMMON.entries(&s);
        for token in ALL {
            let e = if token.is_accent() {
                accent[token as usize - CHROME_TOKENS]
            } else {
                chrome[token as usize]
            };
            assert_eq!(e.rgba[3] == 1.0, token.is_opaque(), "{token:?}: {e:?}");
            assert!(
                e.rgba
                    .iter()
                    .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            );
            for c in &e.rgba[..3] {
                assert!(*c <= e.rgba[3] + 1e-6, "{token:?} is premultiplied");
            }
        }
    }

    #[test]
    fn a_translucent_white_over_the_dark_bg_solves_below_its_css_alpha() {
        // White 8 % over #14161a: the browser's sRGB blend is lighter in
        // linear light than 8 % white, so the solved alpha is about 1.3 %.
        let e = entry(Srgb::rgba(255, 255, 255, 0.08), Srgb::hex(0x14_16_1a));
        assert!((0.010..0.016).contains(&e.rgba[3]), "{e:?}");
        let e = entry(Srgb::rgba(0, 0, 0, 0.64), Srgb::hex(0x14_16_1a));
        assert!((0.60..0.75).contains(&e.rgba[3]), "{e:?}");
    }

    #[test]
    fn a_rim_is_solved_against_the_face_it_sits_on() {
        // White 28 % over Persimmon's #ff713d: the browser shows about
        // (255, 153, 115); solved against the face, the alpha is about
        // 0.18, twice what the background would give.
        let s = Scheme::DARK_TITANIUM;
        let accent = Palette::PERSIMMON.entries(&s);
        let rim = accent[Token::PrimaryRim as usize - CHROME_TOKENS].rgba[3];
        assert!((0.16..0.20).contains(&rim), "{rim}");
        let over_bg = entry(white(0.28), Srgb::hex(0x14_16_1a)).rgba[3];
        assert!(over_bg < 0.1, "the control: {over_bg}");
        // The light rim over the lighter hover face, and the dark rim
        // over the darker pressed face, solve higher still.
        let hover = accent[Token::PrimaryRimHover as usize - CHROME_TOKENS].rgba[3];
        let press = accent[Token::PrimaryRimPress as usize - CHROME_TOKENS].rgba[3];
        assert!((0.27..0.33).contains(&hover), "{hover}");
        assert!((0.52..0.60).contains(&press), "{press}");
        // The catch-light over the idle face (0.26; over the background it
        // would be 0.15), and the pressed inset over the pressed face
        // (0.71; over the background 0.53).
        let light = accent[Token::PrimaryLight as usize - CHROME_TOKENS].rgba[3];
        let inset = accent[Token::PrimaryInset as usize - CHROME_TOKENS].rgba[3];
        assert!((0.24..0.28).contains(&light), "{light}");
        assert!((0.68..0.73).contains(&inset), "{inset}");
    }

    #[test]
    fn a_blend_no_alpha_can_match_keeps_its_css_alpha() {
        // A green at 50 % over magenta: the channels cross, so the sRGB
        // blend (luminance 0.152) is darker than both (0.413 and 0.285),
        // and no alpha in (0, 1) matches it.
        let e = entry(Srgb::rgba(0, 200, 0, 0.5), Srgb::hex(0xff_00_ff));
        assert!((e.rgba[3] - 0.5).abs() < 1e-6, "{e:?}");
        // The control: a yellow at 20 % over a light grey has an answer,
        // and it is not the CSS alpha.
        let solved = entry(Srgb::rgba(255, 220, 0, 0.2), Srgb::hex(0xe0_e0_e0));
        assert!((solved.rgba[3] - 0.2).abs() > 0.1, "{solved:?}");
    }

    #[test]
    fn mixes_match_the_prototype() {
        // color-mix(in srgb, #1f222a 82%, #14161a) = (29, 32, 39).
        let s = Scheme::DARK_TITANIUM;
        assert_eq!(s.value(Token::RubFaceHi).unwrap().rgb, [29, 32, 39]);
        // brightness(1.06) of #ff713d = (255, 120, 65).
        let block = Palette::PERSIMMON.block(&s);
        let hov = block[Token::PrimaryHovHi as usize - CHROME_TOKENS];
        assert_eq!(hov.rgb, [255, 120, 65]);
    }

    #[test]
    fn tokens_resolve_into_their_blocks() {
        let (c, a) = (ChromeBlock::AMBIENT, AccentBlock::AMBIENT);
        assert_eq!(paint(Token::Bg, c, a), Paint::slot(1));
        assert_eq!(
            paint(Token::Accent, c, a),
            Paint::slot(1 + CHROME_TOKENS as u16)
        );
        assert_eq!(paint(Token::Clear, c, a), Paint::CLEAR);
        assert!(Token::Accent.is_accent() && Token::PrimaryInset.is_accent());
        assert!(!Token::RubLift.is_accent() && Token::RubLift.backdrop() == Token::Bg);
        assert!(!Token::Clear.is_opaque() && !Token::Clear.is_accent());
    }
}
