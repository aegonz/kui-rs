//! The motion gallery's window (`motion_gallery`): one Soft Rubber window
//! that follows the OS light/dark scheme, fits 1280 x 800, and shows every
//! kind of KUI motion, one captioned panel per kind. It judges nothing.
//!
//! `kui-proofs` may not depend on the `kui` facade, so this is written
//! against kui-app, kui-core and kui-widgets directly.

use std::sync::Arc;

use kui_app::{SetupCx, WindowOptions};
use kui_core::layout::{EdgeInsets, Flex, Size};
use kui_core::phase::{Config, Lease, Rd, lane};
use kui_text::{FontLibrary, StyleId, TextStyle};
use kui_theme_rubber::THEME;
use kui_theme_trough::CERAMIC_FIELD;
use kui_widgets::{Component, Label, Root, SchemeId, Themes, Ui};

use crate::showcase::{CLEAR_SLOT, follow_system};

/// A key's label and a panel's title: 13 pt, one line.
const LABEL: StyleId = StyleId::at(0);

/// The window's text styles: [`LABEL`], then the caption style.
fn styles() -> [TextStyle; 2] {
    [
        TextStyle::default().font_size(13.0).max_lines(1),
        TextStyle::default().font_size(11.0).max_lines(1),
    ]
}

// ---------------------------------------------------------------------------
// The catalog
// ---------------------------------------------------------------------------

/// The gallery's registered schemes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Catalog {
    /// The window's themes.
    pub themes: Themes,
    /// Dark Titanium, the theme's own: the dark scheme the OS follows.
    pub dark: SchemeId,
    /// Ceramic Field: the light scheme the OS follows.
    pub light: SchemeId,
}

impl Catalog {
    /// Install Soft Rubber and register the rest.
    pub fn install(lease: &mut Lease<'_>) -> Self {
        let themes = THEME.install(lease);
        let light = themes.add_scheme(lease, CERAMIC_FIELD);
        Self {
            themes,
            dark: SchemeId::INSTALLED,
            light,
        }
    }
}

/// The phases' settings, room for the view, with `fonts`.
pub fn config(fonts: Arc<FontLibrary>) -> Config {
    Config {
        nodes: 1_024,
        rows: 512,
        ..Config::default()
    }
    .with_text(THEME.text_config(fonts, &styles()))
}

/// The window: 1280 x 800, resizable, Soft Rubber's background following
/// [`CLEAR_SLOT`].
pub fn options(fonts: Arc<FontLibrary>) -> WindowOptions {
    WindowOptions {
        title: "kui: motion gallery".to_owned(),
        size: Size::new(1_280.0, 800.0),
        resizable: true,
        config: config(fonts),
        background: THEME.layer_background(),
        clear_slot: Some(CLEAR_SLOT),
        ..WindowOptions::default()
    }
}

/// The window's root: the catalog installed, the OS scheme followed, then
/// the cross-fade set, so the window opens on its scheme without a fade.
pub fn root(cx: &mut SetupCx<'_>) -> Root<Gallery> {
    let catalog = Catalog::install(cx.lease());
    follow_system(cx, catalog.themes, catalog.dark, catalog.light);
    catalog
        .themes
        .set_crossfade(cx.lease(), Themes::SCHEME_FADE);
    catalog.themes.root(Gallery)
}

// ---------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------

/// The gallery's view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gallery;

impl Component for Gallery {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.padding(EdgeInsets::all(12.0), |ui| {
            ui.column(Flex::column().gap(8.0), |ui| {
                ui.add(Label::text(
                    "kui motion gallery: one panel per kind of motion. The frame readout \
                     prints to stdout.",
                    LABEL,
                ));
            });
        });
    }
}
