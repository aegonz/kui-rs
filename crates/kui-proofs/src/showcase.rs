//! The WT2 dual-theme showcase, `theme_switch --showcase` (F-414b): one
//! window on Soft Rubber that follows the OS light/dark scheme, with CNC
//! Trough's schemes, feel and palettes a click away, where each kind of
//! motion a frame samples at its planned present time can be seen:
//!
//! - **An ease**: hover or press any key. Its hover and press transitions
//!   play a step every refresh.
//! - **A palette fade**: click a scheme or a palette. The window
//!   cross-fades its palette over [`Themes::SCHEME_FADE`], its background
//!   included ([`CLEAR_SLOT`]), with no lane run.
//! - **An ambient drift**: click `Drift`. The Primary keys at rest emit a
//!   slow particle drift on the overlay band ([`DRIFT_FEEL`]), which steps
//!   on perceptible change only and stops while the window is covered or
//!   Reduce Motion is on.
//! - **Following the system**: switch macOS between Light and Dark. The
//!   window holds Ceramic Field in light and Dark Titanium in dark.
//!
//! Below the controls, a panel on a mode-following fixed chrome pair
//! ([`Themes::fixed_chrome_pair`]) changes only when the polarity flips,
//! and a strip sealed on CNC Trough ([`Look::sealed`]) keeps its recipes
//! across window feel switches.
//!
//! `kui-proofs` may not depend on the `kui` facade, so [`follow_system`]
//! is `kui::Setup::follow_system` written against kui-app.

use std::sync::Arc;
use std::time::Duration;

use kui_app::{SetupCx, SystemColorScheme, WindowOptions};
use kui_core::anim::Curve;
use kui_core::layout::{EdgeInsets, SizedBox};
use kui_core::phase::{Config, Lease};
use kui_text::{FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_theme_rubber::{RUBBER, THEME};
use kui_theme_trough::{CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PLUM, TROUGH};
use kui_types::Size;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Ambient, AmbientKind, Anchor, Blend, Button, ChromeBlock, Component, EffectSet, Elevation,
    Emitter, Feel, FeelId, Finish, Label, Lay, Look, PaletteId, Part, Root, Scheme, SchemeId,
    Sprite, States, Themes, Token, Ui,
};

/// The palette slot the window's background follows: the ambient
/// scheme's `Bg` (`kui::DEFAULT_CLEAR_SLOT`).
pub const CLEAR_SLOT: u16 = ChromeBlock::AMBIENT.base() + Token::Bg as u16;

/// A key's label: 13 pt, one line.
const LABEL: StyleId = StyleId::at(0);
/// A row's caption: 11 pt, one line.
const CAPTION: StyleId = StyleId::at(1);

/// The window's text styles, in the order of [`LABEL`] and [`CAPTION`],
/// then two the controls gallery takes: a text field's (13 pt, one line,
/// never cut) and a large one (22 pt, one line).
fn styles() -> [TextStyle; 4] {
    [
        TextStyle::default().font_size(13.0).max_lines(1),
        TextStyle::default().font_size(11.0).max_lines(1),
        TextStyle::default()
            .font_size(13.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
        TextStyle::default().font_size(22.0).max_lines(1),
    ]
}

/// The drift a Primary key at rest emits under [`DRIFT_FEEL`]: eight
/// particles rising from its centre every 2 s.
static DRIFT: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 8,
            speed: [6.0, 18.0],
            cone: [240.0, 300.0],
            gravity: -4.0,
            drag: 1.0,
            size: [6.0, 2.0],
            fade: Curve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_000,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};

static DRIFT_FX: EffectSet = EffectSet::NONE.ambient(&DRIFT);

/// Soft Rubber with a drift on its Primary key: a switch to it changes the
/// ambient table and no recipe.
pub static DRIFT_FEEL: Feel =
    RUBBER
        .derive("Showcase Drift")
        .fx(Part::KEY, Finish::Primary, &DRIFT_FX);

const _: () = assert!(DRIFT_FEEL.fits());

/// The dark half of the mode-following panel: Machined Dark, tinted.
pub const PAIR_DARK: Scheme = MACHINED_DARK
    .derive("Showcase Pair Dark")
    .with(Token::Bg, Srgb::hex(0x16_1d_2b))
    .with(Token::Bay, Srgb::hex(0x1a_24_36));

