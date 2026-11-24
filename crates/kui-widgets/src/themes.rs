//! [`Themes`]: a window's registered schemes, palettes and feels, its
//! scopes, and the switches between them (ADR-055).
//!
//! **Switches.** A scheme or palette switch is a palette write: every
//! ambient block, and each fixed accent block on a scheme switch, is
//! written again, so it re-records nothing and runs no lane; the next
//! frame publishes the range and the renderer repaints whole. A feel
//! switch writes the cells of each scope that follows the window's feel,
//! and only the cells whose recipe or layout is another, by address
//! ([`crate::Scope`]): Paint re-runs on the readers of a changed recipe,
//! Measure on the readers of a changed layout, and nothing else runs.
//!
//! **Where from.** Each switch takes a [`ThemeWrite`]: the app's lease, a
//! handler's (`cx.lease()`), or a reducer's [`ActionCx`], so a button's
//! click switches a theme through an [`Action`] ([`Themes::feel_action`]
//! and its siblings). None allocates: the registry's vectors grow only
//! when something is registered.
//!
//! **Scopes.** [`Themes::add_scope`] makes another scope, holding its own
//! feel or following the window's; a view names a subtree under its look
//! with [`crate::Ui::look`]. Fixed blocks ([`Themes::fixed_chrome`],
//! [`Themes::fixed_accent`]) keep a subtree's colours apart from the
//! window's scheme or palette, through [`Look::with_chrome`] and
//! [`Look::with_accent`].
//!
//! **The layer background.** It is the scheme's [`Token::Bg`]
//! ([`Themes::layer_background`]), which the app passes as kui-app's
//! `WindowOptions::background` at startup. A scheme switch writes the
//! palette; the window's clear colour follows the scheme once the
//! renderer takes it from the `Bg` slot (F-350, before the light
//! scheme lands).

use kui_core::phase::{Action, ActionCx, Lease, Marks, StateId, Untracked};
use kui_records::{PaletteEntry, PaletteRangeError};
use kui_types::Color;

use crate::feel::Feel;
use crate::look::{Look, Scope, Theme};
use crate::theme::{ACCENT_TOKENS, APP_SLOTS, Block, CHROME_TOKENS, Palette, Scheme};

/// What a theme switch writes through: a lease (the app's, or a handler's
/// `cx.lease()`) or a reducer's [`ActionCx`].
pub trait ThemeWrite {
    /// Write state `id`, as [`Lease::update`] does.
    fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R>;

