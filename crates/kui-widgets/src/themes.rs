//! [`Themes`]: a window's registered schemes, palettes and feels, its
//! scopes, and the switches between them (ADR-055). The overview is on
//! [`Themes`], which the crate exports.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kui_core::anim::{Curve, MotionMode};
use kui_core::phase::{Action, ActionCx, Lease, Marks, StateId, Untracked};
use kui_records::{PaletteEntry, PaletteRangeError};
use kui_types::Color;

use crate::catalog::{Catalog, WIDGETS};
use crate::feel::{Feel, Part};
use crate::look::{Look, Scope, Theme};
use crate::theme::{
    ACCENT_TOKENS, APP_SLOTS, AccentBlock, CHROME_TOKENS, CatalogColours, ChromeBlock, ColourSpec,
    EXTENSION_SLOTS, FIXED_SLOTS, Palette, Ref, Rule, Scheme, Token, mix, opaque_entry, solve_for,
};
use crate::widget::{Component, Root};

mod sealed {
    /// Seals [`super::ThemeWrite`]: the switches may need more of a
    /// writer later (a cross-fade's writes between frames), which an app's
    /// own implementation would not have.
    pub trait Sealed {}

    impl Sealed for kui_core::phase::Lease<'_> {}
    impl Sealed for kui_core::phase::ActionCx<'_> {}
}

/// What a theme switch writes through: a lease (the app's, or a handler's
/// `cx.lease()`) or a reducer's [`ActionCx`]. Sealed: those two are the
/// writers.
pub trait ThemeWrite: sealed::Sealed {
    /// Write state `id`, as [`Lease::update`] does.
    fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R>;

    /// Write palette slots from `first`, as [`Lease::set_palette`] does.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16.
    fn write_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError>;

    /// Cross-fade palette slots from `first` from the live palette mirror to
    /// `to` over `duration` using `curve`, as [`Lease::fade_palette`] does.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16.
    fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError>;
}

impl ThemeWrite for Lease<'_> {
    fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        Lease::update(self, id, write)
    }

    fn write_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        Lease::set_palette(self, first, entries)
    }

    fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError> {
        Lease::fade_palette(self, first, to, duration, curve)
    }
}

impl ThemeWrite for ActionCx<'_> {
    fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        ActionCx::update(self, id, write)
    }

    fn write_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        ActionCx::set_palette(self, first, entries)
    }

    fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError> {
        ActionCx::fade_palette(self, first, to, duration, curve)
    }
}

/// A registered scheme ([`Themes::add_scheme`]); the installed one is
/// [`Self::INSTALLED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SchemeId(u16);

/// A registered palette ([`Themes::add_palette`]); the installed one is
/// [`Self::INSTALLED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaletteId(u16);

/// A registered feel ([`Themes::add_feel`]); the installed one is
/// [`Self::INSTALLED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FeelId(u16);

impl SchemeId {
    /// The scheme the window was installed with.
    pub const INSTALLED: Self = Self(0);
}

impl PaletteId {
    /// The palette the window was installed with.
    pub const INSTALLED: Self = Self(0);
}

impl FeelId {
    /// The feel the window was installed with.
    pub const INSTALLED: Self = Self(0);
}

kui_core::state! {
    /// A window's theme registry: what [`Themes`] names. No phase reads
    /// it; widgets read their scopes' cells.
    pub struct ThemeState {
        reg: Untracked<Registry>,
    }
}

