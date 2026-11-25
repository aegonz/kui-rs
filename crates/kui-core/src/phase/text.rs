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
//!
//! **Measure's text** ([`MeasureCx::text`](super::MeasureCx::text)) is
//! the engine's shape at the node's max width in whole device pixels, its
//! baselines the rows its glyphs are drawn on. Empty text takes the
//! style's line box (its height and baseline), and a shape whose shown
//! lines draw no glyph keeps its size and takes the line box's baseline,
//! instead of the half line height cosmic gives an empty line. A known
//! limit: text whose first shown line is blank and whose later lines draw
//! (`"\nfoo"`) keeps that half line as its first baseline, so it sits
//! higher than a label of the same style that starts with text.

use std::sync::Arc;

use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, PrewarmReport, StyleId, TextEngine};

use super::{Config, Phases};
use crate::layout::Size;
use crate::paint::SlotStats;
use crate::paint::slots::LocalSlots;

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

/// A window's text engine, its per-window glyph slot cache, reusable format
/// scratch, and what preparing the engine cost.
pub(crate) struct WindowText {
    pub(crate) engine: TextEngine,
    pub(crate) slots: LocalSlots,
    pub(crate) scratch: String,
    prewarm: PrewarmReport,
}

impl WindowText {
    /// The engine `config` describes, prepared on the calling thread.
    pub(super) fn new(config: &TextConfig) -> Self {
        let (engine, prewarm) = TextEngine::prepared(&config.fonts, &config.styles);
        Self {
            engine,
            slots: LocalSlots::new(),
            scratch: String::with_capacity(256),
            prewarm,
        }
    }

    /// The engine, for Measure's text verbs.
    pub(super) const fn engine_mut(&mut self) -> &mut TextEngine {
        &mut self.engine
    }
}

/// A text's size and baselines as Measure's text verbs report them
/// ([`MeasureCx::text`](super::MeasureCx::text)), in logical units on the
/// device grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSize {
    /// The shape's size over the scale: whole device pixels, its advance
    /// box (ink can pass it). It is kui-types' [`Size`], the one a body's
    /// measure returns and kui-text's shapes report, so it is handed on
    /// as it is.
    pub size: Size,
    /// The row its first line's glyphs are drawn on, from its top: the
    /// baseline a leaf declares ([`MeasureCx::set_baseline`]).
    ///
    /// [`MeasureCx::set_baseline`]: super::MeasureCx::set_baseline
    pub first_baseline: Option<f32>,
    /// The row its last shown line's glyphs are drawn on.
    pub last_baseline: Option<f32>,
}

impl TextSize {
    /// No size and no baseline: text in an unknown style, or in a window
    /// with no text engine.
    pub const NONE: Self = Self {
        size: Size::ZERO,
        first_baseline: None,
        last_baseline: None,
    };
}

/// `text` in the style registered as `style`, at `max_px` device pixels
/// (`None`: no width) and `scale`, as [`TextSize`]; `None` for a style
/// past the engine's table, which the engine counts (`shape` and
/// `line_box` check it).
///
/// Empty text shapes nothing: it is one line of the style with no width,
/// and so is the baseline of a shape whose shown lines draw no glyph
/// (ellipsis text cut to nothing, a newline alone, a blank first line with
/// the rest past `max_lines`), in place of the half line height cosmic
/// gives an empty line, so a label that turns empty keeps its row.
pub(super) fn measure(
    engine: &mut TextEngine,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<TextSize> {
    let ((width, height), first, last) = if text.is_empty() {
        let line = engine.line_box(style, scale)?;
        ((0.0, line.height), Some(line.baseline), Some(line.baseline))
    } else {
        let shape = engine.shape(text, style, max_px, scale)?;
        let size = shape.size();
        let (size, first, last) = (
            (size.width, size.height),
            shape.first_baseline(),
            shape.last_baseline(),
        );
        // Lines past `max_lines` are not drawn: only the shown ones count.
        let glyphless = shape
            .displayed_runs()
            .iter()
            .all(|run| run.located().len() == 0);
        if glyphless {
            let line = engine.line_box(style, scale)?;
            // One line is the line box's exactly (no round trip through
            // the shift); more keep their distance below the first.
            let last = match (first, last) {
                (Some(first), Some(last)) if last != first => last + (line.baseline - first),
                _ => line.baseline,
            };
            (size, Some(line.baseline), Some(last))
        } else {
            (size, first, last)
        }
    };
    // Glyphs are drawn on the baseline's whole pixel, truncated.
    let row = |y: f32| y.trunc() / scale;
    Some(TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: first.map(row),
        last_baseline: last.map(row),
    })
}

impl Phases {
    /// Text verb calls that measured nothing because the window has no
    /// text engine ([`Config::text`]); a debug build stops at the first.
    /// Unknown styles are the engine's count
    /// ([`TextEngine::unknown_styles`]).
    pub const fn textless_measures(&self) -> u64 {
        self.layout.textless
    }

    /// Text verb calls in Paint that drew nothing because the window has no
    /// text engine ([`Config::text`]); a debug build stops at the first.
    /// Unknown styles are the engine's count
    /// ([`TextEngine::unknown_styles`]).
    pub fn textless_paints(&self) -> u64 {
        self.tree.paint.textless_paints()
    }

    /// What the window's glyph slot cache did since the window was made, when
    /// [`Config::text`] is set.
    pub fn slot_stats(&self) -> Option<SlotStats> {
        self.text.as_deref().map(|text| text.slots.stats())
    }

    /// Replace the glyph slot cache with a smaller table for full-table tests.
    #[cfg(test)]
    pub(crate) fn set_glyph_slot_capacity(&mut self, capacity: usize) {
        if let Some(text) = &mut self.text {
            text.slots = LocalSlots::with_capacity(capacity);
        }
    }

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

    /// Append to `out` the glyph keys of the printable ASCII characters
    /// and the ellipsis in each declared style at `scale`, in each x
    /// subpixel bin, each key once ([`TextEngine::prewarm_glyphs`]): what a
    /// glyph cache rasters before the first frame. Start-up work: on the thread that makes the window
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
