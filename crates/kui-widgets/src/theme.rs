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
//! Named schemes and palettes live in their own theme crates (such as
//! `kui-theme-rubber` and `kui-theme-trough`) and construct [`Scheme`] and
//! [`Palette`] through [`Scheme::new`] and [`Palette::new`].
//!
//! **Blend space.** KUI blends in linear light and a browser blends CSS
//! colours in sRGB, so a translucent token's alpha is solved against the
//! colour it is drawn over ([`Token::backdrop`]: the background, or the
//! face a rim or light sits on) to give the same luminance there; one
//! alpha cannot match every backdrop. A `color-mix` over an opaque colour
//! is mixed in sRGB and baked opaque, which is exact.

use kui_records::{Paint, PaletteEntry};
use kui_types::{Color, srgb_to_linear, srgb8_to_linear};

use kui_core::node::CatalogId;

use crate::catalog::Catalog;
use crate::feel::Finish;

/// A colour role and state: what a widget draws with, resolved through
/// its [`crate::Look`]'s blocks to a palette slot.
///
/// The tokens before [`Token::Accent`] are the chrome block's, given by a
/// [`Scheme`]; the rest are the accent block's, given by a [`Palette`]
/// with the scheme. [`Token::Clear`] is no colour: palette slot 0 at
/// alpha 0.
///
/// Each token has an opacity class ([`Token::is_opaque`]), fixed here: a
/// scheme or palette whose value breaks it does not build (checked at compile
/// time by [`Scheme::new`] and [`Palette::new`]), so a record marked opaque
/// stays opaque after any switch.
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
    /// A chart's average line.
    ChartMean,
    RowBg,
    RowAlt,
    /// A tinted row (a row set apart by a rule the table applies).
    RowTint,
    RowHover,
    StickyBg,
    PinShadow,
    HeadShadow,
    // Elevated key shading and seams.
    KeyFaceHi,
    KeyFaceLo,
    KeyLift,
    KeyShade,
    KeyShadeGroup,
    KeyShadeStrip,
    KeySeam,
    KeyLiftSeam,
    KeyLiftStrip,
    // Tinted semantic finishes (positive / negative / warning).
    TintShade,
    PositiveHi,
    PositiveLo,
    PositiveHoverHi,
    PositiveHoverLo,
    PositivePressHi,
    PositivePressLo,
    PositiveInk,
    PositiveInkHover,
    PositiveSheen,
    NegativeHi,
    NegativeLo,
    NegativeHoverHi,
    NegativeHoverLo,
    NegativePressHi,
    NegativePressLo,
    NegativeInk,
    NegativeInkHover,
    NegativeSheen,
    WarningHi,
    WarningLo,
    WarningHoverHi,
    WarningHoverLo,
    WarningPressHi,
    WarningPressLo,
    WarningInk,
    WarningInkHover,
    WarningSheen,
    // The accent block.
    Accent,
    AccentHi,
    AccentLo,
    AccentSoft,
    AccentGlow,
    AccentRing,
    AccentInk,
    /// `Accent` 7 % over `PressLo`: the selected half-row's end (derived
    /// from the active [`Scheme`]'s [`Token::PressLo`] when left [`Srgb::UNSET`]).
    AccentPressLo,
    /// The Primary control's hover and pressed face stops.
    PrimaryHovHi,
    PrimaryHovLo,
    PrimaryPrsHi,
    PrimaryPrsLo,
    /// The Primary control's rims and lights, solved against the Primary
    /// faces they sit on.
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

/// The first palette slot an app's own colours may use.
///
/// Slot 0, the theme's two ambient blocks, room kept for its catalogs'
/// colours (256) and its fixed blocks ([`crate::Themes::fixed_chrome`])
/// fit below it: with no catalog colours, room for nine fixed chrome
/// blocks or 53 accent ones. The palette fade mirror reserves as many
/// slots ([`kui_core::anim::PALETTE_FADE_SLOTS`]), so a theme's fade never
/// grows it.
pub const APP_SLOTS: u16 = 1_024;

const _: () = assert!(1 + CHROME_TOKENS + ACCENT_TOKENS <= APP_SLOTS as usize);
const _: () = assert!(APP_SLOTS == kui_core::anim::PALETTE_FADE_SLOTS);