/// The registered schemes, palettes and feels, what the window holds, and
/// its scopes and fixed blocks.
struct Registry {
    schemes: Vec<Scheme>,
    /// Pre-solved chrome entries per registered scheme (1:1 with `schemes`).
    scheme_entries: Vec<[PaletteEntry; CHROME_TOKENS]>,
    palettes: Vec<Palette>,
    feels: Vec<&'static Feel>,
    /// The registered catalogs, catalog 0 first, frozen at install: each
    /// scope's cells cover them.
    catalogs: Arc<[&'static Catalog]>,
    scheme: SchemeId,
    palette: PaletteId,
    feel: FeelId,
    /// Dark/light polarity last pushed to mode-following fixed pairs.
    pairs_dark: bool,
    /// Cross-fade duration for [`Themes::set_scheme`] / [`Themes::set_palette`]
    /// (default [`Duration::ZERO`] for instant switches).
    crossfade: Duration,
    /// The root's scope first.
    scopes: Vec<Scoped>,
    fixed: Vec<Fixed>,
    /// The first slot no fixed block holds.
    next: u16,
    /// The registered catalogs' colours: each catalog's first slot in the
    /// extension block, by catalog id; `NO_COLOURS` for one with none or
    /// not registered. Every scope is made with it.
    colour_base: [u16; 256],
    /// The extension block's length: the registered catalogs' colours,
    /// from [`FIXED_SLOTS`].
    ext_len: u16,
    /// Whether a registered colour falls back to an accent token (a root's,
    /// or a mix's token operand): a palette switch then rewrites the
    /// extension. Schemes' own values are not looked at, so it errs on
    /// rewriting.
    ext_follows_palette: bool,
}

/// A catalog's base in [`Registry::colour_base`] when the window keeps no
/// colours of it.
pub(crate) const NO_COLOURS: u16 = u16::MAX;

/// The extension block's layout for `catalogs` (catalog 0 first, then in
/// registration order): each catalog's base, the block's length, and
/// whether it follows the palette ([`Registry::ext_follows_palette`]).
///
/// # Panics
///
/// When the catalogs declare more than [`EXTENSION_SLOTS`] colours in all.
fn lay_out_colours(catalogs: &[&'static Catalog]) -> ([u16; 256], u16, bool) {
    let mut base = [NO_COLOURS; 256];
    let (mut len, mut follows) = (0_usize, false);
    for catalog in catalogs {
        let colours = catalog.colours();
        if colours.is_empty() {
            continue;
        }
        assert!(
            len + colours.len() <= usize::from(EXTENSION_SLOTS),
            "the window's catalogs declare more than {EXTENSION_SLOTS} colours: catalog {:?} \
             does not fit",
            catalog.name()
        );
        base[usize::from(catalog.id().get())] =
            FIXED_SLOTS + u16::try_from(len).expect("below EXTENSION_SLOTS");
        len += colours.len();
        follows |= colours.iter().any(ColourSpec::reaches_accent);
    }
    (
        base,
        u16::try_from(len).expect("below EXTENSION_SLOTS"),
        follows,
    )
}

/// Warn, in a debug build, of `scheme`'s values for a catalog the window
/// did not register: they are ignored.
fn warn_unregistered_values(scheme: &Scheme, catalogs: &[&'static Catalog]) {
    if !cfg!(debug_assertions) {
        return;
    }
    for values in scheme.catalogs() {
        if !catalogs.iter().any(|&c| std::ptr::eq(c, values.catalog())) {
            eprintln!(
                "kui-widgets: scheme {:?} gives values for catalog {:?} (0x{:02X}), which the \
                 window did not register (or met at another address): they are ignored",
                scheme.name,
                values.catalog().name(),
                values.catalog().id().get()
            );
        }
    }
}

/// Compile-time guarantee that every fixed block below [`APP_SLOTS`] fits in a
/// `u64` bitmask (smallest fixed block is [`ACCENT_TOKENS`]): 53 at most.
const _: () = assert!((APP_SLOTS - FIXED_SLOTS) as usize / ACCENT_TOKENS < 64);

/// A scope, and the feel it holds: `None` follows the window's.
#[derive(Clone, Copy)]
struct Scoped {
    id: StateId<Scope>,
    feel: Option<FeelId>,
}

/// Which scheme a fixed accent block solves against.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccentUnder {
    /// Follows the window's active scheme.
    Window,
    /// Pinned to a single registered scheme.
    Scheme(SchemeId),
    /// Mode-following pair: solves under `dark` while the window scheme is
    /// dark, and under `light` while the window scheme is light.
    Pair { dark: SchemeId, light: SchemeId },
}

/// A fixed block and what it holds, its key: no two blocks hold the same.
#[derive(Clone, Copy)]
enum Fixed {
    /// A scheme's chrome, either pinned for good (`light: None`) or
    /// mode-following (`light: Some(light)`), holding `dark` while the
    /// window's scheme is dark and `light` while the window's scheme is light.
    Chrome {
        block: ChromeBlock,
        dark: SchemeId,
        light: Option<SchemeId>,
    },
    /// A palette's accent solved under a scheme (window, pinned, or dark/light
    /// pair); `palette: None` follows the window's palette.
    Accent {
        block: AccentBlock,
        palette: Option<PaletteId>,
        under: AccentUnder,
    },
}

/// The axis of the window's theme a switch changes.
#[derive(Clone, Copy)]
enum Axis {
    Scheme,
    Palette,
}

impl Registry {
    fn scheme(&self) -> &Scheme {
        &self.schemes[usize::from(self.scheme.0)]
    }

    fn chrome_entries(&self, id: SchemeId) -> [PaletteEntry; CHROME_TOKENS] {
        self.scheme_entries[usize::from(id.0)]
    }

    fn intern_scheme(&mut self, scheme: &Scheme) -> usize {
        if let Some(i) = self.schemes.iter().position(|s| s == scheme) {
            return i;
        }
        self.schemes.push(*scheme);
        self.scheme_entries.push(scheme.entries());
        self.schemes.len() - 1
    }

    /// Resolve `under` to the scheme id active under the window's current state.
    fn resolve_under(&self, under: AccentUnder) -> SchemeId {
        match under {
            AccentUnder::Window => self.scheme,
            AccentUnder::Scheme(s) => s,
            AccentUnder::Pair { dark, light } => {
                if self.scheme().is_dark() {
                    dark
                } else {
                    light
                }
            }
        }
    }

    /// Fill `out` with the extension block's entries under the window's
    /// scheme and palette, whose ambient blocks are `chrome` and `accent`,
    /// and return its length: each registered catalog's colours in order.
    /// A colour takes the scheme's value for it, else a root its token's
    /// entry (bit-equal to the token's slot) and a mix its operands' blend;
    /// roots first, so a mix may name a root declared after it. Allocates
    /// nothing.
    fn write_extension_entries(
        &self,
        chrome: &[PaletteEntry; CHROME_TOKENS],
        accent: &[PaletteEntry; ACCENT_TOKENS],
        out: &mut [PaletteEntry; EXTENSION_SLOTS as usize],
    ) -> usize {
        let scheme = self.scheme();
        let palette = &self.palettes[usize::from(self.palette.0)];
        let token_entry = |token: Token| {
            if token.is_accent() {
                accent[token as usize - CHROME_TOKENS]
            } else {
                chrome[token as usize]
            }
        };
        let mut at = 0;
        for &catalog in self.catalogs.iter() {
            let specs = catalog.colours();
            if specs.is_empty() {
                continue;
            }
            let values = scheme.catalog_values(catalog).map(CatalogColours::values);
            let given = |i: usize| values.and_then(|values| values[i]);
            let block = &mut out[at..at + specs.len()];
            for (i, spec) in specs.iter().enumerate() {
                block[i] = match (spec.rule(), given(i)) {
                    (Rule::Root(token), Some(value)) => solve_for(token, value, scheme, palette),
                    (Rule::Root(token), None) => token_entry(token),
                    (Rule::Mix { .. }, Some(value)) => opaque_entry(value),
                    (Rule::Mix { .. }, None) => continue,
                };
            }
            for (i, spec) in specs.iter().enumerate() {
                if let (Rule::Mix { of, with, percent }, None) = (spec.rule(), given(i)) {
                    let operand = |r: Ref| match r {
                        Ref::Token(token) => token_entry(token),
                        Ref::Local(j) => block[usize::from(j)],
                    };
                    block[i] = mix(operand(of), percent, operand(with));
                }
            }
            at += specs.len();
        }
        at
    }

    /// The accent entries of `palette` solved under `under`, `None` naming the
    /// window's palette.
    fn accent_entries(
        &self,
        palette: Option<PaletteId>,
        under: AccentUnder,
    ) -> [PaletteEntry; ACCENT_TOKENS] {
        let palette = &self.palettes[usize::from(palette.unwrap_or(self.palette).0)];
        let scheme = self.resolve_under(under);
        palette.entries(&self.schemes[usize::from(scheme.0)])
    }

    /// Bitmasks `(chrome_mask, accent_mask)` of fixed blocks that must be
    /// rewritten for a switch on `axis`. Updates `self.pairs_dark` on scheme
    /// switches so polarity flips are tracked without bloating `set_scheme`.
    fn following_masks(&mut self, axis: Axis) -> (u64, u64) {
        let mode_flipped = if matches!(axis, Axis::Scheme) {
            let is_dark = self.scheme().is_dark();
            let flipped = is_dark != self.pairs_dark;
            self.pairs_dark = is_dark;
            flipped
        } else {
            false
        };
        debug_assert!(
            self.fixed.len() <= 64,
            "a fixed block's bit is below 64: each takes at least ACCENT_TOKENS slots"
        );
        let (mut chrome_mask, mut accent_mask) = (0_u64, 0_u64);
        for (i, fixed) in self.fixed.iter().enumerate() {
            match *fixed {
                Fixed::Chrome { light: Some(_), .. } if mode_flipped => {
                    chrome_mask |= 1_u64 << i;
                }
                Fixed::Accent { palette, under, .. } => {
                    let follows = match axis {
                        Axis::Palette => palette.is_none(),
                        Axis::Scheme => match under {
                            AccentUnder::Window => true,
                            AccentUnder::Scheme(_) => false,
                            AccentUnder::Pair { .. } => mode_flipped,
                        },
                    };
                    if follows {
                        accent_mask |= 1_u64 << i;
                    }
                }
                Fixed::Chrome { .. } => {}
            }
        }
        (chrome_mask, accent_mask)
    }

    /// Chrome block `i`'s base slot and current entries (for a mode-following
    /// chrome pair).
    fn chrome_pair_write(&self, i: usize) -> (ChromeBlock, [PaletteEntry; CHROME_TOKENS]) {
        let Fixed::Chrome {
            block,
            dark,
            light: Some(light),
        } = self.fixed[i]
        else {
            unreachable!("chrome_mask only marks mode-following chrome pairs");
        };
        let target = if self.pairs_dark { dark } else { light };
        (block, self.chrome_entries(target))
    }

    /// Accent block `i`'s base slot and current entries.
    fn accent_block_write(&self, i: usize) -> (AccentBlock, [PaletteEntry; ACCENT_TOKENS]) {
        let Fixed::Accent {
            block,
            palette,
            under,
        } = self.fixed[i]
        else {
            unreachable!("accent_mask only marks fixed accent blocks");
        };
        (block, self.accent_entries(palette, under))
    }
}

/// A window's themes, installed by [`Theme::install`]: a `Copy` handle
/// that registers schemes, palettes and feels, makes scopes and fixed
/// blocks, and switches what the window holds (ADR-055).
///
/// **Switches.** A scheme or palette switch is a palette write: a
/// scheme switch writes the ambient chrome and accent blocks, a palette
/// switch the ambient accent block, and each also writes the fixed
/// accent blocks that follow its axis.
/// Neither re-records anything or
/// runs a lane; the next frame publishes the range and the renderer
/// repaints whole. A feel
/// switch writes the cells of each scope that follows the window's feel,
/// and only the cells whose recipe or layout is another (a recipe by
/// address, a layout by value; [`crate::Scope`]): Paint re-runs on the
/// readers of a changed recipe, Measure on the readers of a changed
/// layout, and nothing else runs.
///
/// **Catalog colours.** The registered catalogs' colours
/// ([`Catalog::with_colours`]) live in the extension block, right after
/// the ambient accent block, in registration order; the fixed blocks start
/// after it. A scheme switch writes it after the accent block, and a
/// palette switch too when a colour falls back to an accent token. Each
/// colour is the scheme's value for it, else its root's token or its mix,
/// resolved on every switch. A body reads one with [`Look::colour`]. The
/// catalog list is frozen at install, so every scope keeps its window's
/// slot table for good; a window installs once, and keeps its themes
/// ([`Self::of_window`]).
///
/// **Where from.** Each switch takes a [`ThemeWrite`]: the app's lease, a
/// handler's (`cx.lease()`), or a reducer's [`ActionCx`], so a button's
/// click switches a theme through an [`Action`] ([`Self::feel_action`]
/// and its siblings). A switch allocates nothing once the window is warm
/// (`tests/allocations.rs`): the registry's vectors grow only when
/// something is registered.
///
/// **Scopes.** [`Self::add_scope`] makes another scope, holding its own
/// feel or following the window's; a view names a subtree under its look
/// with [`crate::Ui::look`]. Fixed blocks ([`Self::fixed_chrome`],
/// [`Self::fixed_accent`]) keep a subtree's colours apart from the
/// window's scheme or palette, through [`Look::with_chrome`] and
/// [`Look::with_accent`]. An accent block is keyed by its palette and the
/// scheme it is solved under, since its ink and its translucent tokens
/// follow the scheme: either may be the window's.
///
/// **The layer background.** It is the scheme's [`Token::Bg`]
/// ([`Self::layer_background`]), which `kui::App` passes as kui-app's
/// `WindowOptions::background` at startup. A scheme switch writes the
/// palette. The window's clear colour is fixed at startup, so a window
/// whose root is an [`crate::AppRoot`] draws a deck in the `Bg` slot under
/// its view, which follows the switch; the deck can go once the renderer
/// clears from the `Bg` slot.
///
/// [`Token::Bg`]: crate::Token::Bg
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_widgets::feel::{Finish, Part, Recipe};
/// # use kui_widgets::probe::{FEEL, PALETTE, THEME};
/// use kui_widgets::theme::Srgb;
/// use kui_widgets::{Feel, Token};
///
/// // Start from a theme crate's bundle (such as from `kui-theme-rubber`).
/// static DENSE_KEY: Recipe = *FEEL.recipe(Part::KEY, Finish::Neutral);
/// static DENSE: Feel = FEEL.derive("Dense").with(Part::KEY, Finish::Neutral, &DENSE_KEY);
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let themes = THEME.install(&mut lease);
/// let dense = themes.add_feel(&mut lease, &DENSE);
/// let teal = themes.add_palette(&mut lease, PALETTE.derive("Teal").with(Token::Accent, Srgb::hex(0x00_99_88)));
/// assert!(themes.set_feel(&mut lease, dense));
/// assert!(themes.set_palette(&mut lease, teal));
/// assert!(!themes.set_palette(&mut lease, teal), "held already");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Themes {
    state: StateId<ThemeState>,
    root: StateId<Scope>,
}

impl Themes {
    /// Standard 180 ms scheme and palette cross-fade duration (`Curve::EASE`,
    /// matching the prototype's `180ms ease` transition).
    pub const SCHEME_FADE: Duration = Duration::from_millis(180);

