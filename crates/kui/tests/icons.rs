//! The icon sets an app draws from: its theme's and its catalogs', each
//! once, with their licences; fonts the app gives must hold every one.

// The facade takes no dev-dependency (kui-core's `tests/dependency_gate.rs`):
// these run with `--features testing`, and in a workspace test run, where
// kui-reference's dev-dependency turns `testing` on.
#![cfg(all(feature = "testing", feature = "default-theme"))]

use std::sync::Arc;

use kui::body::CatalogId;
use kui::catalog::Catalog;
use kui::prelude::*;
use kui::testing::fonts_for;
use kui::text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui::text::{FontLibrary, SystemFonts};
use kui::types::icon::IconSet;

/// The default theme's icon set (its glyph roles draw from it alone).
fn theme_set() -> &'static IconSet {
    kui::theme_rubber::RUBBER_GLYPHS.sets()[0]
}

/// An app's catalog with an icon set of its own, and the theme's again.
static ICONS: [&IconSet; 2] = [&TEST_ICONS, kui::theme_rubber::RUBBER_GLYPHS.sets()[0]];
static WITH_ICONS: Catalog =
    Catalog::new(CatalogId::app(7), "with icons", &[], &[]).with_icons(&ICONS);

/// The default theme draws its glyph roles from one set, once, and names
/// its licence.
#[test]
fn the_theme_brings_its_icon_set_and_licence() {
    let app = App::new(kui::theme_rubber::THEME);
    let sets = app.icon_sets();
    assert_eq!(sets.len(), 1, "one set");
    let licences: Vec<_> = app.licences().collect();
    assert_eq!(licences, [(sets[0].name, sets[0].licence)]);
    assert!(!sets[0].licence.is_empty());
    let fonts = fonts_for(&app);
    assert!(fonts.icon_sets().any(|held| std::ptr::eq(held, sets[0])));
    assert!(Arc::ptr_eq(&fonts, &fonts_for(&app)), "built once");
    let _ = app.fonts(fonts).options();
}

/// An app names its icons through the facade, with no dependency line of
/// its own: `kui::icons` is the set the default theme draws from (the one
/// static, not a copy), and the fonts the app gets hold an icon it names
/// there in the theme's weight.
#[test]
fn an_app_names_its_icons_through_the_facade() {
    assert!(std::ptr::eq(&raw const kui::icons::PHOSPHOR, theme_set()));
    let fonts = fonts_for(&App::new(kui::theme_rubber::THEME));
    assert!(
        fonts
            .icon(kui::icons::MAGNIFYING_GLASS, IconWeight::Bold, 16)
            .is_some(),
        "the theme's weight"
    );
}

/// Fonts the app gives that lack its theme's icon set stop it at
/// `options`, before a window opens.
#[test]
#[should_panic(expected = "the fonts lack icon set")]
fn missing_icon_set_panics_at_options() {
    let fonts = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(PLEX_SANS)
        .default_family(PLEX_SANS_FAMILY)
        .build();
    let _ = App::new(kui::theme_rubber::THEME)
        .fonts(Arc::new(fonts))
        .options();
}

/// A registered catalog's icon sets join the theme's, after it and each
/// once: the app lists their licences, `fonts_for` builds them in, and
/// fonts that hold them all pass `options`.
#[test]
fn a_catalogs_icon_sets_join_the_themes_once() {
    assert_eq!(WITH_ICONS.icons().len(), 2);
    let app = App::new(kui::theme_rubber::THEME).catalog(&WITH_ICONS);
    let sets = app.icon_sets();
    let names: Vec<&str> = sets.iter().map(|set| set.name).collect();
    assert_eq!(
        names,
        [theme_set().name, TEST_ICONS.name],
        "the theme's first, once"
    );
    let licences: Vec<_> = app.licences().collect();
    assert_eq!(
        licences,
        sets.iter()
            .map(|set| (set.name, set.licence))
            .collect::<Vec<_>>()
    );
    let fonts = fonts_for(&app);
    assert!(
        fonts
            .icon_sets()
            .any(|held| std::ptr::eq(held, std::ptr::from_ref(&TEST_ICONS)))
    );
    assert!(
        fonts
            .icon_sets()
            .any(|held| std::ptr::eq(held, theme_set()))
    );
    let _ = app.fonts(fonts).options();
}

/// Fonts that hold the theme's set but not a catalog's stop the app at
/// `options`, naming the catalog's set.
#[test]
#[should_panic(expected = "the fonts lack icon set \"KUI test icons\"")]
fn a_catalogs_missing_icon_set_panics_at_options() {
    let fonts = fonts_for(&App::new(kui::theme_rubber::THEME));
    let _ = App::new(kui::theme_rubber::THEME)
        .catalog(&WITH_ICONS)
        .fonts(fonts)
        .options();
}