/// The most catalog colours a window's palette will hold, right after its
/// ambient accent block and before its fixed blocks: room kept for them
/// below [`APP_SLOTS`].
pub(crate) const EXTENSION_SLOTS: u16 = 256;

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
    Token::KeyLift,
    Token::KeyShade,
    Token::KeyShadeGroup,
    Token::KeyShadeStrip,
    Token::KeySeam,
    Token::KeyLiftSeam,
    Token::KeyLiftStrip,
    Token::TintShade,
    Token::PositiveSheen,
    Token::NegativeSheen,
    Token::WarningSheen,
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
    #[must_use]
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
    #[must_use]
    pub const fn is_accent(self) -> bool {
        (self as usize) >= CHROME_TOKENS && !matches!(self, Self::Clear)
    }

    /// The colour a translucent token's alpha is solved against: the
    /// Primary dome's face for its rims and lights, the background for
    /// the rest.
    #[must_use]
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
    pub const UNSET: Self = Self {
        rgb: [0; 3],
        alpha: -1.0,
    };

    /// An opaque colour, `0xRRGGBB`.
    #[must_use]
    pub const fn hex(rgb: u32) -> Self {
        Self {
            rgb: [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8],
            alpha: 1.0,
        }
    }

    /// `rgba(r, g, b, alpha)`.
    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        Self {
            rgb: [r, g, b],
            alpha,
        }
    }

    /// White (`rgb(255, 255, 255)`) at straight `alpha`.
    #[must_use]
    pub const fn white(alpha: f32) -> Self {
        Self {
            rgb: [255, 255, 255],
            alpha,
        }
    }

    /// Black (`rgb(0, 0, 0)`) at straight `alpha`.
    #[must_use]
    pub const fn black(alpha: f32) -> Self {
        Self {
            rgb: [0, 0, 0],
            alpha,
        }
    }

    /// This colour at `alpha` times its own alpha: CSS's
    /// `color-mix(in srgb, c p%, transparent)`.
    #[must_use]
    pub const fn fade(self, alpha: f32) -> Self {
        Self {
            rgb: self.rgb,
            alpha: self.alpha * alpha,
        }
    }

    /// CSS's `color-mix(in srgb, self p, base)`, with both opaque: mixed
    /// in sRGB and opaque, which matches the browser exactly.
    #[must_use]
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
    #[must_use]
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
    #[must_use]
    pub const fn color(self) -> Color {
        Color::rgb(self.rgb[0], self.rgb[1], self.rgb[2])
    }

    const fn is_opaque(self) -> bool {
        self.alpha >= 1.0
    }

    /// Its channels in linear light, by kui-types' byte table (the
    /// palette's, the clear colour's and the oracle's).
    fn linear(self) -> [f32; 3] {
        self.rgb.map(srgb8_to_linear)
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
    /// Whether it is dark (`true`) or light (`false`). A [`Palette`] selects
    /// its dark or light row from this polarity.
    dark: bool,
    chrome: [Srgb; CHROME_TOKENS],
    /// Its values for catalogs' colours ([`Self::with_catalog`]).
    catalogs: [Option<&'static CatalogColours>; SCHEME_CATALOGS],
}

impl Scheme {
    /// Construct a scheme from a complete chrome token table, checking at
    /// compile time that every token is set and matches its opacity class
    /// ([`Token::is_opaque`]).
    ///
    /// # Panics
    ///
    /// When any entry is unset or breaks its token's opacity class.
    #[must_use]
    pub const fn new(name: &'static str, dark: bool, chrome: [Srgb; CHROME_TOKENS]) -> Self {
        check_block(&chrome, 0);
        Self {
            name,
            dark,
            chrome,
            catalogs: [None; SCHEME_CATALOGS],
        }
    }

    /// This scheme with `values` for one catalog's colours
    /// ([`crate::catalog::Catalog::with_colours`]); a colour it gives no
    /// value takes its root's token or its mix.
    ///
    /// The window finds the values by the catalog's address: `values` must
    /// name the same `static` the window registers. Values for another
    /// catalog value with the same id are ignored (a debug build says so
    /// at install).
    ///
    /// # Panics
    ///
    /// When the scheme already holds values for that catalog, or for
    /// [`SCHEME_CATALOGS`] catalogs: a `const` or `static` scheme does not
    /// build.
    ///
    /// ```compile_fail,E0080
    /// # use kui_core::node::CatalogId;
    /// # use kui_widgets::catalog::Catalog;
    /// # use kui_widgets::theme::{CatalogColours, ColourSpec, Scheme, Srgb, Token};
    /// # static COLOURS: [ColourSpec; 1] = [ColourSpec::token("line", Token::Accent)];
    /// # static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// # static DARK: CatalogColours = CatalogColours::new(&CHART, &[None]);
    /// // The same catalog's values twice.
    /// static S: Scheme = kui_widgets::probe::SCHEME.with_catalog(&DARK).with_catalog(&DARK);
    /// ```
    ///
    /// ```compile_fail,E0080
    /// # use kui_core::node::CatalogId;
    /// # use kui_widgets::catalog::Catalog;
    /// # use kui_widgets::theme::{CatalogColours, ColourSpec, Scheme, Srgb, Token};
    /// # static COLOURS: [ColourSpec; 1] = [ColourSpec::token("line", Token::Accent)];
    /// # macro_rules! catalogs {
    /// #     ($($c:ident $v:ident $id:literal),*) => {$(
    /// #         static $c: Catalog = Catalog::new(CatalogId::app($id), "c", &[], &[]).with_colours(&COLOURS);
    /// #         static $v: CatalogColours = CatalogColours::new(&$c, &[None]);
    /// #     )*};
    /// # }
    /// # catalogs!(C1 V1 1, C2 V2 2, C3 V3 3, C4 V4 4, C5 V5 5, C6 V6 6, C7 V7 7, C8 V8 8, C9 V9 9);
    /// // Nine catalogs' values.
    /// static S: Scheme = kui_widgets::probe::SCHEME
    ///     .with_catalog(&V1).with_catalog(&V2).with_catalog(&V3)
    ///     .with_catalog(&V4).with_catalog(&V5).with_catalog(&V6)
    ///     .with_catalog(&V7).with_catalog(&V8).with_catalog(&V9);
    /// ```
    #[must_use]
    pub const fn with_catalog(mut self, values: &'static CatalogColours) -> Self {
        let id = values.catalog.id().get();
        let mut i = 0;
        while i < SCHEME_CATALOGS {
            match self.catalogs[i] {
                Some(held) => assert!(
                    held.catalog.id().get() != id,
                    "a scheme holds one catalog's values once"
                ),
                None => {
                    self.catalogs[i] = Some(values);
                    return self;
                }
            }
            i += 1;
        }
        panic!("a scheme holds values for at most 8 catalogs")
    }

    /// Its values for catalog `catalog` (the same static), if it holds any.
    pub(crate) fn catalog_values(&self, catalog: &Catalog) -> Option<&'static CatalogColours> {
        self.catalogs
            .iter()
            .flatten()
            .copied()
            .find(|values| std::ptr::eq(values.catalog, catalog))
    }

    /// Its catalogs' values, in the order given.
    pub(crate) fn catalogs(&self) -> impl Iterator<Item = &'static CatalogColours> + '_ {
        self.catalogs.iter().flatten().copied()
    }

    /// Whether this scheme is dark (`true`) or light (`false`).
    #[must_use]
    pub const fn is_dark(&self) -> bool {
        self.dark
    }

    /// This scheme with dark/light polarity set to `dark`.
    #[must_use]
    pub const fn with_dark(mut self, dark: bool) -> Self {
        self.dark = dark;
        self
    }

    /// `token`'s value; `None` for an accent token or [`Token::Clear`].
    #[must_use]
    pub const fn value(&self, token: Token) -> Option<Srgb> {
        if token.is_accent() || matches!(token, Token::Clear) {
            None
        } else {
            Some(self.chrome[token as usize])
        }
    }

    /// The window's layer background: [`Token::Bg`], for its clear colour
    /// and the layer behind every segment.
    #[must_use]
    pub const fn layer_background(&self) -> Color {
        self.chrome[Token::Bg as usize].color()
    }

    /// The chrome block's palette entries, in token order, each
    /// translucent one solved against its [`Token::backdrop`].
    #[must_use]
    pub fn entries(&self) -> [PaletteEntry; CHROME_TOKENS] {
        std::array::from_fn(|i| entry(self.chrome[i], self.chrome[token_at(i).backdrop() as usize]))
    }

    /// A scheme named `name` with this one's values, to change with
    /// [`Self::with`]: an app's variant, registered with
    /// [`crate::Themes::add_scheme`].
    #[must_use]
    pub const fn derive(&self, name: &'static str) -> Self {
        Self { name, ..*self }
    }

    /// This scheme with `value` for chrome token `token`. Other tokens
    /// mixed from this one at construction time keep their existing values.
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

/// A palette: the accent token block, holding separate dark and light rows
/// selected by [`Scheme::is_dark`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Its name.
    pub name: &'static str,
    dark: [Srgb; ACCENT_TOKENS],
    light: [Srgb; ACCENT_TOKENS],
}

