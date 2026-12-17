//! [`App`]: one window on a theme, opened in one call (F-422).
//!
//! It lives in the facade because it is the one crate that sees both
//! kui-app's [`kui_app::run`] and kui-widgets' [`Theme`]: kui-app does not
//! depend on kui-widgets.
//!
//! **Cost.** All of it is start-up: the options are built once, the theme
//! is installed once, and the window's root ([`AppRoot`]) adds one deck
//! node that runs no lane on a steady frame.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kui_app::{
    GpuPrewarm, ProcessActivity, RendererCapacity, RunError, SessionOptions, SetupCx,
    SystemColorScheme, WindowOptions,
};
use kui_core::phase::Config;
use kui_text::{FontLibrary, FontLibraryBuilder, StyleId, SystemFonts, TextStyle};
use kui_types::icon::IconSet;
use kui_types::{CheckedBar, Size};
use kui_widgets::{
    AppRoot, Catalog, ChromeBlock, Component, GlyphRoles, SchemeId, Theme, Themes, TipHost, Token,
};

/// The palette slot an [`App`]'s background follows by default (`F-350`).
///
/// It is the ambient scheme's [`Token::Bg`], so a scheme switch or fade
/// moves the window's clear colour, its native background and its layer's
/// with the palette, and no record is written again.
pub const DEFAULT_CLEAR_SLOT: u16 = ChromeBlock::AMBIENT.base() + Token::Bg as u16;

/// A window on `theme`, opened by [`Self::run`].
///
/// The theme sets the window's background, its clear colour, its palette
/// and its text, so an app writes none of them, nor the deck node under its
/// view ([`AppRoot`]). The background follows the scheme the window holds
/// ([`DEFAULT_CLEAR_SLOT`], [`Self::clear_slot`]):
///
/// ```no_run
/// use kui::prelude::*;
///
/// #[derive(PartialEq)]
/// struct Hello;
///
/// impl Component for Hello {
///     fn view(&self, ui: &mut Ui<'_>) {
///         ui.add(Divider::horizontal());
///     }
/// }
///
/// # #[cfg(feature = "default-theme")]
/// fn main() -> Result<(), RunError> {
///     App::new(kui::theme_rubber::THEME)
///         .title("Hello")
///         .size(640.0, 400.0)
///         .resizable(true)
///         .run(|_cx| Hello)
/// }
/// # #[cfg(not(feature = "default-theme"))]
/// # fn main() {}
/// ```
#[derive(Debug, Clone)]
#[must_use]
pub struct App {
    theme: Theme,
    title: String,
    size: Size,
    min_size: Option<Size>,
    max_size: Option<Size>,
    resizable: bool,
    fonts: Option<Arc<FontLibrary>>,
    styles: Vec<TextStyle>,
    config: Config,
    clear_slot: Option<u16>,
    /// The bar [`Self::menu_bar`] set; `None` keeps `config`'s.
    menu_bar: Option<&'static CheckedBar>,
    process_activity: ProcessActivity,
    gpu_prewarm: GpuPrewarm,
    /// The catalogs [`Self::catalog`] registered, in order.
    catalogs: Vec<&'static Catalog>,
    /// The window's session ([`Self::session`]).
    session: Option<SessionOptions>,
}

/// The catalogs every window registers: the chart catalog with the
/// `chart` feature.
fn default_catalogs() -> Vec<&'static Catalog> {
    #[cfg(feature = "chart")]
    {
        vec![&kui_chart::CATALOG]
    }
    #[cfg(not(feature = "chart"))]
    {
        Vec::new()
    }
}

impl App {
    /// A window on `theme`: its background, clear colour, palette and
    /// text. Its title, size, size limits, resizability, menu bar,
    /// process activity and GPU pre-warm start as
    /// [`WindowOptions::default`]'s; its session as [`Self::session`]
    /// says.
    pub fn new(theme: Theme) -> Self {
        let WindowOptions {
            title,
            size,
            min_size,
            max_size,
            resizable,
            config,
            process_activity,
            gpu_prewarm,
            ..
        } = WindowOptions::default();
        Self {
            menu_bar: None,
            process_activity,
            gpu_prewarm,
            theme,
            title,
            size,
            min_size,
            max_size,
            resizable,
            fonts: None,
            styles: Vec::new(),
            config,
            clear_slot: Some(DEFAULT_CLEAR_SLOT),
            catalogs: default_catalogs(),
            session: cfg!(feature = "persist").then(SessionOptions::default),
        }
    }