/// The light half of the mode-following panel: Ceramic Field, tinted.
pub const PAIR_LIGHT: Scheme = CERAMIC_FIELD
    .derive("Showcase Pair Light")
    .with(Token::Bg, Srgb::hex(0xe0_e8_f4))
    .with(Token::Bay, Srgb::hex(0xd8_e4_f2));

/// The showcase's registered schemes, feels, palettes and looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Catalog {
    /// The window's themes.
    pub themes: Themes,
    /// Dark Titanium, the theme's own: the dark scheme the OS follows.
    pub dark: SchemeId,
    /// Ceramic Field: the light scheme the OS follows.
    pub light: SchemeId,
    /// Machined Dark.
    pub machined: SchemeId,
    /// Soft Rubber, the theme's own.
    pub rubber: FeelId,
    /// CNC Trough.
    pub trough: FeelId,
    /// Soft Rubber with a drift ([`DRIFT_FEEL`]).
    pub drift: FeelId,
    /// Persimmon (the theme's own), Glacier, Plum, Cloud and Cyan.
    pub palettes: [PaletteId; 5],
    /// The mode-following panel's look ([`PAIR_DARK`], [`PAIR_LIGHT`]).
    pub pair: Look,
    /// The strip sealed on CNC Trough.
    pub sealed: Look,
}

impl Catalog {
    /// Install Soft Rubber and register the rest.
    ///
    /// # Panics
    ///
    /// When the mode-following pair finds no room in the palette.
    pub fn install(lease: &mut Lease<'_>) -> Self {
        let themes = THEME.install(lease);
        let light = themes.add_scheme(lease, CERAMIC_FIELD);
        let machined = themes.add_scheme(lease, MACHINED_DARK);
        let pair_dark = themes.add_scheme(lease, PAIR_DARK);
        let pair_light = themes.add_scheme(lease, PAIR_LIGHT);
        let trough = themes.add_feel(lease, &TROUGH);
        let drift = themes.add_feel(lease, &DRIFT_FEEL);
        let palettes = [
            PaletteId::INSTALLED,
            themes.add_palette(lease, GLACIER),
            themes.add_palette(lease, PLUM),
            themes.add_palette(lease, CLOUD),
            themes.add_palette(lease, CYAN),
        ];
        let pair = themes.look().with_chrome(
            themes
                .fixed_chrome_pair(lease, pair_dark, pair_light)
                .expect("the pair fits in the palette"),
        );
        Self {
            themes,
            dark: SchemeId::INSTALLED,
            light,
            machined,
            rubber: FeelId::INSTALLED,
            trough,
            drift,
            palettes,
            pair,
            sealed: Look::sealed(&TROUGH),
        }
    }
}

/// Hold scheme `dark` or `light` as the OS colour scheme is, now (the
/// window opens on its background, with no fade) and on each change
/// (`kui::Setup::follow_system`).
pub fn follow_system(cx: &mut SetupCx<'_>, themes: Themes, dark: SchemeId, light: SchemeId) {
    let pick = move |scheme| match scheme {
        SystemColorScheme::Dark => dark,
        SystemColorScheme::Light => light,
    };
    let now = pick(cx.system_color_scheme());
    let _ = themes.switch_scheme_over(cx.lease(), now, Duration::ZERO);
    let background = themes.layer_background(cx.lease());
    cx.set_background(background);
    cx.on_color_scheme(move |cx| {
        let next = pick(cx.system_color_scheme());
        let _ = themes.set_scheme(cx.lease(), next);
    });
}

/// The phases' settings, room for the view, with `fonts`.
pub fn config(fonts: Arc<FontLibrary>) -> Config {
    Config {
        nodes: 512,
        rows: 128,
        ..Config::default()
    }
    .with_text(THEME.text_config(fonts, &styles()))
}

/// The window: Soft Rubber's background, following [`CLEAR_SLOT`].
pub fn options(fonts: Arc<FontLibrary>) -> WindowOptions {
    WindowOptions {
        title: "kui: dual-theme showcase (Soft Rubber and CNC Trough)".to_owned(),
        size: Size::new(780.0, 480.0),
        resizable: true,
        config: config(fonts),
        background: THEME.layer_background(),
        clear_slot: Some(CLEAR_SLOT),
        ..WindowOptions::default()
    }
}