    /// Install `theme` with catalog 0 and `catalogs` registered
    /// ([`Theme::install_with`]), keeping the handle as the window's
    /// `Themes` ([`Self::of_window`]). A window installs once: a second
    /// install stops a debug build, and a release build hands back the
    /// first install's themes, unchanged.
    pub(crate) fn install(
        theme: &Theme,
        lease: &mut Lease<'_>,
        catalogs: &[&'static Catalog],
    ) -> Self {
        if let Some(first) = Self::of_window(lease) {
            return second_install(first);
        }
        let catalogs = register(catalogs);
        let feel = theme.feel();
        assert_fits(feel);
        assert_covers(feel, &catalogs);
        let (colour_base, ext_len, ext_follows_palette) = lay_out_colours(&catalogs);
        let scheme = theme.scheme();
        warn_unregistered_values(&scheme, &catalogs);
        let scheme_entries = scheme.entries();
        let palette = theme.palette();
        let accent = palette.entries(&scheme);
        write(lease, ChromeBlock::AMBIENT.base(), &scheme_entries);
        write(lease, AccentBlock::AMBIENT.base(), &accent);
        let root =
            lease.insert_state(|cx| Scope::new(cx, feel, Arc::clone(&catalogs), &colour_base));
        let reg = Registry {
            schemes: vec![scheme],
            scheme_entries: vec![scheme_entries],
            palettes: vec![palette],
            feels: vec![feel],
            catalogs,
            scheme: SchemeId::INSTALLED,
            palette: PaletteId::INSTALLED,
            feel: FeelId::INSTALLED,
            pairs_dark: scheme.is_dark(),
            crossfade: Duration::ZERO,
            scopes: vec![Scoped {
                id: root,
                feel: None,
            }],
            fixed: Vec::new(),
            next: FIXED_SLOTS + ext_len,
            colour_base,
            ext_len,
            ext_follows_palette,
        };
        let state = lease.insert_state(|_| ThemeState {
            reg: Untracked::new(reg),
        });
        let themes = Self { state, root };
        if ext_len > 0 {
            themes.write_extension(lease, &scheme_entries, &accent, Duration::ZERO);
        }
        // A window full of other types refuses it (a debug build stops):
        // the themes work, but a second install is not caught.
        let _ = lease.set_window_state(themes);
        themes
    }

    /// The window's themes, kept by its install ([`Theme::install`]):
    /// how a handler finds them without being handed them.
    ///
    /// `None` before an install, and once the themes were removed
    /// ([`Lease::remove_state`] of [`Self::state`]): the window may then
    /// install again, and keeps the new themes. The removed themes' scopes
    /// keep their colour slots, so unmount what they drew first: under a
    /// new install with other catalogs their colours would read other
    /// colours' slots. Code that takes or replaces the window's `Themes`
    /// value itself ([`Lease::take_window_state`]) also hides the install
    /// from the second-install check.
    #[must_use]
    pub fn of_window(lease: &Lease<'_>) -> Option<Self> {
        lease
            .window_state::<Self>()
            .copied()
            .filter(|themes| lease.state(themes.state).is_some())
    }

    /// Write (or cross-fade) the extension block: the registered catalogs'
    /// colours under the window's scheme and palette, whose ambient blocks
    /// are `chrome` and `accent`. Out of line: a window with no catalog
    /// colours never calls it.
    #[inline(never)]
    fn write_extension(
        self,
        w: &mut impl ThemeWrite,
        chrome: &[PaletteEntry; CHROME_TOKENS],
        accent: &[PaletteEntry; ACCENT_TOKENS],
        duration: Duration,
    ) {
        let mut entries = [PaletteEntry { rgba: [0.0; 4] }; EXTENSION_SLOTS as usize];
        let len = self.with(w, |reg| {
            reg.write_extension_entries(chrome, accent, &mut entries)
        });
        write_or_fade(w, FIXED_SLOTS, &entries[..len], duration);
    }

    /// The root scope's look with the ambient blocks, which [`Self::root`]
    /// or [`crate::Root::set_look`] gives the window's root.
    #[must_use]
    pub const fn look(self) -> Look {
        Look::of(self.root)
    }

    /// The window's root showing `component` under the installed theme.
    pub const fn root<C: Component>(self, component: C) -> Root<C> {
        Root::with_look(component, self.look())
    }

    /// The registry's state, which an [`Action`] of a switch names.
    #[must_use]
    pub const fn state(self) -> StateId<ThemeState> {
        self.state
    }

    /// Register `feel`; registered already (the same static), its id.
    /// Registering allocates; switching does not.
    ///
    /// # Panics
    ///
    /// When `feel` does not fit ([`Feel::fits`]), lacks a required part of
    /// a registered catalog, holds a look of another catalog under a
    /// registered one's id, or the window's themes were removed.
    pub fn add_feel(self, w: &mut impl ThemeWrite, feel: &'static Feel) -> FeelId {
        assert_fits(feel);
        self.with(w, |reg| {
            assert_covers(feel, &reg.catalogs);
            let found = reg.feels.iter().position(|&f| std::ptr::eq(f, feel));
            let index = found.unwrap_or_else(|| {
                reg.feels.push(feel);
                reg.feels.len() - 1
            });
            FeelId(id(index))
        })
    }

    /// Register `scheme`; registered already (an equal one), its id.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    pub fn add_scheme(self, w: &mut impl ThemeWrite, scheme: Scheme) -> SchemeId {
        self.with(w, |reg| {
            warn_unregistered_values(&scheme, &reg.catalogs);
            SchemeId(id(reg.intern_scheme(&scheme)))
        })
    }

