//! KUI's reference app (`RA0`, M1 "first app"): written purely on the public
//! app authoring surface (`use kui::prelude::*;`), with `kui` as its sole KUI
//! dependency (`crates/kui-core/tests/dependency_gate.rs`). Its whole bootstrap is
//! [`app`]: the window, its theme and its styles in one `kui::App`, which
//! also gives the window its background, its clear colour and the deck under
//! the view.
//!
//! Each screen has a file of its own:
//! - [`basics`], the window `main` opens: a counter, a two-field form and a
//!   list of 1,000 rows, with what it keeps across launches;
//! - [`monitor`], a system-monitor dashboard whose tile kinds switch tiers as
//!   the window resizes (`cargo run -p kui-reference --example dashboard`).
//!
//! This file holds what the screens share: the theme, the text styles, the
//! window and [`run`].

pub mod basics;
pub mod monitor;

use kui::prelude::*;

use basics::{Keep, Reference};

/// The window's theme: Dark Titanium chrome, Persimmon accent, Soft Rubber feel.
pub const THEME: Theme = kui::theme_rubber::THEME;

/// Default window content size in logical points.
pub const WINDOW_SIZE: Size = Size::new(1280.0, 800.0);

/// Declared text styles the screens share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppStyles {
    /// Section and screen heading (18 pt bold, single line).
    pub heading: StyleId,
    /// Primary control, text field and list row style (14 pt, single line).
    pub body: StyleId,
    /// Prominent live counter readout (16 pt bold, single line).
    pub value: StyleId,
    /// Panel captions and form labels (12 pt, single line).
    pub caption: StyleId,
}

impl AppStyles {
    /// The styles' ids: style `i` of [`Self::styles`] is `App::style_id(i)`.
    pub const IDS: Self = Self {
        heading: App::style_id(0),
        body: App::style_id(1),
        value: App::style_id(2),
        caption: App::style_id(3),
    };

    /// The styles [`app`] declares, in the order of [`Self::IDS`].
    #[must_use]
    pub fn styles() -> [TextStyle; 4] {
        [
            TextStyle::default().font_size(18.0).bold().max_lines(1),
            TextStyle::default().font_size(14.0).max_lines(1),
            TextStyle::default().font_size(16.0).bold().max_lines(1),
            TextStyle::default().font_size(12.0).max_lines(1),
        ]
    }
}

/// The reference window: [`THEME`], its title, [`WINDOW_SIZE`], resizable,
/// and [`AppStyles`]. `main` runs it; the headless tests open its options
/// ([`App::options`]) with the bundled font.
pub fn app() -> App {
    App::new(THEME)
        .title("KUI reference")
        .size(WINDOW_SIZE.width, WINDOW_SIZE.height)
        .resizable(true)
        .styles(&AppStyles::styles())
}

/// Run the reference app until its window closes: [`app`]'s window, its
/// root [`Reference::keeping`] over the app's scope, [`Keep`] (`main`).
///
/// The scope comes from `kui::app::run_scoped`, as the facade has no
/// scoped run of its own yet (B2f's `Setup::scope()`); the window and its
/// session are [`App::run`]'s.
///
/// # Errors
///
/// As [`App::run`]'s.
pub fn run() -> Result<(), RunError> {
    let app = app();
    kui::app::run_scoped(
        app.options(),
        Keep::open,
        move |cx, keep| app.setup(cx, |setup| Reference::keeping(setup, keep)),
        |_, _| {},
    )
}
