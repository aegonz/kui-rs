//! The window's text engine: built from [`Config::text`] and prewarmed in
//! [`Phases::new`], on the thread that makes the window, before any frame.
//!
//! Every window registers the app's declared styles first and in order
//! ([`TextEngine::prepared`]), so a [`StyleId`](kui_text::StyleId) that
//! [`DeclaredStyles::declare`] returned names one style in every window.
//! The engine belongs to the thread that makes the window, which may use
//! it (the app's setup, the glyph prewarm), until
//! [`Phases::release_text`] hands it on as the window moves to the thread
//! that runs its frames. That thread owns it from its first use, and a
//! debug build stops at a use from any other.

use std::sync::Arc;

use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, PrewarmReport, TextEngine};

use super::{Config, Phases};

/// The text a window shapes ([`Config::text`]): the fonts, and the styles
/// the app declares.
#[derive(Debug, Clone)]
pub struct TextConfig {
    /// The fonts each window's engine is built from.
    pub fonts: Arc<FontLibrary>,
    /// The styles each window registers before any other, in order.
    pub styles: Arc<DeclaredStyles>,
}

impl TextConfig {
    /// Text in `fonts`, with `styles` declared.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>, styles: DeclaredStyles) -> Self {
        Self {
            fonts,
            styles: Arc::new(styles),
        }
    }
}

/// A window's engine and what preparing it cost.
pub(super) struct WindowText {
    engine: TextEngine,
    prewarm: PrewarmReport,
}

impl WindowText {
    /// The engine `config` describes, prepared on the calling thread.
    pub(super) fn new(config: &TextConfig) -> Self {
        let (engine, prewarm) = TextEngine::prepared(&config.fonts, &config.styles);
        Self { engine, prewarm }
    }
}

impl Phases {
    /// The window's text engine, when its [`Config::text`] is set.
    ///
    /// Use it on the thread that makes the window until
    /// [`Self::release_text`], and on the thread that runs the window's
    /// frames after it.
    pub fn text(&self) -> Option<&TextEngine> {
        self.text.as_ref().map(|text| &text.engine)
    }

    /// The window's text engine, mutable: see [`Self::text`].
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.text.as_mut().map(|text| &mut text.engine)
    }

    /// What prewarming the window's engine cost, in [`Phases::new`].
    pub fn prewarm_report(&self) -> Option<&PrewarmReport> {
        self.text.as_ref().map(|text| &text.prewarm)
    }

    /// Append to `out` the glyph keys of the printable ASCII characters in
    /// each declared style at `scale`, each key once
    /// ([`TextEngine::prewarm_glyphs`]): what a glyph cache rasters before
    /// the first frame. Start-up work: on the thread that makes the window
    /// before [`Self::release_text`], or on the thread that runs the
    /// frames off a frame. A window with no text, or no style declared,
    /// appends nothing.
    pub fn prewarm_glyphs(&mut self, scale: f32, out: &mut Vec<GlyphKey>) {
        if let Some(text) = &mut self.text {
            text.engine.prewarm_glyphs(scale, out);
        }
    }

    /// Hand the window's text engine to the thread that runs its frames:
    /// the next thread to use it owns it ([`TextEngine::release`]). The
    /// runner calls it once, after the app's setup, as the window moves to
    /// its UI thread; the thread that made the window does not use the
    /// engine again. Nothing to do for a window with no text.
    pub fn release_text(&mut self) {
        if let Some(text) = &mut self.text {
            text.engine.release();
        }
    }
}

impl Config {
    /// These settings with `text`.
    #[must_use]
    pub fn with_text(self, text: TextConfig) -> Self {
        Self {
            text: Some(text),
            ..self
        }
    }
}