    /// Register `palette`; registered already (an equal one), its id.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    pub fn add_palette(self, w: &mut impl ThemeWrite, palette: Palette) -> PaletteId {
        self.with(w, |reg| PaletteId(id(intern(&mut reg.palettes, palette))))
    }

    /// The scheme the window holds.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    #[must_use]
    pub fn scheme(self, lease: &Lease<'_>) -> SchemeId {
        self.read(lease).scheme
    }

    /// The palette the window holds.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    #[must_use]
    pub fn palette(self, lease: &Lease<'_>) -> PaletteId {
        self.read(lease).palette
    }

    /// The feel the window holds (scopes with a feel of their own aside).
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    #[must_use]
    pub fn feel(self, lease: &Lease<'_>) -> FeelId {
        self.read(lease).feel
    }

    /// The window's layer background: the held scheme's [`Token::Bg`]
    /// ([`Scheme::layer_background`]).
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    ///
    /// [`Token::Bg`]: crate::Token::Bg
    #[must_use]
    pub fn layer_background(self, lease: &Lease<'_>) -> Color {
        self.read(lease).scheme().layer_background()
    }

    /// Set the window's [`MotionMode`] (forwards directly to
    /// [`Lease::set_motion_mode`]).
    ///
    /// Entering [`MotionMode::Off`] snaps live one-shot transitions to their
    /// exact end values immediately (including inside [`Look::sealed`]
    /// subtrees); [`MotionMode::Calm`] pauses ambient loops at rest while
    /// letting one-shot transitions play; [`MotionMode::Full`] plays all
    /// motion.
    pub fn set_motion(self, lease: &mut Lease<'_>, mode: MotionMode) {
        let _ = self;
        lease.set_motion_mode(mode);
    }

    /// The window's current [`MotionMode`] (forwards directly to
    /// [`Lease::motion_mode`]).
    #[must_use]
    pub const fn motion(self, lease: &Lease<'_>) -> MotionMode {
        let _ = self;
        lease.motion_mode()
    }

    /// Configured cross-fade duration for [`Self::set_scheme`],
    /// [`Self::set_palette`], [`Self::scheme_action`], and
    /// [`Self::palette_action`] (default [`Duration::ZERO`]).
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    #[must_use]
    pub fn crossfade(self, lease: &Lease<'_>) -> Duration {
        self.read(lease).crossfade
    }