impl Palette {
    /// Construct a palette from complete dark and light accent token tables
    /// (`Accent` through `PrimaryInset`), checking at compile time that every
    /// token is set (except [`Token::AccentPressLo`], which may be left
    /// [`Srgb::UNSET`] to mix `Accent` 7 % over the active [`Scheme`]'s
    /// [`Token::PressLo`]) and matches its opacity class.
    ///
    /// # Panics
    ///
    /// When any entry is unset (other than [`Token::AccentPressLo`]) or breaks
    /// its token's opacity class.
    #[must_use]
    pub const fn new(
        name: &'static str,
        dark: [Srgb; ACCENT_TOKENS],
        light: [Srgb; ACCENT_TOKENS],
    ) -> Self {
        check_accent_block(&dark);
        check_accent_block(&light);
        Self { name, dark, light }
    }

    /// A palette named `name` with this one's values, to change with
    /// [`Self::with`], [`Self::with_dark`], or [`Self::with_light`]: an app's
    /// variant, registered with [`crate::Themes::add_palette`].
    #[must_use]
    pub const fn derive(&self, name: &'static str) -> Self {
        Self { name, ..*self }
    }

    /// This palette with `value` for accent token `token` on both its dark
    /// and light rows.
    ///
    /// Other accent tokens derived at construction time (such as
    /// `PrimaryHov*`, `PrimaryPrs*`, and rims) keep their existing values;
    /// only [`Token::AccentPressLo`] continues to derive from [`Token::Accent`]
    /// and the active scheme's [`Token::PressLo`] when left [`Srgb::UNSET`].
    /// To build a full brand palette whose Primary hover and pressed faces
    /// derive from the new hue, assemble rows with a theme crate's
    /// `accent_row` helper and [`Palette::new`]; use [`Self::with_dark`] or
    /// [`Self::with_light`] to override one polarity row alone.
    ///
    /// # Panics
    ///
    /// When `token` is not an accent token, or `value` breaks its opacity
    /// class or has an alpha outside 0-1: a `const` or `static` palette does
    /// not build.
    #[must_use]
    pub const fn with(mut self, token: Token, value: Srgb) -> Self {
        check_accent_override(token, value);
        let idx = acc(token);
        self.dark[idx] = value;
        self.light[idx] = value;
        self
    }

