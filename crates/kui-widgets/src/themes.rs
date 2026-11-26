//! [`Themes`]: a window's registered schemes, palettes and feels, its
//! scopes, and the switches between them (ADR-055). The overview is on
//! [`Themes`], which the crate exports.

use kui_core::phase::{Action, ActionCx, Lease, Marks, StateId, Untracked};
use kui_records::{PaletteEntry, PaletteRangeError};
use kui_types::Color;

use crate::feel::Feel;
use crate::look::{Look, Scope, Theme};
use crate::theme::{
    ACCENT_TOKENS, APP_SLOTS, AccentBlock, CHROME_TOKENS, ChromeBlock, FIXED_SLOTS, Palette, Scheme,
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
    palettes: Vec<Palette>,
    feels: Vec<&'static Feel>,
    scheme: SchemeId,
    palette: PaletteId,
    feel: FeelId,
    /// The root's scope first.
    scopes: Vec<Scoped>,
    fixed: Vec<Fixed>,
    /// The first slot no fixed block holds.
    next: u16,
}

/// A scope, and the feel it holds: `None` follows the window's.
#[derive(Clone, Copy)]
struct Scoped {
    id: StateId<Scope>,
    feel: Option<FeelId>,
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
    /// A palette's accent solved under a scheme; `None` on either axis
    /// follows the window's.
    Accent {
        block: AccentBlock,
        palette: Option<PaletteId>,
        scheme: Option<SchemeId>,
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

    /// The accent entries of `palette` solved under `scheme`, each
    /// `None` naming the window's.
    fn accent_entries(
        &self,
        palette: Option<PaletteId>,
        scheme: Option<SchemeId>,
    ) -> [PaletteEntry; ACCENT_TOKENS] {
        let palette = &self.palettes[usize::from(palette.unwrap_or(self.palette).0)];
        palette.entries(&self.schemes[usize::from(scheme.unwrap_or(self.scheme).0)])
    }

    /// Fixed block `i`'s block and entries, when it is an accent block
    /// that follows the window's `axis`.
    fn following(
        &self,
        i: usize,
        axis: Axis,
    ) -> Option<(AccentBlock, [PaletteEntry; ACCENT_TOKENS])> {
        let Fixed::Accent {
            block,
            palette,
            scheme,
        } = self.fixed[i]
        else {
            return None;
        };
        let follows = match axis {
            Axis::Scheme => scheme.is_none(),
            Axis::Palette => palette.is_none(),
        };
        follows.then(|| (block, self.accent_entries(palette, scheme)))
    }

    /// Fixed block `i`'s block and entries when it is a mode-following chrome
    /// pair (`light: Some(_)`), picking `dark` or `light` from the window's
    /// current scheme polarity.
    fn following_chrome(&self, i: usize) -> Option<(ChromeBlock, [PaletteEntry; CHROME_TOKENS])> {
        let Fixed::Chrome {
            block,
            dark,
            light: Some(light),
        } = self.fixed[i]
        else {
            return None;
        };
        let target = if self.scheme().is_dark() { dark } else { light };
        Some((block, self.schemes[usize::from(target.0)].entries()))
    }
}

/// A window's themes, installed by [`Theme::install`]: a `Copy` handle
/// that registers schemes, palettes and feels, makes scopes and fixed
/// blocks, and switches what the window holds (ADR-055).
///
/// **Switches.** A scheme or palette switch is a palette write: a
/// scheme switch writes the ambient chrome and accent blocks, a palette
/// switch the ambient accent block, and each also writes the fixed
/// accent blocks that follow its axis. Neither re-records anything or
/// runs a lane; the next frame publishes the range and the renderer
/// repaints whole. A feel
/// switch writes the cells of each scope that follows the window's feel,
/// and only the cells whose recipe or layout is another (a recipe by
/// address, a layout by value; [`crate::Scope`]): Paint re-runs on the
/// readers of a changed recipe, Measure on the readers of a changed
/// layout, and nothing else runs.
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
/// ([`Self::layer_background`]), which the app passes as kui-app's
/// `WindowOptions::background` at startup. A scheme switch writes the
/// palette. The window's clear colour follows the scheme once the
/// renderer takes it from the `Bg` slot, which it does before the light
/// scheme lands.
///
/// [`Token::Bg`]: crate::Token::Bg
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_widgets::feel::{Finish, Part, Recipe};
/// use kui_widgets::probe::{FEEL, PALETTE, THEME};
/// use kui_widgets::theme::Srgb;
/// use kui_widgets::{Feel, Token};
///
/// static DENSE_KEY: Recipe = *FEEL.recipe(Part::Key, Finish::Neutral);
/// static DENSE: Feel = FEEL.derive("Dense").with(Part::Key, Finish::Neutral, &DENSE_KEY);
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
    /// Install `theme` ([`Theme::install`]).
    pub(crate) fn install(theme: &Theme, lease: &mut Lease<'_>) -> Self {
        assert_fits(theme.feel());
        let scheme = theme.scheme();
        let palette = theme.palette();
        write(lease, ChromeBlock::AMBIENT.base(), &scheme.entries());
        write(
            lease,
            AccentBlock::AMBIENT.base(),
            &palette.entries(&scheme),
        );
        let feel = theme.feel();
        let root = lease.insert_state(|cx| Scope::new(cx, feel));
        let reg = Registry {
            schemes: vec![scheme],
            palettes: vec![palette],
            feels: vec![feel],
            scheme: SchemeId::INSTALLED,
            palette: PaletteId::INSTALLED,
            feel: FeelId::INSTALLED,
            scopes: vec![Scoped {
                id: root,
                feel: None,
            }],
            fixed: Vec::new(),
            next: FIXED_SLOTS,
        };
        let state = lease.insert_state(|_| ThemeState {
            reg: Untracked::new(reg),
        });
        Self { state, root }
    }