    /// Register `catalog`: its parts and kinds, so its widgets draw under
    /// the theme. Catalog 0 ([`kui_widgets::WIDGETS`]) is always registered,
    /// and with the `chart` feature the chart catalog (`kui::chart::CATALOG`);
    /// register the panels catalog ([`kui_widgets::panels::CATALOG`])
    /// to draw its parts, and an app's own catalogs the same way. A catalog
    /// already registered is not added again. The list is frozen when the
    /// window installs its theme: a part of a catalog not registered stops
    /// a debug build when drawn.
    ///
    /// # Panics
    ///
    /// When the window opens: if two registered catalogs share an id, or
    /// the theme's feel lacks a required part of a registered catalog
    /// ([`Theme::install_with`]).
    pub fn catalog(mut self, catalog: &'static Catalog) -> Self {
        if !self.catalogs.iter().any(|c| std::ptr::eq(*c, catalog)) {
            self.catalogs.push(catalog);
        }
        self
    }

    /// The window's title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// The window's content size, in points.
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = Size::new(width, height);
        self
    }

    /// The smallest content size the user can resize the window to, in
    /// points ([`WindowOptions::min_size`]). The window opens at its size
    /// raised to it; a window that is not [`Self::resizable`] only does
    /// that.
    pub const fn min_size(mut self, width: f32, height: f32) -> Self {
        self.min_size = Some(Size::new(width, height));
        self
    }

    /// The largest content size the user can resize the window to, in
    /// points ([`WindowOptions::max_size`]). The window opens at its size
    /// lowered to it.
    pub const fn max_size(mut self, width: f32, height: f32) -> Self {
        self.max_size = Some(Size::new(width, height));
        self
    }

    /// Whether the user can resize the window.
    pub fn resizable(mut self, yes: bool) -> Self {
        self.resizable = yes;
        self
    }

    /// Fonts other than the curated system set, which a window opens with
    /// when no other is given (tests pass the bundled face). They hold the
    /// icon sets of the theme and of the app's catalogs
    /// ([`FontLibraryBuilder::icon_sets`]), which the curated set is given
    /// by itself.
    pub fn fonts(mut self, fonts: Arc<FontLibrary>) -> Self {
        self.fonts = Some(fonts);
        self
    }

    /// The app's own text styles, in place of any given before: the id of
    /// style `i` is [`Self::style_id`] of `i`.
    ///
    /// The styles are declared when the options are built
    /// ([`Theme::text_config`]), which panics if two are equal: each is
    /// named by its position.
    pub fn styles(mut self, styles: &[TextStyle]) -> Self {
        self.styles.clear();
        self.styles.extend_from_slice(styles);
        self
    }

    /// The phases' settings (the node and row capacities among them). The
    /// window's text is the theme's and the app's styles, whatever text
    /// `config` holds. Its menu bar is `config`'s unless the app set one
    /// with [`Self::menu_bar`], before or after this.
    pub fn config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// The palette slot the window's background follows
    /// ([`WindowOptions::clear_slot`]): [`DEFAULT_CLEAR_SLOT`], the
    /// scheme's background, unless set. `None` keeps the window's opening
    /// background (the theme's, or the one [`Setup::follow_system`] opens
    /// on) for its life, whatever scheme it holds.
    pub const fn clear_slot(mut self, slot: Option<u16>) -> Self {
        self.clear_slot = slot;
        self
    }

    /// The app's menu bar, the process's, in place of the standard one
    /// ([`CheckedBar::STANDARD`]: the app menu, Edit and Window) and of the
    /// one a [`Self::config`] holds, whichever is set first. A bar is
    /// checked when it is made: [`kui_types::assert_bar`] in a `const`
    /// fails the build on one that breaks a rule. An app's item sends its
    /// [`Command::App`](kui_types::Command::App) down the key window's key
    /// route. Its gated items start enabled and its checkable items
    /// unchecked; a window sets them with
    /// [`Lease::set_command_enabled`](kui_core::phase::Lease::set_command_enabled)
    /// and
    /// [`Lease::set_command_checked`](kui_core::phase::Lease::set_command_checked).
    /// The bits are per window: the menu shows the key window's.
    pub const fn menu_bar(mut self, bar: &'static CheckedBar) -> Self {
        self.menu_bar = Some(bar);
        self
    }

    /// Whether the process stays out of App Nap while it runs, and how
    /// far: [`ProcessActivity::Off`] unless set. The value is the
    /// process's; the newest write wins. Stored only: the host acts on it
    /// from MT-26b.
    pub const fn process_activity(mut self, activity: ProcessActivity) -> Self {
        self.process_activity = activity;
        self
    }

    /// Whether the host wakes the GPU just before each frame the window's
    /// pacer plans, so the frame's GPU work starts at once (F-841):
    /// [`GpuPrewarm::Off`] unless set, which never wakes it and plans every
    /// frame with the GPU's late start in it. On, the pacer switches it off
    /// for a while on its own when the frames it misses cost repeats
    /// (F-856), and the host leaves it off in Low Power Mode; its power cost
    /// is still to be measured (F-841 P5).
    pub const fn gpu_prewarm(mut self, prewarm: GpuPrewarm) -> Self {
        self.gpu_prewarm = prewarm;
        self
    }

    /// The window's session ([`WindowOptions::session`], design 1.12
    /// §3.7-3.8): where the window was (its frame, display, zoom and full
    /// screen) and the values its views remember
    /// ([`Lease::remember_slot`](kui_core::phase::Lease::remember_slot)),
    /// kept in the app's data folder under the session's role, and put
    /// back at the next launch before the window's first frame.
    ///
    /// With the `persist` feature (on by default) the window keeps the
    /// app's one session, [`SessionOptions::default`] (role `"main"`,
    /// epoch 0), unless set: an app keeps its window's place and its
    /// views' values without a line of its own. Give a new epoch when what
    /// the remembered values mean changes (the last run's are then
    /// dropped); `None` keeps nothing. `KUI_SESSION=off` in the environment
    /// turns it off for one run (measuring runs and window tests open at
    /// their own place).
    ///
    /// Without `persist` it is `None` unless set, and a session set is not
    /// kept unless something else turns on kui-app's `session`: kui-app
    /// warns as the window opens.
    pub fn session(mut self, session: Option<SessionOptions>) -> Self {
        self.session = session;
        self
    }

    /// The id of the app's style `i` ([`Self::styles`]).
    #[must_use]
    pub const fn style_id(i: u16) -> StyleId {
        StyleId::at(i)
    }

    /// The options [`Self::run`] opens its window with: for the headless
    /// harness (`kui::testing::Harness::with_options`).
    ///
    /// # Panics
    ///
    /// When two of the app's styles are equal ([`Self::styles`]), the
    /// app's [`Self::fonts`] lack an icon set of its theme or its catalogs,
    /// or they cannot draw an icon its theme's glyph roles name
    /// ([`GlyphRoles::missing_in`]).
    #[must_use]
    pub fn options(&self) -> WindowOptions {
        let sets = self.icon_sets();
        let fonts = match &self.fonts {
            Some(fonts) => {
                for set in &sets {
                    assert!(
                        fonts.icon_sets().any(|held| std::ptr::eq(held, *set)),
                        "App::fonts: the fonts lack icon set {:?}, which the theme or a catalog \
                         of the app's draws from: give it to FontLibraryBuilder::icon_sets",
                        set.name
                    );
                }
                Arc::clone(fonts)
            }
            None => system_fonts(&sets),
        };
        if let Some(roles) = self.theme.feel().glyphs()
            && let Some((glyph, weight)) = roles.missing_in(&fonts)
        {
            panic!(
                "the theme's glyph role {glyph:?} names {:?}, which the fonts cannot draw in \
                 {weight:?} nor in any weight its set falls back to (Regular, Bold, Fill)",
                roles.icon(glyph)
            );
        }
        let text = self.theme.text_config(fonts, &self.styles);
        WindowOptions {
            title: self.title.clone(),
            size: self.size,
            min_size: self.min_size,
            max_size: self.max_size,
            resizable: self.resizable,
            config: Config {
                menu_bar: self.menu_bar.unwrap_or(self.config.menu_bar),
                ..self.config.clone().with_text(text)
            },
            capacity: RendererCapacity::default(),
            background: self.theme.layer_background(),
            clear_slot: self.clear_slot,
            process_activity: self.process_activity,
            gpu_prewarm: self.gpu_prewarm,
            session: self.session.clone(),
        }
    }

    /// The icon sets the window draws from: the theme's, then each
    /// registered catalog's, each once. Each carries its licence's text,
    /// which an app that ships the set shows or ships with itself.
    #[must_use]
    pub fn icon_sets(&self) -> Vec<&'static IconSet> {
        let mut sets: Vec<&'static IconSet> = Vec::new();
        let theme = self.theme.feel().glyphs().map_or(&[][..], GlyphRoles::sets);
        let catalogs = self.catalogs.iter().flat_map(|catalog| catalog.icons());
        for &set in theme.iter().chain(catalogs) {
            if !sets.iter().any(|known| std::ptr::eq(*known, set)) {
                sets.push(set);
            }
        }
        sets
    }

    /// Each icon set's name and the licence its faces ship under
    /// ([`Self::icon_sets`]), for the app's notices: an app that ships a
    /// set shows its licence or ships it beside itself.
    pub fn licences(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        (self.icon_sets().into_iter()).map(|set| (set.name, set.licence))
    }

    /// The window's root, which [`Self::run`] builds as its window opens:
    /// the theme installed, `root` run with a [`Setup`], and its component
    /// on the deck ([`AppRoot`]), whose tooltips follow the app's active
    /// state ([`TipHost::set_app_active`]). For the headless harness, with
    /// [`Self::options`].
    pub fn setup<C: Component>(
        &self,
        cx: &mut SetupCx<'_>,
        root: impl FnOnce(&mut Setup<'_, '_>) -> C,
    ) -> AppRoot<C> {
        let themes = self.theme.install_with(cx, &self.catalogs);
        cx.on_app_active(TipHost::set_app_active);
        let component = root(&mut Setup { cx, themes });
        AppRoot::new(themes, component)
    }

    /// Open the window and run it until it closes ([`kui_app::run`]): its
    /// root is [`Self::setup`]'s.
    ///
    /// # Errors
    ///
    /// As [`kui_app::run`]: no GPU device, no event loop, a window that
    /// could not be opened, or a UI thread that panicked.
    ///
    /// # Panics
    ///
    /// As [`Self::options`].
    pub fn run<C: Component>(
        self,
        root: impl FnOnce(&mut Setup<'_, '_>) -> C + 'static,
    ) -> Result<(), RunError> {
        let options = self.options();
        kui_app::run(options, move |cx| self.setup(cx, root))
    }
}