/// The window's root: the catalog installed, the OS scheme followed, then
/// the cross-fade set, so the window opens on its scheme without a fade.
pub fn root(cx: &mut SetupCx<'_>) -> Root<Showcase> {
    let catalog = Catalog::install(cx.lease());
    follow_system(cx, catalog.themes, catalog.dark, catalog.light);
    catalog
        .themes
        .set_crossfade(cx.lease(), Themes::SCHEME_FADE);
    catalog.themes.root(Showcase { catalog })
}

/// The showcase's view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Showcase {
    /// What its keys switch.
    pub catalog: Catalog,
}

/// The palettes' names, in [`Catalog::palettes`]' order.
const PALETTES: [&str; 5] = ["Persimmon", "Glacier", "Plum", "Cloud", "Cyan"];

/// The finishes' names, in [`Finish::ALL`]'s order.
const FINISHES: [&str; kui_widgets::feel::FINISHES] =
    ["Neutral", "Primary", "Positive", "Negative", "Warning"];

/// A captioned row of keys on a raised surface, keyed `key` among its
/// siblings.
fn panel(ui: &mut Ui<'_>, key: u64, caption: &'static str, keys: impl FnOnce(&mut Ui<'_>)) {
    ui.surface(Elevation::Raised)
        .key(key)
        .padding(EdgeInsets::all(10.0))
        .show(|ui| {
            ui.column().gap(6.0).show(|ui| {
                ui.add(Label::text(caption, CAPTION).ink(Token::Muted));
                ui.row().gap(6.0).show(keys);
            });
        });
}

/// The four finishes, labelled.
fn finishes(ui: &mut Ui<'_>) {
    for (key, (finish, name)) in (0_u64..).zip(Finish::ALL.into_iter().zip(FINISHES)) {
        ui.add(Button::labeled(name, LABEL, ()).finish(finish).key(key));
    }
}

impl Component for Showcase {
    fn view(&self, ui: &mut Ui<'_>) {
        let c = self.catalog;
        let t = c.themes;
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(10.0).show(|ui| {
                ui.add(Label::text(
                    "Hover a key: an ease. Click a scheme or a palette: a fade. \
                     Click Drift: an ambient drift.",
                    LABEL,
                ));
                panel(ui, 1, "Scheme (follows macOS Light and Dark)", |ui| {
                    for (key, (scheme, name)) in (0_u64..).zip([
                        (c.dark, "Dark Titanium"),
                        (c.light, "Ceramic Field"),
                        (c.machined, "Machined Dark"),
                    ]) {
                        ui.add(Button::labeled(name, LABEL, t.scheme_action(scheme)).key(key));
                    }
                });
                panel(ui, 2, "Feel", |ui| {
                    for (key, (feel, name)) in (0_u64..).zip([
                        (c.rubber, "Rubber"),
                        (c.trough, "Trough"),
                        (c.drift, "Drift"),
                    ]) {
                        ui.add(Button::labeled(name, LABEL, t.feel_action(feel)).key(key));
                    }
                });
                panel(ui, 3, "Palette", |ui| {
                    for (key, (palette, name)) in
                        (0_u64..).zip(c.palettes.into_iter().zip(PALETTES))
                    {
                        ui.add(Button::labeled(name, LABEL, t.palette_action(palette)).key(key));
                    }
                });
                panel(ui, 4, "Finishes under the window's feel", finishes);
                ui.look(c.pair, |ui| {
                    ui.sized(SizedBox::fixed(Size::new(360.0, 70.0)))
                        .key(6)
                        .show(|ui| {
                            ui.surface(Elevation::Sunken)
                                .padding(EdgeInsets::all(10.0))
                                .show(|ui| {
                                    ui.row().gap(6.0).show(|ui| {
                                        ui.add(Button::labeled("Pair", LABEL, ()).key(0));
                                        ui.add(
                                            Button::labeled("Pair Primary", LABEL, ())
                                                .primary()
                                                .key(1),
                                        );
                                    });
                                });
                        });
                });
                ui.look(c.sealed, |ui| {
                    panel(ui, 5, "Sealed on CNC Trough", finishes);
                });
            });
        });
    }
}