    /// Configure the cross-fade duration for subsequent [`Self::set_scheme`],
    /// [`Self::set_palette`], [`Self::scheme_action`], and
    /// [`Self::palette_action`] switches (e.g. [`Self::SCHEME_FADE`]). Pass
    /// [`Duration::ZERO`] for instant 1-frame switches.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    pub fn set_crossfade(self, w: &mut impl ThemeWrite, duration: Duration) {
        self.with(w, |reg| {
            reg.crossfade = duration;
        });
    }

    /// Opt in to (or disable with `None`) an ambient inactivity timeout after
    /// which looping effects pause at rest until the next user input (`None`
    /// by default; forwards directly to [`Lease::set_ambient_idle_timeout`]).
    pub fn set_ambient_idle(self, lease: &mut Lease<'_>, timeout: Option<Duration>) {
        let _ = self;
        lease.set_ambient_idle_timeout(timeout);
    }

    /// Configured opt-in ambient inactivity timeout (`None` by default;
    /// forwards directly to [`Lease::ambient_idle_timeout`]).
    #[must_use]
    pub fn ambient_idle(self, lease: &Lease<'_>) -> Option<Duration> {
        let _ = self;
        lease.ambient_idle_timeout()
    }

    /// Hold scheme `scheme`: write (or, when [`Self::crossfade`] is non-zero,
    /// cross-fade in linear premultiplied RGBA using [`Curve::EASE`]) the
    /// ambient chrome and accent blocks, each fixed accent block solved under
    /// the window's scheme, and (when [`Scheme::is_dark`] flips) each
    /// mode-following chrome and accent pair ([`Self::fixed_chrome_pair`],
    /// [`Self::fixed_accent_pair`]). No record is written again and no lane
    /// runs; the window's clear colour follows once the renderer takes it from
    /// the `Bg` slot. Returns whether it changed anything: false for the scheme
    /// held, an id not registered, or when the window's themes were removed
    /// (as for each switch).
    pub fn set_scheme(self, w: &mut impl ThemeWrite, scheme: SchemeId) -> bool {
        self.apply_scheme(w, scheme, None)
    }

    /// Switch to scheme `scheme` with an explicit linear premultiplied
    /// cross-fade over `duration` using [`Curve::EASE`]. A zero `duration`
    /// performs an instant switch. Returns whether it changed anything.
    pub fn switch_scheme_over(
        self,
        w: &mut impl ThemeWrite,
        scheme: SchemeId,
        duration: Duration,
    ) -> bool {
        self.apply_scheme(w, scheme, Some(duration))
    }

    fn apply_scheme(
        self,
        w: &mut impl ThemeWrite,
        scheme: SchemeId,
        duration_override: Option<Duration>,
    ) -> bool {
        let mut chrome = [PaletteEntry { rgba: [0.0; 4] }; CHROME_TOKENS];
        let mut accent = [PaletteEntry { rgba: [0.0; 4] }; ACCENT_TOKENS];
        let Some((duration, ext)) = self.try_with(w, |reg| {
            if usize::from(scheme.0) >= reg.schemes.len() || reg.scheme == scheme {
                return None;
            }
            let duration = duration_override.unwrap_or(reg.crossfade);
            reg.scheme = scheme;
            chrome = reg.chrome_entries(scheme);
            accent = reg.accent_entries(None, AccentUnder::Window);
            Some((duration, reg.ext_len > 0))
        }) else {
            return false;
        };
        write_or_fade(w, ChromeBlock::AMBIENT.base(), &chrome, duration);
        write_or_fade(w, AccentBlock::AMBIENT.base(), &accent, duration);
        if ext {
            self.write_extension(w, &chrome, &accent, duration);
        }
        self.rewrite_following(w, Axis::Scheme, duration);
        true
    }

    /// Hold palette `palette`: write (or, when [`Self::crossfade`] is non-zero,
    /// cross-fade in linear premultiplied RGBA using [`Curve::EASE`]) the
    /// ambient accent block and each fixed accent block in the window's palette
    /// again, as [`Self::set_scheme`] writes. Returns whether it changed
    /// anything.
    pub fn set_palette(self, w: &mut impl ThemeWrite, palette: PaletteId) -> bool {
        self.apply_palette(w, palette, None)
    }

    /// Switch to palette `palette` with an explicit linear premultiplied
    /// cross-fade over `duration` using [`Curve::EASE`]. A zero `duration`
    /// performs an instant switch. Returns whether it changed anything.
    pub fn switch_palette_over(
        self,
        w: &mut impl ThemeWrite,
        palette: PaletteId,
        duration: Duration,
    ) -> bool {
        self.apply_palette(w, palette, Some(duration))
    }

    fn apply_palette(
        self,
        w: &mut impl ThemeWrite,
        palette: PaletteId,
        duration_override: Option<Duration>,
    ) -> bool {
        let mut accent = [PaletteEntry { rgba: [0.0; 4] }; ACCENT_TOKENS];
        let Some((duration, ext)) = self.try_with(w, |reg| {
            if usize::from(palette.0) >= reg.palettes.len() || reg.palette == palette {
                return None;
            }
            let duration = duration_override.unwrap_or(reg.crossfade);
            reg.palette = palette;
            accent = reg.accent_entries(None, AccentUnder::Window);
            Some((duration, reg.ext_follows_palette))
        }) else {
            return false;
        };
        write_or_fade(w, AccentBlock::AMBIENT.base(), &accent, duration);
        if ext {
            let chrome = self.with(w, |reg| reg.chrome_entries(reg.scheme));
            self.write_extension(w, &chrome, &accent, duration);
        }
        self.rewrite_following(w, Axis::Palette, duration);
        true
    }

    /// Write (or cross-fade when `duration` is non-zero) each fixed block that
    /// follows the window's `axis`: computes exact bitmasks in one registry
    /// pass, exits immediately when empty, and reads each affected block once.
    fn rewrite_following(self, w: &mut impl ThemeWrite, axis: Axis, duration: Duration) {
        let (mut chrome_mask, mut accent_mask) = self.with(w, |reg| reg.following_masks(axis));
        while chrome_mask != 0 {
            let i = chrome_mask.trailing_zeros() as usize;
            chrome_mask &= chrome_mask - 1;
            let (block, entries) = self.with(w, |reg| reg.chrome_pair_write(i));
            write_or_fade(w, block.base(), &entries, duration);
        }
        while accent_mask != 0 {
            let i = accent_mask.trailing_zeros() as usize;
            accent_mask &= accent_mask - 1;
            let (block, entries) = self.with(w, |reg| reg.accent_block_write(i));
            write_or_fade(w, block.base(), &entries, duration);
        }
    }

    /// Hold feel `feel` in every scope that follows the window's: each
    /// writes only its cells whose recipe or layout is another. Returns
    /// whether the window's feel changed: false for the feel held, or an
    /// id not registered.
    pub fn set_feel(self, w: &mut impl ThemeWrite, feel: FeelId) -> bool {
        let Some(held) = self.try_with(w, |reg| {
            let held = *reg.feels.get(usize::from(feel.0))?;
            if reg.feel == feel {
                return None;
            }
            reg.feel = feel;
            Some(held)
        }) else {
            return false;
        };
        let mut i = 0;
        while let Some(scoped) = self.with(w, |reg| reg.scopes.get(i).copied()) {
            if scoped.feel.is_none() {
                hold(w, scoped.id, held);
            }
            i += 1;
        }
        true
    }

    /// A scope holding `feel` (`None`: following the window's feel), and
    /// its look with the ambient blocks: a view names a subtree under it
    /// with [`crate::Ui::look`]. Its cells are a state of the window,
    /// about 2 words each.
    ///
    /// # Panics
    ///
    /// For a feel id not registered, or when the window's themes were
    /// removed.
    pub fn add_scope(self, lease: &mut Lease<'_>, feel: Option<FeelId>) -> Look {
        let (held, catalogs, colour_base) = self.with(lease, |reg| {
            let id = feel.unwrap_or(reg.feel);
            let held = *reg.feels.get(usize::from(id.0)).expect("a registered feel");
            (held, Arc::clone(&reg.catalogs), reg.colour_base)
        });
        let id = lease.insert_state(|cx| Scope::new(cx, held, catalogs, &colour_base));
        self.with(lease, |reg| reg.scopes.push(Scoped { id, feel }));
        Look::of(id)
    }

    /// Give `scope`'s scope `feel` (`None`: follow the window's feel),
    /// writing only its cells whose recipe or layout is another. Returns
    /// whether `scope` is a scope of these themes and `feel` registered;
    /// the root's scope is the window's feel's ([`Self::set_feel`]), so
    /// false for it.
    pub fn set_scope_feel(
        self,
        w: &mut impl ThemeWrite,
        scope: Look,
        feel: Option<FeelId>,
    ) -> bool {
        let Some(id) = scope.scope_id().filter(|&id| id != self.root) else {
            return false;
        };
        let Some(held) = self.try_with(w, |reg| {
            let target = feel.unwrap_or(reg.feel);
            let held = *reg.feels.get(usize::from(target.0))?;
            let scoped = reg.scopes.iter_mut().find(|scoped| scoped.id == id)?;
            scoped.feel = feel;
            Some(held)
        }) else {
            return false;
        };
        hold(w, id, held);
        true
    }

    /// Remove `scope`'s scope. Remove it in the same lease as the model
    /// change that unmounts the nodes reading it, or later: the next
    /// frame's Build unmounts them before a Measure or Paint reads the
    /// scope. A reader left mounted keeps its records and stops the next
    /// time it runs, which can be far from the removal: a props change or
    /// a hover (a later state that takes the scope's cell ids wakes it no
    /// more: the removal took its edges there). Returns whether it was one
    /// of these themes' scopes; the root's is never removed.
    pub fn remove_scope(self, lease: &mut Lease<'_>, scope: Look) -> bool {
        let Some(id) = scope.scope_id().filter(|&id| id != self.root) else {
            return false;
        };
        let found = self.try_with(lease, |reg| {
            let at = reg.scopes.iter().position(|scoped| scoped.id == id)?;
            reg.scopes.remove(at);
            Some(())
        });
        found.is_some() && lease.remove_state(id)
    }

    /// A chrome block holding scheme `scheme`'s values for good: a
    /// switch of the window's scheme leaves it, so a subtree whose look
    /// takes it ([`Look::with_chrome`]) keeps its colours (an always-dark
    /// strip). The same scheme again gives the same block. `None` for an
    /// id not registered, when no room is left below [`APP_SLOTS`], or
    /// when the window's themes were removed.
    pub fn fixed_chrome(self, w: &mut impl ThemeWrite, scheme: SchemeId) -> Option<ChromeBlock> {
        let (block, entries) = self.try_with(w, |reg| {
            let entries = *reg.scheme_entries.get(usize::from(scheme.0))?;
            let found = reg.fixed.iter().find_map(|fixed| match *fixed {
                Fixed::Chrome {
                    block,
                    dark,
                    light: None,
                } if dark == scheme => Some(block),
                _ => None,
            });
            if let Some(block) = found {
                return Some((block, None));
            }
            let block = ChromeBlock::at(take_block(reg, CHROME_TOKENS)?);
            reg.fixed.push(Fixed::Chrome {
                block,
                dark: scheme,
                light: None,
            });
            Some((block, Some(entries)))
        })?;
        if let Some(entries) = entries {
            write(w, block.base(), &entries);
        }
        Some(block)
    }

    /// A mode-following chrome block holding `dark` while the window's active
    /// scheme has `is_dark() == true` and `light` while `is_dark() == false`.
    ///
    /// [`Self::set_scheme`] rewrites this block's palette range only when the
    /// window's dark/light polarity flips (palette write only, zero lanes,
    /// zero re-records), leaving it untouched across switches between two dark
    /// schemes or two light schemes. When `dark == light`, shares the same
    /// block as [`Self::fixed_chrome`]. Returns `None` if either id is
    /// unregistered, if no room remains below [`APP_SLOTS`], or if the
    /// window's themes were removed.
    pub fn fixed_chrome_pair(
        self,
        w: &mut impl ThemeWrite,
        dark: SchemeId,
        light: SchemeId,
    ) -> Option<ChromeBlock> {
        if dark == light {
            return self.fixed_chrome(w, dark);
        }
        let (block, entries) = self.try_with(w, |reg| {
            let dark_entries = *reg.scheme_entries.get(usize::from(dark.0))?;
            let light_entries = *reg.scheme_entries.get(usize::from(light.0))?;
            let found = reg.fixed.iter().find_map(|fixed| match *fixed {
                Fixed::Chrome {
                    block,
                    dark: d,
                    light: Some(l),
                } if d == dark && l == light => Some(block),
                _ => None,
            });
            if let Some(block) = found {
                return Some((block, None));
            }
            let initial = if reg.scheme().is_dark() {
                dark_entries
            } else {
                light_entries
            };
            let block = ChromeBlock::at(take_block(reg, CHROME_TOKENS)?);
            reg.fixed.push(Fixed::Chrome {
                block,
                dark,
                light: Some(light),
            });
            Some((block, Some(initial)))
        })?;
        if let Some(entries) = entries {
            write(w, block.base(), &entries);
        }
        Some(block)
    }

    /// An accent block holding `palette` solved under scheme `under`,
    /// each `None` following the window's: a switch of an axis it holds
    /// leaves it, a switch of one it follows writes it again. A subtree
    /// takes it with [`Look::with_accent`], beside its chrome:
    ///
    /// - under a [`Self::fixed_chrome`] block of scheme `s`, give `under`
    ///   `Some(s)`, so the accent's ink and translucent tokens are solved
    ///   against the chrome they draw on (an always-dark strip in the
    ///   window's palette: `palette` `None`);
    /// - under a mode-following [`Self::fixed_chrome_pair`] block, use
    ///   [`Self::fixed_accent_pair`] so the accent solves against the pair's
    ///   active dark/light half (or `under: None` to follow the window's
    ///   chrome);
    /// - a pinned palette under the window's chrome: `under` `None`, so
    ///   its row and ink flip with the window's scheme.
    ///
    /// Both `None` is the ambient block. The same pair again gives the
    /// same block. `None` for an id not registered, when no room is left
    /// below [`APP_SLOTS`], or when the window's themes were removed.
    pub fn fixed_accent(
        self,
        w: &mut impl ThemeWrite,
        palette: Option<PaletteId>,
        under: Option<SchemeId>,
    ) -> Option<AccentBlock> {
        let under = match under {
            None => AccentUnder::Window,
            Some(s) => AccentUnder::Scheme(s),
        };
        self.fixed_accent_under(w, palette, under)
    }

    /// A mode-following accent block holding `palette` (`None`: following the
    /// window's palette), solved under `dark` while the window's active scheme
    /// has `is_dark() == true` and under `light` while `is_dark() == false`.
    ///
    /// Pair with [`Self::fixed_chrome_pair`] so accent translucent tokens
    /// (`AccentSoft`, `AccentGlow`, `AccentRing`, `AccentPressLo`) and
    /// dark/light palette rows solve against the subtree's own mode-following
    /// chrome pair. Rewritten only on dark/light polarity flips (or palette
    /// switches when `palette` is `None`), with zero lanes and zero re-records.
    /// When `dark == light`, shares the same block as [`Self::fixed_accent`].
    pub fn fixed_accent_pair(
        self,
        w: &mut impl ThemeWrite,
        palette: Option<PaletteId>,
        dark: SchemeId,
        light: SchemeId,
    ) -> Option<AccentBlock> {
        if dark == light {
            return self.fixed_accent(w, palette, Some(dark));
        }
        self.fixed_accent_under(w, palette, AccentUnder::Pair { dark, light })
    }

    fn fixed_accent_under(
        self,
        w: &mut impl ThemeWrite,
        palette: Option<PaletteId>,
        under: AccentUnder,
    ) -> Option<AccentBlock> {
        let (block, entries) = self.try_with(w, |reg| {
            if palette.is_none() && matches!(under, AccentUnder::Window) {
                return Some((AccentBlock::AMBIENT, None));
            }
            let palette_ok = palette.is_none_or(|p| usize::from(p.0) < reg.palettes.len());
            let scheme_ok = match under {
                AccentUnder::Window => true,
                AccentUnder::Scheme(s) => usize::from(s.0) < reg.schemes.len(),
                AccentUnder::Pair { dark, light } => {
                    usize::from(dark.0) < reg.schemes.len()
                        && usize::from(light.0) < reg.schemes.len()
                }
            };
            if !palette_ok || !scheme_ok {
                return None;
            }
            let found = reg.fixed.iter().find_map(|fixed| match *fixed {
                Fixed::Accent {
                    block,
                    palette: p,
                    under: u,
                } if p == palette && u == under => Some(block),
                _ => None,
            });
            if let Some(block) = found {
                return Some((block, None));
            }
            let block = AccentBlock::at(take_block(reg, ACCENT_TOKENS)?);
            reg.fixed.push(Fixed::Accent {
                block,
                palette,
                under,
            });
            Some((block, Some(reg.accent_entries(palette, under))))
        })?;
        if let Some(entries) = entries {
            write(w, block.base(), &entries);
        }
        Some(block)
    }

    /// An action that holds feel `feel` when fired: a button's
    /// `on_click`.
    pub const fn feel_action(self, feel: FeelId) -> Action<ThemeState, FeelId> {
        Action::new(self.state, feel, feel_reducer)
    }

    /// An action that holds scheme `scheme` when fired.
    pub const fn scheme_action(self, scheme: SchemeId) -> Action<ThemeState, SchemeId> {
        Action::new(self.state, scheme, scheme_reducer)
    }

    /// An action that holds palette `palette` when fired.
    pub const fn palette_action(self, palette: PaletteId) -> Action<ThemeState, PaletteId> {
        Action::new(self.state, palette, palette_reducer)
    }

    /// Run `f` on the registry.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    fn with<R>(self, w: &mut impl ThemeWrite, f: impl FnOnce(&mut Registry) -> R) -> R {
        w.update(self.state, |state, _| f(state.reg.get_mut()))
            .expect("the window's themes")
    }

    /// Run `f` on the registry; `None` when the window's themes were
    /// removed, as a reducer's [`Self::of`] finds them gone.
    fn try_with<R>(
        self,
        w: &mut impl ThemeWrite,
        f: impl FnOnce(&mut Registry) -> Option<R>,
    ) -> Option<R> {
        w.update(self.state, |state, _| f(state.reg.get_mut()))
            .flatten()
    }

    /// The registry, read with a lease.
    fn read<'l>(self, lease: &'l Lease<'_>) -> &'l Registry {
        lease
            .state(self.state)
            .expect("the window's themes")
            .reg
            .get(lease)
    }

    /// The handle of the registry `state`, whose root scope is found in
    /// it (a reducer has the state alone).
    fn of(w: &mut impl ThemeWrite, state: StateId<ThemeState>) -> Option<Self> {
        let root = w.update(state, |state, _| state.reg.get_mut().scopes[0].id)?;
        Some(Self { state, root })
    }
}