/// What an [`App`]'s root closure works with before the first frame: the
/// window's [`SetupCx`] (and through it the window's lease) by deref, and
/// the handle of the theme it installed.
///
/// Through the lease it claims the values its views remember, reads the
/// ones the last launch saved and writes them
/// ([`remember_slot`](kui_core::phase::Lease::remember_slot),
/// [`restored`](kui_core::phase::Lease::restored),
/// [`remember`](kui_core::phase::Lease::remember)); the window's session
/// keeps them across launches ([`App::session`]):
///
/// ```no_run
/// use kui::prelude::*;
///
/// /// The ledger's split, a fraction of the window's width.
/// const SPLIT: RememberKey = RememberKey::new("ledger.split");
///
/// #[derive(PartialEq)]
/// struct Ledger {
///     split: f64,
/// }
///
/// impl Component for Ledger {
///     fn view(&self, ui: &mut Ui<'_>) {
///         ui.add(Divider::vertical());
///     }
/// }
///
/// # #[cfg(feature = "default-theme")]
/// fn main() -> Result<(), RunError> {
///     App::new(kui::theme_rubber::THEME).run(|setup| {
///         let slot = setup.remember_slot(SPLIT, 0);
///         // A value read back from the file is untrusted: clamp it.
///         let split = (setup.restored(slot))
///             .and_then(Remembered::as_f64)
///             .map_or(0.3, |at| at.clamp(0.1, 0.9));
///         setup.remember(slot, Remembered::Num(split));
///         Ledger { split }
///     })
/// }
/// # #[cfg(not(feature = "default-theme"))]
/// # fn main() {}
/// ```
pub struct Setup<'a, 'w> {
    cx: &'a mut SetupCx<'w>,
    themes: Themes,
}