    /// Set palette slots from `first`, as [`Lease::set_palette`] does.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16.
    fn set_palette(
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

    fn set_palette(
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

    fn set_palette(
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

/// A fixed block and what it holds.
#[derive(Clone, Copy)]
enum Fixed {
    /// A scheme's chrome, for good.
    Chrome,
    /// A palette's accent, under the window's scheme.
    Accent(Block, PaletteId),
}

impl Registry {
    fn scheme(&self) -> &Scheme {
        &self.schemes[usize::from(self.scheme.0)]
    }
}

/// A window's themes, installed by [`Theme::install`]: a `Copy` handle
/// that registers schemes, palettes and feels, makes scopes and fixed
/// blocks, and switches what the window holds.
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_widgets::feel::{Finish, Part, Recipe};
/// use kui_widgets::theme::Srgb;
/// use kui_widgets::{Feel, Palette, Root, Scheme, Theme, Token};
///
/// static DENSE_KEY: Recipe = *Feel::RUBBER.recipe(Part::Key, Finish::Neutral);
/// static DENSE: Feel = Feel::RUBBER.derive("Dense").with(Part::Key, Finish::Neutral, &DENSE_KEY);
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
/// let themes = theme.install(&mut lease);
/// let dense = themes.add_feel(&mut lease, &DENSE);
/// let teal = themes.add_palette(&mut lease, Palette::PERSIMMON.derive("Teal").with(Token::Accent, Srgb::hex(0x00_99_88)));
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
        assert_fits(theme.feel);
        let scheme = theme.scheme;
        write(lease, Block::CHROME, &scheme.entries());
        write(lease, Block::ACCENT, &theme.palette.entries(&scheme));
        let feel = theme.feel;
        let root = lease.insert_state(|cx| Scope::new(cx, feel));
        let reg = Registry {
            schemes: vec![scheme],
            palettes: vec![theme.palette],
            feels: vec![feel],
            scheme: SchemeId::INSTALLED,
            palette: PaletteId::INSTALLED,
            feel: FeelId::INSTALLED,
            scopes: vec![Scoped {
                id: root,
                feel: None,
            }],
            fixed: Vec::new(),
            next: Block::FIXED,
        };
        let state = lease.insert_state(|_| ThemeState {
            reg: Untracked::new(reg),
        });
        Self { state, root }
    }

    /// The root scope's look with the ambient blocks, which
    /// [`crate::Root::set_look`] gives the window's root.
    pub const fn look(self) -> Look {
        Look::of(self.root)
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
    pub fn scheme(self, lease: &Lease<'_>) -> SchemeId {
        self.read(lease).scheme
    }

    /// The palette the window holds.
    pub fn palette(self, lease: &Lease<'_>) -> PaletteId {
        self.read(lease).palette
    }

    /// The feel the window holds (scopes with a feel of their own aside).
    pub fn feel(self, lease: &Lease<'_>) -> FeelId {
        self.read(lease).feel
    }

    /// The window's layer background: the held scheme's [`Token::Bg`]
    /// ([`Scheme::layer_background`]).
    ///
    /// [`Token::Bg`]: crate::Token::Bg
    pub fn layer_background(self, lease: &Lease<'_>) -> Color {
        self.read(lease).scheme().layer_background()
    }

    /// Hold scheme `scheme`: write the ambient chrome and accent blocks
    /// and each fixed accent block again. No record is written again and
    /// no lane runs; the window's clear colour follows once the renderer
    /// takes it from the `Bg` slot (F-350). Returns whether it changed
    /// anything: false for the scheme held, or an id not registered.
    pub fn set_scheme(self, w: &mut impl ThemeWrite, scheme: SchemeId) -> bool {
        let Some((chrome, accent)) = self.with(w, |reg| {
            let held = *reg.schemes.get(usize::from(scheme.0))?;
            if reg.scheme == scheme {
                return None;
            }
            reg.scheme = scheme;
            Some((held, reg.palettes[usize::from(reg.palette.0)]))
        }) else {
            return false;
        };
        write(w, Block::CHROME, &chrome.entries());
        write(w, Block::ACCENT, &accent.entries(&chrome));
        let mut i = 0;
        while let Some(fixed) = self.with(w, |reg| reg.fixed.get(i).copied()) {
            if let Fixed::Accent(block, palette) = fixed {
                let palette = self.with(w, |reg| reg.palettes[usize::from(palette.0)]);
                write(w, block, &palette.entries(&chrome));
            }
            i += 1;
        }
        true
    }

    /// Hold palette `palette`: write the ambient accent block again, as
    /// [`Self::set_scheme`] writes. Returns whether it changed anything.
    pub fn set_palette(self, w: &mut impl ThemeWrite, palette: PaletteId) -> bool {
        let Some((scheme, held)) = self.with(w, |reg| {
            let held = *reg.palettes.get(usize::from(palette.0))?;
            if reg.palette == palette {
                return None;
            }
            reg.palette = palette;
            Some((*reg.scheme(), held))
        }) else {
            return false;
        };
        write(w, Block::ACCENT, &held.entries(&scheme));
        true
    }

    /// Hold feel `feel` in every scope that follows the window's: each
    /// writes only its cells whose recipe or layout is another. Returns
    /// whether the window's feel changed: false for the feel held, or an
    /// id not registered.
    pub fn set_feel(self, w: &mut impl ThemeWrite, feel: FeelId) -> bool {
        let Some(held) = self.with(w, |reg| {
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
    /// whether `scope` is a scope of these themes and `feel` registered.
    pub fn set_scope_feel(
        self,
        w: &mut impl ThemeWrite,
        scope: Look,
        feel: Option<FeelId>,
    ) -> bool {
        let Some(id) = scope.scope_id() else {
            return false;
        };
        let Some(held) = self.with(w, |reg| {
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

    /// Remove `scope`'s scope, after the nodes that read it unmount (a
    /// read of a removed scope stops). Returns whether it was one of
    /// these themes' scopes; the root's is never removed.
    pub fn remove_scope(self, lease: &mut Lease<'_>, scope: Look) -> bool {
        let Some(id) = scope.scope_id().filter(|&id| id != self.root) else {
            return false;
        };
        let found = self.with(lease, |reg| {
            let at = reg.scopes.iter().position(|scoped| scoped.id == id)?;
            reg.scopes.remove(at);
            Some(())
        });
        found.is_some() && lease.remove_state(id)
    }

    /// A chrome block holding scheme `scheme`'s values for good: a
    /// switch of the window's scheme leaves it, so a subtree whose look
    /// takes it ([`Look::with_chrome`]) keeps its colours (an always-dark
    /// strip). `None` for an id not registered, or when no room is left
    /// below [`APP_SLOTS`].
    pub fn fixed_chrome(self, w: &mut impl ThemeWrite, scheme: SchemeId) -> Option<Block> {
        let (block, held) = self.with(w, |reg| {
            let held = *reg.schemes.get(usize::from(scheme.0))?;
            let block = take_block(reg, CHROME_TOKENS)?;
            reg.fixed.push(Fixed::Chrome);
            Some((block, held))
        })?;
        write(w, block, &held.entries());
        Some(block)
    }

    /// An accent block holding palette `palette` under the window's
    /// scheme: a palette switch leaves it, a scheme switch writes it again
    /// (the ink flips with the scheme). A subtree takes it with
    /// [`Look::with_accent`]. `None` for an id not registered, or when no
    /// room is left below [`APP_SLOTS`].
    pub fn fixed_accent(self, w: &mut impl ThemeWrite, palette: PaletteId) -> Option<Block> {
        let (block, held, scheme) = self.with(w, |reg| {
            let held = *reg.palettes.get(usize::from(palette.0))?;
            let block = take_block(reg, ACCENT_TOKENS)?;
            reg.fixed.push(Fixed::Accent(block, palette));
            Some((block, held, *reg.scheme()))
        })?;
        write(w, block, &held.entries(&scheme));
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

/// Write `entries` into `block`'s slots.
fn write(w: &mut impl ThemeWrite, block: Block, entries: &[PaletteEntry]) {
    w.set_palette(block.base(), entries)
        .expect("a theme block fits below the app's slots");
}

/// Hold `feel` in scope `id`.
fn hold(w: &mut impl ThemeWrite, id: StateId<Scope>, feel: &'static Feel) {
    w.update(id, |scope, marks| scope.hold(marks, feel));
}

/// The next `len` slots for a fixed block, if they fit below
/// [`APP_SLOTS`].
fn take_block(reg: &mut Registry, len: usize) -> Option<Block> {
    let base = reg.next;
    let end = usize::from(base) + len;
    if end > usize::from(APP_SLOTS) {
        return None;
    }
    reg.next = u16::try_from(end).ok()?;
    Some(Block::at(base))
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
