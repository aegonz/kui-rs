//! KUI's reference app (F-212; M1's RA0 is its first screen): what an app
//! built on the `kui` crate alone looks like, its only KUI dependency
//! (kui-core's `tests/dependency_gate.rs`).
//!
//! For now its window shows the deck, the theme's ground, and its root
//! body paints nothing. `cargo run -p kui-reference --release` opens it.

use kui::body::Body;
use kui::prelude::{Color, Size, WindowOptions};

/// The deck: the window's ground, under every widget (w-design §5's
/// elevation 0).
///
/// A literal until W1a's theme: the workbench's dark `--kui-bg`,
/// `#14161a` (`tokens.css` sha256 `d86e1ce9…6643780`, 2026-11-23).
pub const DECK: Color = Color::rgb(0x14, 0x16, 0x1a);

/// The app's root: a plain body that paints nothing yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reference;

impl Body for Reference {}

/// The window the app opens: its title, its size in points and the deck
/// behind it.
pub fn options() -> WindowOptions {
    WindowOptions {
        title: "KUI reference".to_owned(),
        size: Size::new(1280.0, 800.0),
        background: DECK,
        ..WindowOptions::default()
    }
}