fn feel_reducer(cx: &mut ActionCx<'_>, state: StateId<ThemeState>, feel: FeelId, (): ()) {
    if let Some(themes) = Themes::of(cx, state) {
        themes.set_feel(cx, feel);
    }
}

fn scheme_reducer(cx: &mut ActionCx<'_>, state: StateId<ThemeState>, scheme: SchemeId, (): ()) {
    if let Some(themes) = Themes::of(cx, state) {
        themes.set_scheme(cx, scheme);
    }
}

fn palette_reducer(cx: &mut ActionCx<'_>, state: StateId<ThemeState>, palette: PaletteId, (): ()) {
    if let Some(themes) = Themes::of(cx, state) {
        themes.set_palette(cx, palette);
    }
}

/// Stops on a feel that does not fit: a part over its cap would draw past
/// its widgets' reserves on the frame path.
fn assert_fits(feel: &Feel) {
    assert!(
        feel.fits(),
        "the feel {:?} draws past a part's cap, splits a part's layout across its finishes, \
         gives a ring part a non-ring or growing SEGMENT_RING layer, lacks a required part, uses \
         a zero-width ring or non-finite geometry, puts a seam on an unpositioned part or with \
         zero seam_w, or leaves a refusable part's Refused look equal to another state",
        feel.name
    );
}