    /// This palette with `value` for accent token `token` on its dark row.
    ///
    /// # Panics
    ///
    /// When `token` is not an accent token, or `value` breaks its opacity
    /// class or has an alpha outside 0-1.
    #[must_use]
    pub const fn with_dark(mut self, token: Token, value: Srgb) -> Self {
        check_accent_override(token, value);
        self.dark[acc(token)] = value;
        self
    }

    /// This palette with `value` for accent token `token` on its light row.
    ///
    /// # Panics
    ///
    /// When `token` is not an accent token, or `value` breaks its opacity
    /// class or has an alpha outside 0-1.
    #[must_use]
    pub const fn with_light(mut self, token: Token, value: Srgb) -> Self {
        check_accent_override(token, value);
        self.light[acc(token)] = value;
        self
    }

    /// The accent block's values with `scheme`: selects the dark or light row
    /// by [`Scheme::is_dark`] and derives [`Token::AccentPressLo`] from
    /// `scheme`'s [`Token::PressLo`] when that slot is [`Srgb::UNSET`].
    #[must_use]
    pub const fn block(&self, scheme: &Scheme) -> [Srgb; ACCENT_TOKENS] {
        let mut out = if scheme.is_dark() {
            self.dark
        } else {
            self.light
        };
        if out[acc(Token::AccentPressLo)].alpha < 0.0 {
            let accent = out[acc(Token::Accent)];
            let press_lo = scheme.chrome[Token::PressLo as usize];
            out[acc(Token::AccentPressLo)] = accent.mix(0.07, press_lo);
        }
        out
    }

    /// The accent block's palette entries with `scheme`, in token order,
    /// each translucent one solved against its [`Token::backdrop`].
    #[must_use]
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
    #[must_use]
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
    #[must_use]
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

// Four fixed chrome blocks still fit beside a full extension.
const _: () = assert!(
    FIXED_SLOTS as usize + EXTENSION_SLOTS as usize + 4 * CHROME_TOKENS <= APP_SLOTS as usize
);

/// An accent token's index in its block.
const fn acc(token: Token) -> usize {
    token as usize - CHROME_TOKENS
}

/// Validates a single accent token override for [`Palette::with*`].
const fn check_accent_override(token: Token, value: Srgb) {
    assert!(token.is_accent(), "a palette gives the accent tokens only");
    assert!(
        value.alpha >= 0.0 && value.alpha <= 1.0 && token.is_opaque() == value.is_opaque(),
        "a value breaks its token's opacity class"
    );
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

/// Semantic ink and face tone shared by table cells, readout figures, and
/// chips (MT-D6 §7, MT-D3 §3.11).
///
/// - A toned element's face reads `recipe(part, tone.finish())`; when its
///   finish is not [`Finish::Neutral`], a chip takes the ink returned by
///   [`crate::paint_part`].
/// - Every other ink (Plain and Muted chips, table cells, readout figures,
///   overflow marks, and faceless elements) reads [`Self::ink`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Tone {
    /// Default body ink (`Token::Text`), neutral face.
    #[default]
    Plain,
    /// Positive / success / done ink (`Token::Success`), positive face.
    Positive,
    /// Negative / error / refused ink (`Token::Danger`), negative face.
    Negative,
    /// Warning / caution / stale ink (`Token::Warning`), warning face.
    Warning,
    /// Secondary / muted ink (`Token::Muted`), neutral face.
    Muted,
    /// Accent / highlighted ink (`Token::Accent`), primary face.
    Accent,
}

impl Tone {
    /// Every tone, in discriminant order.
    pub const ALL: [Self; 6] = [
        Self::Plain,
        Self::Positive,
        Self::Negative,
        Self::Warning,
        Self::Muted,
        Self::Accent,
    ];

