//! Embedded test font for deterministic text measurement.
//!
//! Production kui resolves fonts through the host's `TextSystem` plus
//! system-font fallback. In tests we want bit-identical text measurement
//! across CI hosts and developer machines, so we bundle a single permissively
//! licensed font and install it as the sole fallback.
//!
//! # Why this matters
//!
//! Without an explicit [`kui::text::TextMeasurer`] in the environment,
//! `TextElement` layout falls back to a rough character-width *estimate*
//! that ignores the width constraint entirely — so wrap and ellipsis
//! behaviour is effectively a no-op and tests asserting on it pass
//! vacuously. Installing the bundled measurer makes layout shape against a
//! real, fixed font, so those assertions exercise the production shaping
//! path and stay stable regardless of which fonts the host has installed.
//!
//! # The font
//!
//! The bundled face is **Tuffy** (`fonts/Tuffy.ttf`), released into the
//! public domain by Thatcher Ulrich, Karoly Barta, and Michael Evans. The
//! dedication is vendored verbatim alongside it in
//! `fonts/Tuffy-LICENSE.txt`. Public domain imposes no attribution
//! requirement, but the notice is kept so provenance travels with the
//! binary.
//!
//! # Usage
//!
//! Prefer the builder convenience, which installs the measurer into the
//! environment (and, with the `pixels` feature, shares the same font
//! system with the off-screen renderer):
//!
//! ```ignore
//! let mut h = kui_test::Harness::builder().deterministic_font().build(factory);
//! ```
//!
//! For lower-level control, build the pieces directly: [`text_measurer`]
//! returns a measurer backed by the bundled font, and [`environment`]
//! wraps one in a ready-to-use [`Environment`].

use kui::environment::Environment;
use kui::text::{TextMeasurer, TextSystem};

/// Raw bytes of the bundled font (Tuffy, public domain). Exposed for
/// callers that want to load it into a font system of their own.
pub const FONT_BYTES: &[u8] = include_bytes!("../fonts/Tuffy.ttf");

/// Family name of [`FONT_BYTES`], matching the font's `name` table.
///
/// Every generic family ([`Family::SansSerif`](cosmic_text) etc.) is
/// aliased to this name when the bundled font is installed, so default
/// text and an explicit `TextStyle::font_family(FAMILY)` resolve to the
/// same face.
pub const FAMILY: &str = "Tuffy";

/// Build a [`TextSystem`] whose only font is the bundled [`FONT_BYTES`],
/// installed as the sole fallback.
///
/// No host fonts are loaded and the locale is pinned, so text measured
/// through it is bit-identical across machines. See
/// [`TextSystem::with_bundled_fonts`].
#[must_use]
pub fn text_system() -> TextSystem {
    TextSystem::with_bundled_fonts([FONT_BYTES], FAMILY)
}

/// Build a [`TextMeasurer`] backed by the bundled font.
///
/// Insert it into an [`Environment`] (see [`environment`]) so
/// `TextElement` layout shapes against the bundled font instead of falling
/// back to its host-font path — or, when no measurer is present at all, to
/// the width-ignoring estimate.
#[must_use]
pub fn text_measurer() -> TextMeasurer {
    TextMeasurer::from_system(text_system())
}

/// An [`Environment`] carrying a deterministic [`text_measurer`], ready to
/// pass to `Harness::builder().environment(env)`.
///
/// Prefer [`HarnessBuilder::deterministic_font`](crate::HarnessBuilder::deterministic_font)
/// unless you need to compose the measurer with other environment values
/// before constructing the harness.
#[must_use]
pub fn environment() -> Environment {
    let mut env = Environment::new();
    env.insert(text_measurer());
    env
}