impl Setup<'_, '_> {
    /// The installed theme's handle: it registers more schemes, palettes
    /// and feels, and switches them.
    #[must_use]
    pub const fn themes(&self) -> Themes {
        self.themes
    }

    /// Hold scheme `dark` or `light` as the OS colour scheme is, now and on
    /// each change (`WT2`, `F-219`): the window opens on the chosen
    /// scheme's background (at once, whatever [`Themes::crossfade`] holds),
    /// the theme's schemes switch (or fade, at [`Themes::crossfade`]) with
    /// the OS, and with
    /// [`DEFAULT_CLEAR_SLOT`] so does the window's background. A motion or
    /// power change switches nothing, so a scheme the app chose since
    /// stays until the OS scheme next changes. It composes with the
    /// window's other appearance handlers, in registration order.
    pub fn follow_system(&mut self, dark: SchemeId, light: SchemeId) {
        let themes = self.themes;
        let pick = move |scheme| match scheme {
            SystemColorScheme::Dark => dark,
            SystemColorScheme::Light => light,
        };
        let now = pick(self.cx.system_color_scheme());
        let _ = themes.switch_scheme_over(self.cx.lease(), now, Duration::ZERO);
        // The window opens on the scheme's background, not the installed
        // one's, before its first frame.
        let background = themes.layer_background(self.cx.lease());
        self.cx.set_background(background);
        self.cx.on_color_scheme(move |cx| {
            let next = pick(cx.system_color_scheme());
            let _ = themes.set_scheme(cx.lease(), next);
        });
    }
}