    /// The ink token for faceless elements and neutral-face chips.
    #[must_use]
    pub const fn ink(self) -> Token {
        match self {
            Self::Plain => Token::Text,
            Self::Positive => Token::Success,
            Self::Negative => Token::Danger,
            Self::Warning => Token::Warning,
            Self::Muted => Token::Muted,
            Self::Accent => Token::Accent,
        }
    }

    /// The recipe finish column for a toned element's face.
    #[must_use]
    pub const fn finish(self) -> Finish {
        match self {
            Self::Plain | Self::Muted => Finish::Neutral,
            Self::Positive => Finish::Positive,
            Self::Negative => Finish::Negative,
            Self::Warning => Finish::Warning,
            Self::Accent => Finish::Primary,
        }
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
    /// Figures and amounts: 12 pt monospace, tabular figures.
    Numeric,
    /// Captions and table heads: 11 pt.
    Caption,
    /// Panel titles: 15 pt, semibold.
    Heading,
}

impl TextRole {
    /// Its size in points.
    #[must_use]
    pub const fn size(self) -> f32 {
        match self {
            Self::Body => 13.0,
            Self::Mono | Self::Numeric => 12.0,
            Self::Caption => 11.0,
            Self::Heading => 15.0,
        }
    }

    /// Whether it is monospace.
    #[must_use]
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
        assert!(v.alpha >= 0.0 && v.alpha <= 1.0, "a token has no value");
        assert!(
            token_at(first + i).is_opaque() == v.is_opaque(),
            "a value breaks its token's opacity class"
        );
        i += 1;
    }
}

/// Stops the build unless every accent token in `values` is set (except
/// [`Token::AccentPressLo`], which may be left [`Srgb::UNSET`] to derive from
/// the active scheme) and in its token's opacity class.
const fn check_accent_block(values: &[Srgb; ACCENT_TOKENS]) {
    let mut i = 0;
    while i < values.len() {
        let v = values[i];
        if i == acc(Token::AccentPressLo) && v.alpha < 0.0 {
            i += 1;
            continue;
        }
        assert!(v.alpha >= 0.0 && v.alpha <= 1.0, "a token has no value");
        assert!(
            token_at(CHROME_TOKENS + i).is_opaque() == v.is_opaque(),
            "a value breaks its token's opacity class"
        );
        i += 1;
    }
}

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
        T::ChartMean,
        T::RowBg,
        T::RowAlt,
        T::RowTint,
        T::RowHover,
        T::StickyBg,
        T::PinShadow,
        T::HeadShadow,
        T::KeyFaceHi,
        T::KeyFaceLo,
        T::KeyLift,
        T::KeyShade,
        T::KeyShadeGroup,
        T::KeyShadeStrip,
        T::KeySeam,
        T::KeyLiftSeam,
        T::KeyLiftStrip,
        T::TintShade,
        T::PositiveHi,
        T::PositiveLo,
        T::PositiveHoverHi,
        T::PositiveHoverLo,
        T::PositivePressHi,
        T::PositivePressLo,
        T::PositiveInk,
        T::PositiveInkHover,
        T::PositiveSheen,
        T::NegativeHi,
        T::NegativeLo,
        T::NegativeHoverHi,
        T::NegativeHoverLo,
        T::NegativePressHi,
        T::NegativePressLo,
        T::NegativeInk,
        T::NegativeInkHover,
        T::NegativeSheen,
        T::WarningHi,
        T::WarningLo,
        T::WarningHoverHi,
        T::WarningHoverLo,
        T::WarningPressHi,
        T::WarningPressLo,
        T::WarningInk,
        T::WarningInkHover,
        T::WarningSheen,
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

/// The palette entry of `value` given for `token` under `scheme` and
/// `palette`: solved as the scheme and palette solve the token's own value,
/// against its [`Token::backdrop`].
pub(crate) fn solve_for(
    token: Token,
    value: Srgb,
    scheme: &Scheme,
    palette: &Palette,
) -> PaletteEntry {
    if value.is_opaque() {
        return entry(value, value);
    }
    let backdrop = token.backdrop();
    let under = if backdrop.is_accent() {
        palette.block(scheme)[acc(backdrop)]
    } else {
        scheme.chrome[backdrop as usize]
    };
    entry(value, under)
}

/// The palette entry of opaque `value` (a mix's value is opaque).
pub(crate) fn opaque_entry(value: Srgb) -> PaletteEntry {
    debug_assert!(value.is_opaque(), "a mix's value is opaque");
    entry(value, value)
}

/// `of` at `percent` over `with` (both opaque), in linear light: what the
/// GPU draws for `of` at palette alpha `alpha8(percent)` over `with`.
#[must_use]
pub(crate) fn mix(of: PaletteEntry, percent: u8, with: PaletteEntry) -> PaletteEntry {
    let a = f32::from(alpha8(percent)) / 255.0;
    let [r, g, b, _]: [f32; 4] = std::array::from_fn(|i| a * of.rgba[i] + (1.0 - a) * with.rgba[i]);
    PaletteEntry {
        rgba: [r, g, b, 1.0],
    }
}

/// How many catalogs' values a scheme holds ([`Scheme::with_catalog`]).
pub const SCHEME_CATALOGS: usize = 8;

/// A mix operand ([`ColourSpec::mixed`]): a core token, or a root colour of
/// the same catalog by its local index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ref {
    /// A core token: its value in the window's scheme and palette.
    Token(Token),
    /// The catalog's colour at this local index, a root.
    Local(u8),
}

