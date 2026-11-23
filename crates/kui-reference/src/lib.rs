//! KUI's reference app (F-212; M1's RA0 is its first screen): what an app
//! built on the `kui` crate alone looks like, its only KUI dependency
//! (kui-core's `tests/dependency_gate.rs`).
//!
//! For now its window shows the deck, the theme's ground, and its root
//! body paints nothing. `cargo run -p kui-reference --release` opens it.

use kui::body::Body;
use kui::prelude::{Color, Size, WindowOptions};
use kui::types::srgb_to_linear;

/// The deck: the window's ground, under every widget (w-design §6's
/// elevation 0).
///
/// A literal until W1a's theme: the dark `--kui-bg` of the design
/// prototype, the locked design's source of values, `#14161a`.
pub const DECK: Color = Color::rgb(0x14, 0x16, 0x1a);

/// The app's root: a plain body that paints nothing yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reference;

impl Body for Reference {}

/// The window the app opens: its title, its size in points, and the deck
/// as both its layer's background and its renderer's clear.
///
/// A full frame clears the window's target to the renderer's clear and
/// covers the layer with it, so the deck must be the clear too, not only
/// the background (which shows before the first frame and beside the last
/// during a live resize). The target is sRGB, so the clear is linear; the
/// deck is opaque, so premultiplying changes nothing.
pub fn options() -> WindowOptions {
    let mut options = WindowOptions {
        title: "KUI reference".to_owned(),
        size: Size::new(1280.0, 800.0),
        background: DECK,
        ..WindowOptions::default()
    };
    let [r, g, b, a] = DECK.to_f32();
    let clear = &mut options.renderer.clear;
    clear.r = f64::from(srgb_to_linear(r));
    clear.g = f64::from(srgb_to_linear(g));
    clear.b = f64::from(srgb_to_linear(b));
    clear.a = f64::from(a);
    options
}