impl<'w> Deref for Setup<'_, 'w> {
    type Target = SetupCx<'w>;

    fn deref(&self) -> &Self::Target {
        self.cx
    }
}

impl DerefMut for Setup<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.cx
    }
}

/// The fonts built for each list of icon sets asked for, with that list:
/// most processes ask for one, a few for one per catalog mix.
type Built = Mutex<Vec<(Vec<&'static IconSet>, Arc<FontLibrary>)>>;

/// The most lists [`held`] keeps: past them, the list asked for longest
/// ago gives way, so a process that asks for many keeps a bounded few.
const LISTS: usize = 8;

/// The curated system fonts with icon sets `sets`, built once per process
/// for each list asked for.
fn system_fonts(sets: &[&'static IconSet]) -> Arc<FontLibrary> {
    static BUILT: Built = Mutex::new(Vec::new());
    held(&BUILT, sets, || {
        let builder = FontLibraryBuilder::default().system_fonts(SystemFonts::Curated);
        Arc::new(builder.icon_sets(sets).build())
    })
}

/// The fonts `kept` holds for exactly `sets`, in its order, or those
/// `make` builds, kept for the next ask (at most [`LISTS`] lists, the one
/// asked for longest ago giving way). The lock is held while they are
/// built, so two windows asking for one list at once build it once, and a
/// window asking for another list waits for that build: a window's
/// options are built once, off the frame path.
fn held(
    kept: &Built,
    sets: &[&'static IconSet],
    make: impl FnOnce() -> Arc<FontLibrary>,
) -> Arc<FontLibrary> {
    let mut built = kept.lock().unwrap_or_else(PoisonError::into_inner);
    let same = |held: &[&'static IconSet]| {
        held.len() == sets.len()
            && held
                .iter()
                .zip(sets)
                .all(|(held, set)| std::ptr::eq(*held, *set))
    };
    if let Some(at) = built.iter().position(|(held, _)| same(held)) {
        // Asked for again: now the last to give way.
        let hit = built.remove(at);
        let fonts = Arc::clone(&hit.1);
        built.push(hit);
        return fonts;
    }
    let fonts = make();
    if built.len() == LISTS {
        built.remove(0);
    }
    built.push((sets.to_vec(), Arc::clone(&fonts)));
    fonts
}

#[cfg(all(test, feature = "default-theme"))]
mod tests {
    use std::sync::Arc;

    use kui_app::{GpuPrewarm, ProcessActivity, RendererCapacity, SessionOptions, WindowOptions};
    use kui_core::phase::Config;
    use kui_text::{FontLibraryBuilder, TextStyle};
    use kui_types::{CheckedBar, CommandId, Item, Menu, Size, assert_bar};
    use kui_widgets::{ChromeBlock, Theme, Token};

    use super::{App, Built, DEFAULT_CLEAR_SLOT, held};

    const THEME: Theme = kui_theme_rubber::THEME;

    /// A library of `sets` alone, with a face of the first set (the first
    /// weight this build links) as its one text face: what the cache keeps
    /// is its subject, so no test of it scans the host's fonts.
    fn bare(sets: &[&'static kui_types::icon::IconSet]) -> Arc<kui_text::FontLibrary> {
        let face = (kui_types::icon::IconWeight::NEAREST.iter())
            .find_map(|&weight| sets[0].face(weight))
            .expect("a linked face");
        let builder = FontLibraryBuilder::default()
            .system_fonts(kui_text::SystemFonts::None)
            .font_data(face);
        Arc::new(builder.icon_sets(sets).build())
    }

    fn no_fonts() -> Arc<kui_text::FontLibrary> {
        let builder = FontLibraryBuilder::default();
        let icons = THEME.feel().glyphs().expect("the theme's icons");
        Arc::new(builder.icon_sets(icons.sets()).build())
    }

    #[test]
    fn the_options_are_the_app_s_window_on_the_theme_s_background() {
        let fonts = no_fonts();
        let options = App::new(THEME)
            .title("probe")
            .size(320.0, 200.0)
            .resizable(false)
            .fonts(Arc::clone(&fonts))
            .options();
        assert_eq!(options.title, "probe");
        assert_eq!(options.size, Size::new(320.0, 200.0));
        assert!(!options.resizable);
        assert_eq!(options.background, THEME.layer_background());
        assert_ne!(
            options.background,
            WindowOptions::default().background,
            "control: the default background is not the theme's"
        );
        assert_eq!(options.capacity, RendererCapacity::default());
        assert_eq!(
            options.clear_slot,
            Some(DEFAULT_CLEAR_SLOT),
            "the background follows the scheme's"
        );
        assert_eq!(WindowOptions::default().clear_slot, None, "control");
        let text = options.config.text.expect("the window's text");
        assert!(Arc::ptr_eq(&text.fonts, &fonts), "the fonts given");
        assert!(text.styles.styles().is_empty(), "no styles but the app's");

        let defaults = App::new(THEME).options();
        let window = WindowOptions::default();
        assert_eq!(
            (defaults.title, defaults.size, defaults.resizable),
            (window.title, window.size, window.resizable),
            "a window's defaults when the app sets none"
        );
        assert_eq!(
            (defaults.min_size, defaults.max_size),
            (window.min_size, window.max_size),
            "no size limits when the app sets none"
        );
        assert_eq!(
            defaults.gpu_prewarm, window.gpu_prewarm,
            "the window's GPU pre-warm (F-841)"
        );
    }

    /// The app's menu bar and its process activity reach the window's
    /// options: the bar whatever bar a later `config` holds, and a bar
    /// given only through `config` when the app sets none. The standard
    /// bar and no activity when the app sets neither.
    #[test]
    fn the_menu_bar_and_the_activity_reach_the_options() {
        const BAR: CheckedBar = assert_bar(&[
            Menu::app(&[]),
            Menu::new("Format", &[Item::new("Bold", CommandId(1)).gated()]),
            Menu::Edit,
            Menu::Window,
        ]);
        assert_ne!(BAR, CheckedBar::STANDARD, "control: another bar");
        let options = App::new(THEME)
            .fonts(no_fonts())
            .menu_bar(&BAR)
            .process_activity(ProcessActivity::LatencyCritical)
            .gpu_prewarm(GpuPrewarm::On)
            .config(Config::default())
            .options();
        assert_eq!(*options.config.menu_bar, BAR, "the app's bar");
        assert_eq!(options.process_activity, ProcessActivity::LatencyCritical);
        assert_eq!(
            options.gpu_prewarm,
            GpuPrewarm::On,
            "the app's pre-warm (F-841)"
        );
        let config = Config {
            menu_bar: &BAR,
            ..Config::default()
        };
        let through_config = App::new(THEME).fonts(no_fonts()).config(config).options();
        assert_eq!(*through_config.config.menu_bar, BAR, "the config's bar");
        let both = App::new(THEME)
            .fonts(no_fonts())
            .config(through_config.config)
            .menu_bar(&CheckedBar::STANDARD)
            .options();
        assert_eq!(
            *both.config.menu_bar,
            CheckedBar::STANDARD,
            "the app's over it"
        );
        let defaults = App::new(THEME).fonts(no_fonts()).options();
        assert_eq!(*defaults.config.menu_bar, CheckedBar::STANDARD);
        assert_eq!(defaults.process_activity, ProcessActivity::Off);
        assert_eq!(defaults.gpu_prewarm, GpuPrewarm::Off);
    }

    /// With `persist` (on by default) the window keeps the app's one
    /// session with no line of the app's; `session` sets another, or none.
    /// Without it, none unless set.
    #[test]
    fn the_window_keeps_the_app_s_session_with_persist_unless_set() {
        let defaults = App::new(THEME).fonts(no_fonts()).options();
        assert_eq!(
            defaults.session,
            cfg!(feature = "persist").then(SessionOptions::default)
        );
        assert_eq!(
            SessionOptions::default(),
            SessionOptions {
                role: "main".to_owned(),
                epoch: 0
            }
        );
        assert_eq!(
            WindowOptions::default().session,
            None,
            "control: a window's own default keeps none"
        );
        let inspector = SessionOptions {
            role: "inspector".to_owned(),
            epoch: 2,
        };
        let set = App::new(THEME)
            .fonts(no_fonts())
            .session(Some(inspector.clone()))
            .options();
        assert_eq!(set.session, Some(inspector));
        let none = App::new(THEME).fonts(no_fonts()).session(None).options();
        assert_eq!(none.session, None);
    }

    /// A1: the app's size limits reach the window's options as given (the
    /// runner clamps the size into them).
    #[test]
    fn the_size_limits_reach_the_options() {
        let options = App::new(THEME)
            .fonts(no_fonts())
            .min_size(480.0, 320.0)
            .max_size(1600.0, 1200.0)
            .options();
        assert_eq!(options.min_size, Some(Size::new(480.0, 320.0)));
        assert_eq!(options.max_size, Some(Size::new(1600.0, 1200.0)));
        let floor = App::new(THEME)
            .fonts(no_fonts())
            .min_size(480.0, 320.0)
            .options();
        assert_eq!(
            (floor.min_size, floor.max_size),
            (Some(Size::new(480.0, 320.0)), None),
            "control: a minimum alone sets no maximum"
        );
    }

    /// F-350: the default slot is the ambient scheme's `Bg`, and an app
    /// may keep its background fixed or follow another slot.
    #[test]
    fn the_background_follows_the_ambient_bg_slot_unless_the_app_says_otherwise() {
        assert_eq!(
            DEFAULT_CLEAR_SLOT,
            ChromeBlock::AMBIENT.base() + Token::Bg as u16
        );
        let fixed = App::new(THEME).fonts(no_fonts()).clear_slot(None).options();
        assert_eq!(fixed.clear_slot, None);
        let other = App::new(THEME)
            .fonts(no_fonts())
            .clear_slot(Some(42))
            .options();
        assert_eq!(other.clear_slot, Some(42));
    }

    #[test]
    fn style_i_is_style_id_i_and_new_styles_replace_the_old() {
        let styles = [
            TextStyle::default().font_size(18.0).bold(),
            TextStyle::default().font_size(14.0),
            TextStyle::default().font_size(12.0).max_lines(1),
        ];
        let options = App::new(THEME)
            .fonts(no_fonts())
            .styles(&[TextStyle::default().font_size(40.0)])
            .styles(&styles)
            .options();
        let text = options.config.text.expect("the window's text");
        assert_eq!(
            text.styles.styles(),
            &styles[..],
            "the last styles given, in order"
        );
        for (i, style) in (0_u16..).zip(&styles) {
            let id = App::style_id(i);
            assert_eq!(id.index(), usize::from(i));
            assert_eq!(&text.styles.styles()[id.index()], style);
        }
    }

    #[test]
    #[should_panic(expected = "declare each style once")]
    fn two_equal_styles_are_refused() {
        let style = TextStyle::default().font_size(14.0);
        let _ = App::new(THEME)
            .fonts(no_fonts())
            .styles(&[style, TextStyle::default(), style])
            .options();
    }

    #[test]
    fn the_config_given_is_kept_with_the_app_s_text() {
        let config = kui_core::phase::Config {
            nodes: 77,
            ..kui_core::phase::Config::default()
        };
        let options = App::new(THEME).fonts(no_fonts()).config(config).options();
        assert_eq!(options.config.nodes, 77);
        assert!(options.config.text.is_some());
    }

    /// Each list of icon sets is built once and given again on the next
    /// ask, the first list as any later one, and a list in another order
    /// is another list.
    #[test]
    fn each_list_of_icon_sets_has_its_fonts_built_once() {
        let built: Built = std::sync::Mutex::new(Vec::new());
        let theme = THEME.feel().glyphs().expect("the theme's icons").sets()[0];
        // The same faces under another id: another set.
        let copy: &'static kui_types::icon::IconSet =
            Box::leak(Box::new(kui_types::icon::IconSet {
                id: kui_types::catalog::CatalogId::app(9),
                name: "a copy",
                ..*theme
            }));
        let builds = std::cell::Cell::new(0);
        let ask = |sets: &[&'static kui_types::icon::IconSet]| {
            held(&built, sets, || {
                builds.set(builds.get() + 1);
                bare(sets)
            })
        };
        let one = ask(&[theme]);
        let both = ask(&[theme, copy]);
        let turned = ask(&[copy, theme]);
        assert_eq!(builds.get(), 3);
        assert!(
            Arc::ptr_eq(&ask(&[theme, copy]), &both),
            "a later list again"
        );
        assert!(Arc::ptr_eq(&ask(&[copy, theme]), &turned));
        assert!(Arc::ptr_eq(&ask(&[theme]), &one), "the first list again");
        assert!(!Arc::ptr_eq(&both, &turned), "another order, other fonts");
        assert_eq!(builds.get(), 3, "nothing built twice");
        assert_eq!(both.icon_sets().count(), 2);
    }

    /// Past [`super::LISTS`] lists the one asked for longest ago gives way,
    /// not the one built first: asked again, it is built again, and the
    /// rest are kept.
    #[test]
    fn the_lists_kept_are_bounded_the_oldest_giving_way() {
        let built: Built = std::sync::Mutex::new(Vec::new());
        let theme = THEME.feel().glyphs().expect("the theme's icons").sets()[0];
        let builds = std::cell::Cell::new(0);
        let ask = |sets: &[&'static kui_types::icon::IconSet]| {
            held(&built, sets, || {
                builds.set(builds.get() + 1);
                bare(sets)
            })
        };
        // LISTS + 1 lists, each one copy of the theme's set under its own
        // id.
        let copies: Vec<&'static kui_types::icon::IconSet> = (20_u8..)
            .take(super::LISTS + 1)
            .map(|n| {
                let copy: &'static kui_types::icon::IconSet =
                    Box::leak(Box::new(kui_types::icon::IconSet {
                        id: kui_types::catalog::CatalogId::app(n),
                        name: "a copy",
                        ..*theme
                    }));
                copy
            })
            .collect();
        let lists: Vec<Vec<_>> = copies.iter().map(|copy| vec![*copy]).collect();
        let (last, kept) = lists.split_last().expect("lists");
        for list in kept {
            let _ = ask(list);
        }
        // The first list built, asked for again: no longer the first to go.
        let _ = ask(&lists[0]);
        assert_eq!(builds.get(), super::LISTS, "asked again, not built");
        let _ = ask(last);
        assert_eq!(builds.get(), super::LISTS + 1);
        assert_eq!(built.lock().expect("held").len(), super::LISTS);
        for list in lists[2..].iter().chain([&lists[0]]) {
            let _ = ask(list);
        }
        assert_eq!(builds.get(), super::LISTS + 1, "the rest kept");
        let _ = ask(&lists[1]);
        assert_eq!(
            builds.get(),
            super::LISTS + 2,
            "the list asked for longest ago built again"
        );
    }
}