/// What a catalog colour is when a scheme gives it no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    /// Its token's value.
    Root(Token),
    /// `of` at `percent` over `with`, in linear light.
    Mix { of: Ref, with: Ref, percent: u8 },
}

/// One colour a catalog declares ([`crate::catalog::Catalog::with_colours`]).
///
/// A root takes a core token's value when a scheme gives it none; a mix
/// blends two opaque operands. A root never names another colour and a
/// mix never names a mix, so values resolve in two passes whatever the
/// order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColourSpec {
    name: &'static str,
    rule: Rule,
}

impl ColourSpec {
    /// A root named `name`: `token`'s value when a scheme gives none. A
    /// scheme's value for it keeps the token's opacity class.
    ///
    /// # Panics
    ///
    /// For [`Token::Clear`]: a `const` or `static` catalog does not build.
    #[must_use]
    pub const fn token(name: &'static str, token: Token) -> Self {
        assert!(
            !matches!(token, Token::Clear),
            "a colour's token is not Clear"
        );
        Self {
            name,
            rule: Rule::Root(token),
        }
    }

    /// A mix named `name`: `of` at `percent` % over `with`, in linear
    /// light, as the GPU draws `of` at alpha `percent` % of 255 (rounded)
    /// over `with`. A scheme may give it a value of its own (opaque).
    ///
    /// ```compile_fail,E0080
    /// use kui_widgets::theme::{ColourSpec, Ref, Token};
    /// // A translucent token operand: a mix is opaque, its operands too.
    /// static SOFT: ColourSpec = ColourSpec::mixed("soft", Ref::Token(Token::AccentSoft), 24, Ref::Token(Token::Bg));
    /// ```
    ///
    /// ```compile_fail,E0080
    /// use kui_widgets::theme::{ColourSpec, Ref, Token};
    /// // A percent above 100.
    /// static SOFT: ColourSpec = ColourSpec::mixed("soft", Ref::Token(Token::Accent), 101, Ref::Token(Token::Bg));
    /// ```
    ///
    /// # Panics
    ///
    /// When `percent` is above 100 or a token operand is translucent
    /// ([`Token::is_opaque`]); a `Local` operand is checked by
    /// [`crate::catalog::Catalog::with_colours`].
    #[must_use]
    pub const fn mixed(name: &'static str, of: Ref, percent: u8, with: Ref) -> Self {
        assert!(percent <= 100, "a mix's percent is 0-100");
        assert!(
            ref_token_opaque(of) && ref_token_opaque(with),
            "a mix's token operands are opaque"
        );
        Self {
            name,
            rule: Rule::Mix { of, with, percent },
        }
    }

    /// Its name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// What it is when a scheme gives it no value.
    pub(crate) const fn rule(&self) -> Rule {
        self.rule
    }

    /// Whether it falls back to an accent token of its own (a root's, or a
    /// mix's token operand): a palette switch then changes it. A mix's
    /// local operand is not followed, as its root is in the same catalog
    /// and answers for itself: ask this of a whole catalog.
    /// [`Colour::reaches_accent`] answers for one colour.
    pub(crate) const fn reaches_accent(&self) -> bool {
        match self.rule {
            Rule::Root(token) => token.is_accent(),
            Rule::Mix { of, with, .. } => ref_is_accent(of) || ref_is_accent(with),
        }
    }

    /// Whether its values are opaque: a mix's always, a root's as its
    /// token's.
    pub(crate) const fn is_opaque(&self) -> bool {
        match self.rule {
            Rule::Root(token) => token.is_opaque(),
            Rule::Mix { .. } => true,
        }
    }
}

/// Whether `r` is an accent token.
const fn ref_is_accent(r: Ref) -> bool {
    matches!(r, Ref::Token(token) if token.is_accent())
}

/// Whether `r` is a `Local`, or an opaque token.
const fn ref_token_opaque(r: Ref) -> bool {
    match r {
        Ref::Token(token) => token.is_opaque(),
        Ref::Local(_) => true,
    }
}

/// A mix's percent as a palette alpha: `round(percent * 255 / 100)`. One
/// function for the mix and the fallback, so the two agree exactly.
#[must_use]
pub(crate) const fn alpha8(percent: u8) -> u8 {
    ((percent as u32 * 255 + 50) / 100) as u8
}