    /// The root scope's look with the ambient blocks, which [`Self::root`]
    /// or [`crate::Root::set_look`] gives the window's root.
    pub const fn look(self) -> Look {
        Look::of(self.root)
    }

    /// The window's root showing `component` under the installed theme.
    pub const fn root<C: Component>(self, component: C) -> Root<C> {
        Root::with_look(component, self.look())
    }

    /// The registry's state, which an [`Action`] of a switch names.
    pub const fn state(self) -> StateId<ThemeState> {
        self.state
    }

    /// Register `feel`; registered already (the same static), its id.
    /// Registering allocates; switching does not.
    ///
    /// # Panics
    ///
    /// When `feel` does not fit ([`Feel::fits`]), or the window's themes
    /// were removed.
    pub fn add_feel(self, w: &mut impl ThemeWrite, feel: &'static Feel) -> FeelId {
        assert_fits(feel);
        self.with(w, |reg| {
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
        self.with(w, |reg| SchemeId(id(intern(&mut reg.schemes, scheme))))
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
    pub fn scheme(self, lease: &Lease<'_>) -> SchemeId {
        self.read(lease).scheme
    }

    /// The palette the window holds.
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
    pub fn palette(self, lease: &Lease<'_>) -> PaletteId {
        self.read(lease).palette
    }

    /// The feel the window holds (scopes with a feel of their own aside).
    ///
    /// # Panics
    ///
    /// When the window's themes were removed.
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
    pub fn layer_background(self, lease: &Lease<'_>) -> Color {
        self.read(lease).scheme().layer_background()
    }

    /// Hold scheme `scheme`: write the ambient chrome and accent blocks,
    /// each fixed accent block solved under the window's scheme, and (when
    /// [`Scheme::is_dark`] flips) each mode-following chrome pair
    /// ([`Self::fixed_chrome_pair`]). No record is written again and no lane
    /// runs; the window's clear colour follows once the renderer takes it from
    /// the `Bg` slot. Returns whether it changed anything: false for the
    /// scheme held, an id not registered, or when the window's themes were
    /// removed (as for each switch).
    pub fn set_scheme(self, w: &mut impl ThemeWrite, scheme: SchemeId) -> bool {
        let Some((chrome, accent, mode_flipped)) = self.try_with(w, |reg| {
            if usize::from(scheme.0) >= reg.schemes.len() || reg.scheme == scheme {
                return None;
            }
            let was_dark = reg.scheme().is_dark();
            reg.scheme = scheme;
            let mode_flipped = reg.scheme().is_dark() != was_dark;
            Some((
                reg.scheme().entries(),
                reg.accent_entries(None, None),
                mode_flipped,
            ))
        }) else {
            return false;
        };
        write(w, ChromeBlock::AMBIENT.base(), &chrome);
        write(w, AccentBlock::AMBIENT.base(), &accent);
        self.rewrite_following(w, Axis::Scheme, mode_flipped);
        true
    }

    /// Hold palette `palette`: write the ambient accent block and each
    /// fixed accent block in the window's palette again, as
    /// [`Self::set_scheme`] writes. Returns whether it changed anything.
    pub fn set_palette(self, w: &mut impl ThemeWrite, palette: PaletteId) -> bool {
        let Some(accent) = self.try_with(w, |reg| {
            if usize::from(palette.0) >= reg.palettes.len() || reg.palette == palette {
                return None;
            }
            reg.palette = palette;
            Some(reg.accent_entries(None, None))
        }) else {
            return false;
        };
        write(w, AccentBlock::AMBIENT.base(), &accent);
        self.rewrite_following(w, Axis::Palette, false);
        true
    }

    /// Write each fixed block that follows the window's `axis` (and, when
    /// `mode_flipped` is true on a scheme switch, each mode-following chrome
    /// pair): one registry read and one palette write per affected block.
    fn rewrite_following(self, w: &mut impl ThemeWrite, axis: Axis, mode_flipped: bool) {
        let blocks = self.with(w, |reg| reg.fixed.len());
        for i in 0..blocks {
            if let Some((block, entries)) = self.with(w, |reg| reg.following(i, axis)) {
                write(w, block.base(), &entries);
            } else if mode_flipped
                && let Some((block, entries)) = self.with(w, |reg| reg.following_chrome(i))
            {
                write(w, block.base(), &entries);
            }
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
        let held = self.with(lease, |reg| {
            let id = feel.unwrap_or(reg.feel);
            *reg.feels.get(usize::from(id.0)).expect("a registered feel")
        });
        let id = lease.insert_state(|cx| Scope::new(cx, held));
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
            let held = reg.schemes.get(usize::from(scheme.0))?;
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
            let entries = held.entries();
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
            let dark_scheme = reg.schemes.get(usize::from(dark.0))?;
            let light_scheme = reg.schemes.get(usize::from(light.0))?;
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
                dark_scheme.entries()
            } else {
                light_scheme.entries()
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
    /// - a pinned palette under the window's chrome: `under` `None`, so
    ///   its ink flips with the window's scheme.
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
        let (block, entries) = self.try_with(w, |reg| {
            if palette.is_none() && under.is_none() {
                return Some((AccentBlock::AMBIENT, None));
            }
            let known = palette.is_none_or(|p| usize::from(p.0) < reg.palettes.len())
                && under.is_none_or(|s| usize::from(s.0) < reg.schemes.len());
            if !known {
                return None;
            }
            let found = reg.fixed.iter().find_map(|fixed| match *fixed {
                Fixed::Accent {
                    block,
                    palette: p,
                    scheme: s,
                } if p == palette && s == under => Some(block),
                _ => None,
            });
            if let Some(block) = found {
                return Some((block, None));
            }
            let block = AccentBlock::at(take_block(reg, ACCENT_TOKENS)?);
            reg.fixed.push(Fixed::Accent {
                block,
                palette,
                scheme: under,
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
         or gives a focus ring a layer that is not a ring",
        feel.name
    );
}

/// Write `entries` into the slots from `base`.
fn write(w: &mut impl ThemeWrite, base: u16, entries: &[PaletteEntry]) {
    w.write_palette(base, entries)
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