/// Whether a release build logged a second install.
static SECOND_INSTALL_LOGGED: AtomicBool = AtomicBool::new(false);

/// A second install in a window: a debug build stops; a release build
/// logs the first and keeps the first install's themes. A second registry
/// would lay the catalogs' colour slots again under the first one's
/// scopes.
#[cold]
#[inline(never)]
#[expect(
    clippy::manual_assert,
    reason = "a debug build stops here; a release build goes on with the first install's themes"
)]
fn second_install(first: Themes) -> Themes {
    if cfg!(debug_assertions) {
        panic!(
            "a window installs its theme once: a second install would make a second registry \
             over the same palette blocks (Themes::of_window finds the first)"
        );
    }
    if !SECOND_INSTALL_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "kui-widgets: a window installed its theme twice; the second install is ignored, \
             its catalogs are not registered (add a scope with Themes::add_scope instead)"
        );
    }
    first
}

/// The window's catalog list: catalog 0, then `catalogs` in order, each
/// static once.
///
/// # Panics
///
/// When two different catalogs share an id (catalog 0's included): a
/// part's cells would be another's. Two of one name under one id are most
/// likely one catalog declared as a `const`, whose every use is a copy at
/// its own address; the message names that cause first.
fn register(catalogs: &[&'static Catalog]) -> Arc<[&'static Catalog]> {
    let mut list: Vec<&'static Catalog> = Vec::with_capacity(catalogs.len() + 1);
    list.push(&WIDGETS);
    for &catalog in catalogs {
        match list.iter().find(|have| have.id() == catalog.id()) {
            Some(have) if std::ptr::eq(*have, catalog) => {}
            Some(have) if have.name() == catalog.name() => const_catalog(catalog),
            Some(have) => panic!(
                "catalogs {:?} and {:?} share id 0x{:02X}: one owner per catalog id",
                have.name(),
                catalog.name(),
                catalog.id().get()
            ),
            None => list.push(catalog),
        }
    }
    list.into()
}

/// Stops on a catalog met at two addresses under one id and one name.
#[cold]
#[inline(never)]
#[track_caller]
fn const_catalog(catalog: &Catalog) -> ! {
    panic!(
        "catalog {:?} (0x{:02X}) is met at two addresses: declare the catalog as a `static`, not \
         a `const`, whose every use is a copy (a window tells catalogs apart by address); if \
         these are two catalogs, give each an id of its own: one owner per catalog id",
        catalog.name(),
        catalog.id().get()
    )
}

/// Stops on a feel that lacks a required part of a registered catalog
/// other than 0 (catalog 0's is [`Feel::fits`]'s), or holds a look whose
/// catalog is not the registered catalog of that id.
fn assert_covers(feel: &Feel, catalogs: &[&'static Catalog]) {
    for look in feel.catalog_looks() {
        let theirs = look.catalog();
        if let Some(ours) = catalogs.iter().find(|c| c.id() == theirs.id()) {
            if !std::ptr::eq(*ours, theirs) && ours.name() == theirs.name() {
                const_catalog(theirs);
            }
            assert!(
                std::ptr::eq(*ours, theirs),
                "the feel {:?} styles catalog {:?} (0x{:02X}), but the window registers catalog \
                 {:?} under that id",
                feel.name,
                theirs.name(),
                theirs.id().get(),
                ours.name()
            );
        }
    }
    for catalog in catalogs.iter().skip(1) {
        for spec in catalog.parts() {
            let part = Part::of(spec);
            assert!(
                !part.required() || feel.styles(part),
                "the feel {:?} has no row for {part:?}, a required part of catalog {:?} \
                 (0x{:02X}): give it with Feel::with_catalog",
                feel.name,
                catalog.name(),
                catalog.id().get()
            );
        }
    }
}

/// Write `entries` into the slots from `base`.
fn write(w: &mut impl ThemeWrite, base: u16, entries: &[PaletteEntry]) {
    w.write_palette(base, entries)
        .expect("a theme block fits below the app's slots");
}

/// Write `entries` immediately when `duration` is zero, or start a linear
/// premultiplied cross-fade over `duration` using [`Curve::EASE`].
#[inline]
fn write_or_fade(w: &mut impl ThemeWrite, base: u16, entries: &[PaletteEntry], duration: Duration) {
    if duration.is_zero() {
        write(w, base, entries);
    } else {
        fade(w, base, entries, duration);
    }
}

/// Cross-fade slots from `base` from the live palette mirror to `to` over
/// `duration` using [`Curve::EASE`].
#[cold]
#[inline(never)]
fn fade(w: &mut impl ThemeWrite, base: u16, to: &[PaletteEntry], duration: Duration) {
    w.fade_palette(base, to, duration, Curve::EASE)
        .expect("a theme block fits below the app's slots");
}

/// Hold `feel` in scope `id`.
fn hold(w: &mut impl ThemeWrite, id: StateId<Scope>, feel: &'static Feel) {
    w.update(id, |scope, marks| scope.hold(marks, feel));
}

/// The first of the next `len` slots for a fixed block, if they fit below
/// [`APP_SLOTS`].
fn take_block(reg: &mut Registry, len: usize) -> Option<u16> {
    let base = reg.next;
    let end = usize::from(base) + len;
    if end > usize::from(APP_SLOTS) {
        return None;
    }
    reg.next = u16::try_from(end).ok()?;
    Some(base)
}

/// `value`'s index in `list`, pushed if no equal one is there.
fn intern<T: PartialEq>(list: &mut Vec<T>, value: T) -> usize {
    if let Some(at) = list.iter().position(|v| *v == value) {
        return at;
    }
    list.push(value);
    list.len() - 1
}

/// A registry index as an id.
fn id(index: usize) -> u16 {
    u16::try_from(index).expect("fewer than 2^16 registered")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_core::anim::Curve;
    use kui_core::node::CatalogId;
    use kui_core::phase::{Config, Lease, Marks, Phases, StateId};
    use kui_records::{PaletteEntry, PaletteRangeError};

    use super::{ThemeWrite, sealed};
    use crate::catalog::Catalog;
    use crate::probe;
    use crate::theme::{ACCENT_TOKENS, AccentBlock, ColourSpec, FIXED_SLOTS, Ref, Srgb, Token};

    /// A lease that notes the slots each write or cross-fade starts at,
    /// and how many, before it passes them on.
    struct Noted<'a, 'l> {
        lease: &'a mut Lease<'l>,
        writes: Vec<(u16, usize)>,
    }

    impl sealed::Sealed for Noted<'_, '_> {}

    impl ThemeWrite for Noted<'_, '_> {
        fn update<S: Send + 'static, R>(
            &mut self,
            id: StateId<S>,
            write: impl FnOnce(&mut S, &mut Marks) -> R,
        ) -> Option<R> {
            self.lease.update(id, write)
        }

        fn write_palette(
            &mut self,
            first: u16,
            entries: &[PaletteEntry],
        ) -> Result<(), PaletteRangeError> {
            self.writes.push((first, entries.len()));
            self.lease.set_palette(first, entries)
        }

        fn fade_palette(
            &mut self,
            first: u16,
            to: &[PaletteEntry],
            duration: Duration,
            curve: Curve,
        ) -> Result<(), PaletteRangeError> {
            self.writes.push((first, to.len()));
            self.lease.fade_palette(first, to, duration, curve)
        }
    }

    /// Chrome colours only: a palette switch leaves them.
    static CHROME_COLOURS: [ColourSpec; 2] = [
        ColourSpec::token("ink", Token::Text),
        ColourSpec::mixed("soft", Ref::Local(0), 40, Ref::Token(Token::Bg)),
    ];
    static CHROME_ONLY: Catalog =
        Catalog::new(CatalogId::app(40), "chrome only", &[], &[]).with_colours(&CHROME_COLOURS);

    /// The same, with the mix over an accent token: it follows the palette.
    static TINT_COLOURS: [ColourSpec; 2] = [
        ColourSpec::token("ink", Token::Text),
        ColourSpec::mixed("tint", Ref::Local(0), 40, Ref::Token(Token::Accent)),
    ];
    static TINT: Catalog =
        Catalog::new(CatalogId::app(41), "tint", &[], &[]).with_colours(&TINT_COLOURS);

    /// A palette switch writes the extension only when a colour reaches an
    /// accent token. Writing a chrome-only extension again would publish
    /// nothing (its values are the same), so only the writes show it.
    #[test]
    fn a_palette_switch_writes_the_extension_only_when_it_follows() {
        let teal = probe::PALETTE
            .derive("teal")
            .with(Token::Accent, Srgb::hex(0x00_99_88));
        let accent = (AccentBlock::AMBIENT.base(), ACCENT_TOKENS);
        for (catalog, want) in [
            (&CHROME_ONLY, vec![accent]),
            (&TINT, vec![accent, (FIXED_SLOTS, 2)]),
        ] {
            let mut phases = Phases::new(Config::default(), || {}, ());
            let mut lease = phases.lease();
            let themes = probe::THEME.install_with(&mut lease, &[catalog]);
            let id = themes.add_palette(&mut lease, teal);
            let mut noted = Noted {
                lease: &mut lease,
                writes: Vec::new(),
            };
            assert!(themes.set_palette(&mut noted, id));
            assert_eq!(noted.writes, want, "{}", catalog.name());
        }
    }
}