/// One catalog colour, its fallback resolved when the handle is made
/// ([`crate::catalog::Catalog::colour`]).
///
/// Where a look does not draw it from the window's extension (a fixed
/// chrome, a sealed look, or a fixed accent for a colour that reaches an
/// accent token), it draws `token` at `alpha`. 6 bytes, no pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colour {
    catalog: CatalogId,
    local: u8,
    alpha: u8,
    /// Whether the window's palette reaches it: its root's token, or a
    /// mix's operand (a token, or the local root it names), is an accent
    /// token. In the byte `token`'s alignment leaves.
    reaches_accent: bool,
    token: Token,
}

impl Colour {
    pub(crate) const fn new(
        catalog: CatalogId,
        local: u8,
        token: Token,
        alpha: u8,
        reaches_accent: bool,
    ) -> Self {
        Self {
            catalog,
            local,
            alpha,
            reaches_accent,
            token,
        }
    }

    /// Whether the window's palette reaches it, a mix's local operand
    /// followed to its root ([`ColourSpec::reaches_accent`] does not follow
    /// it): a look with a fixed
    /// accent block cannot draw it from the window's extension slot.
    pub(crate) const fn reaches_accent(self) -> bool {
        self.reaches_accent
    }

    /// Its catalog.
    #[must_use]
    pub const fn catalog(self) -> CatalogId {
        self.catalog
    }

    /// Its local index in its catalog.
    #[must_use]
    pub const fn local(self) -> u8 {
        self.local
    }

    /// The token it draws where a look takes its fallback (no extension
    /// holds it, or it reaches the accent under a fixed one): a root's own, a
    /// mix's `of` operand's root token.
    #[must_use]
    pub const fn token(self) -> Token {
        self.token
    }

    /// The alpha it draws that token at: 255 for a root, a mix's percent
    /// of 255 (rounded) for a mix.
    #[must_use]
    pub const fn alpha(self) -> u8 {
        self.alpha
    }
}

/// A scheme's values for one catalog's colours, by local index; `None`
/// takes the root's token or the mix ([`Scheme::with_catalog`]).
///
/// The catalog is the same `static` the window registers: the window finds
/// the values by its address.
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::catalog::Catalog;
/// use kui_widgets::theme::{CatalogColours, ColourSpec, Srgb, Token};
/// static COLOURS: [ColourSpec; 2] = [
///     ColourSpec::token("line", Token::Accent),
///     ColourSpec::token("grid", Token::ChartGrid),
/// ];
/// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
/// static DARK: CatalogColours = CatalogColours::new(&CHART, &[Some(Srgb::hex(0x336699)), None]);
/// assert_eq!(DARK.values().len(), 2);
/// ```
///
/// Each value is checked when the constant is built:
///
/// ```compile_fail,E0080
/// # use kui_core::node::CatalogId;
/// # use kui_widgets::catalog::Catalog;
/// # use kui_widgets::theme::{CatalogColours, ColourSpec, Srgb, Token};
/// # static COLOURS: [ColourSpec; 2] = [
/// #     ColourSpec::token("line", Token::Accent),
/// #     ColourSpec::token("grid", Token::ChartGrid),
/// # ];
/// # static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
/// // One value short.
/// static DARK: CatalogColours = CatalogColours::new(&CHART, &[Some(Srgb::hex(0x336699))]);
/// ```
///
/// ```compile_fail,E0080
/// # use kui_core::node::CatalogId;
/// # use kui_widgets::catalog::Catalog;
/// # use kui_widgets::theme::{CatalogColours, ColourSpec, Srgb, Token};
/// # static COLOURS: [ColourSpec; 2] = [
/// #     ColourSpec::token("line", Token::Accent),
/// #     ColourSpec::token("grid", Token::ChartGrid),
/// # ];
/// # static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
/// // An opaque value for a translucent root.
/// static DARK: CatalogColours = CatalogColours::new(&CHART, &[None, Some(Srgb::hex(0x336699))]);
/// ```
///
/// ```compile_fail,E0080
/// # use kui_core::node::CatalogId;
/// # use kui_widgets::catalog::Catalog;
/// # use kui_widgets::theme::{CatalogColours, ColourSpec, Srgb, Token};
/// # static COLOURS: [ColourSpec; 2] = [
/// #     ColourSpec::token("line", Token::Accent),
/// #     ColourSpec::token("grid", Token::ChartGrid),
/// # ];
/// # static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
/// // An alpha above 1, for the opaque root.
/// static DARK: CatalogColours = CatalogColours::new(&CHART, &[Some(Srgb::rgba(1, 2, 3, 1.5)), None]);
/// ```
#[derive(Clone, Copy)]
pub struct CatalogColours {
    catalog: &'static Catalog,
    values: &'static [Option<Srgb>],
}

impl CatalogColours {
    /// `values` for `catalog`'s colours, one per colour by local index.
    ///
    /// # Panics
    ///
    /// When `values` is not one per colour, a value's alpha is outside
    /// 0-1, or a value breaks its colour's opacity class (a root's token's;
    /// a mix's is opaque): a `const` or `static` does not build.
    #[must_use]
    pub const fn new(catalog: &'static Catalog, values: &'static [Option<Srgb>]) -> Self {
        let specs = catalog.colours();
        assert!(
            values.len() == specs.len(),
            "a catalog's values are one per colour, by local index"
        );
        let mut i = 0;
        while i < values.len() {
            if let Some(v) = values[i] {
                assert!(v.alpha >= 0.0 && v.alpha <= 1.0, "a value's alpha is 0-1");
                assert!(
                    v.is_opaque() == specs[i].is_opaque(),
                    "a value breaks its colour's opacity class"
                );
            }
            i += 1;
        }
        Self { catalog, values }
    }

    /// Its catalog.
    #[must_use]
    pub const fn catalog(&self) -> &'static Catalog {
        self.catalog
    }

    /// Its values, by local index.
    #[must_use]
    pub const fn values(&self) -> &'static [Option<Srgb>] {
        self.values
    }
}

impl PartialEq for CatalogColours {
    /// The same values, or equal values for the same catalog (the same
    /// static, as the window finds them): schemes are told apart by value.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
            || (std::ptr::eq(self.catalog, other.catalog) && self.values == other.values)
    }
}

impl std::fmt::Debug for CatalogColours {
    /// The catalog's name and id, not the whole catalog: a scheme's text
    /// stays the same when the catalog's parts change.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogColours")
            .field("catalog", &self.catalog.name())
            .field("id", &self.catalog.id())
            .field("values", &self.values)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe;

    #[test]
    fn opaque_tokens_are_opaque_entries() {
        let s = probe::SCHEME;
        let chrome = s.entries();
        let accent = probe::PALETTE.entries(&s);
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
    fn tokens_resolve_into_their_blocks() {
        let (c, a) = (ChromeBlock::AMBIENT, AccentBlock::AMBIENT);
        assert_eq!(paint(Token::Bg, c, a), Paint::slot(1));
        assert_eq!(
            paint(Token::Accent, c, a),
            Paint::slot(1 + CHROME_TOKENS as u16)
        );
        assert_eq!(paint(Token::Clear, c, a), Paint::CLEAR);
        assert!(Token::Accent.is_accent() && Token::PrimaryInset.is_accent());
        assert!(!Token::KeyLift.is_accent() && Token::KeyLift.backdrop() == Token::Bg);
        assert!(!Token::Clear.is_opaque() && !Token::Clear.is_accent());
        // The nine Warning* face tokens: eight opaque, WarningSheen translucent over Bg.
        for tok in [
            Token::WarningHi,
            Token::WarningLo,
            Token::WarningHoverHi,
            Token::WarningHoverLo,
            Token::WarningPressHi,
            Token::WarningPressLo,
            Token::WarningInk,
            Token::WarningInkHover,
        ] {
            assert!(tok.is_opaque(), "{tok:?} must be opaque");
            assert!(!tok.is_accent(), "{tok:?} must be a chrome token");
        }
        assert!(!Token::WarningSheen.is_opaque());
        assert!(!Token::WarningSheen.is_accent());
        assert_eq!(Token::WarningSheen.backdrop(), Token::Bg);
        assert_eq!(CHROME_TOKENS, 97);
        assert_eq!(FIXED_SLOTS, 115);
    }

    #[test]
    #[should_panic(expected = "a token has no value")]
    fn scheme_missing_warning_hi_panics() {
        let mut chrome = [Srgb::hex(0x20_24_28); CHROME_TOKENS];
        for (i, slot) in chrome.iter_mut().enumerate() {
            if !ALL[i].is_opaque() {
                *slot = Srgb::white(0.12);
            }
        }
        chrome[Token::WarningHi as usize] = Srgb::UNSET;
        let _ = Scheme::new("MissingWarningHi", true, chrome);
    }

    /// A mix's alpha rounds its percent of 255 to the nearest: truncation
    /// would give 2 and 127 here.
    #[test]
    fn alpha8_rounds() {
        assert_eq!(
            [0, 1, 24, 50, 100].map(alpha8),
            [0, 3, 61, 128, 255],
            "round(percent * 255 / 100)"
        );
    }

    #[test]
    fn tone_maps_ink_and_finish_tables() {
        let expected = [
            (Tone::Plain, Token::Text, Finish::Neutral),
            (Tone::Positive, Token::Success, Finish::Positive),
            (Tone::Negative, Token::Danger, Finish::Negative),
            (Tone::Warning, Token::Warning, Finish::Warning),
            (Tone::Muted, Token::Muted, Finish::Neutral),
            (Tone::Accent, Token::Accent, Finish::Primary),
        ];
        assert_eq!(Tone::ALL.len(), expected.len());
        for (i, (tone, ink, finish)) in expected.into_iter().enumerate() {
            assert_eq!(Tone::ALL[i], tone);
            assert_eq!(tone as usize, i);
            assert_eq!(tone.ink(), ink);
            assert_eq!(tone.finish(), finish);
        }
    }
}
