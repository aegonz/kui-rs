//! Font system and text buffer management.
//!
//! Wraps cosmic-text for font loading, text shaping, and layout.

use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Family, Feature, FeatureTag, FontFeatures, FontSystem as CosmicFontSystem,
    LineEnding, LineIter, Metrics, Shaping, Style, Weight,
};
use unicode_segmentation::UnicodeSegmentation;

use super::match_ledger::FontMatchLedger;
use crate::ShapedTextCache;
use crate::style::{FontStyle, FontWeight, NUMERIC_FEATURES, TextOverflow, TextShaping, TextStyle};
use kui_types::{Align, Align2, Rect, Size};

const ELLIPSIS: &str = "...";

/// Unique identifier for a loaded font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontId(pub(crate) usize);

/// The main text system managing fonts and text shaping.
///
/// This wraps cosmic-text's FontSystem and provides a simplified API
/// for KUI's text rendering needs.
pub struct TextSystem {
    font_system: CosmicFontSystem,
    /// The styles `font_system` has matched: how font-match scans are
    /// counted until cosmic-text counts its own.
    match_ledger: FontMatchLedger,
    /// The shaped-text cache every measurer and renderer over this system
    /// shares: layout, damage, atlas preparation and tessellation look up
    /// one `TextKey` here. Its generation is the font-db version.
    shaped_text_cache: Arc<ShapedTextCache>,
}

impl TextSystem {
    /// Create a new text system with system fonts loaded.
    pub fn new() -> Self {
        let font_system = CosmicFontSystem::new();
        Self {
            font_system,
            match_ledger: FontMatchLedger::default(),
            shaped_text_cache: Arc::new(ShapedTextCache::new()),
        }
    }

    /// Create a `TextSystem` whose font database contains ONLY the
    /// provided font faces — **no system fonts are loaded** — with every
    /// generic family alias (sans-serif, serif, monospace, cursive,
    /// fantasy) pointed at `default_family` and the locale pinned to
    /// `en-US`.
    ///
    /// Unlike [`Self::new`], which calls `cosmic_text::FontSystem::new()`
    /// and pulls in whatever fonts the host has installed, this builds a
    /// fully self-contained font db. Text shaping and measurement are
    /// therefore bit-identical across machines: the only faces that can be
    /// selected are the ones passed here, and `Family::SansSerif` (the
    /// default for text with no explicit family) resolves to
    /// `default_family`. `kui-test` uses this to install a bundled font as
    /// the sole fallback, making wrap/ellipsis layout deterministic in CI;
    /// applications that ship their own fonts can use it the same way to
    /// avoid depending on host fonts.
    ///
    /// At least one of `fonts` must parse into a usable face: cosmic-text
    /// shapes against the db's fallback chain and panics ("no default font
    /// found") the first time it shapes text if the db is empty. Glyphs
    /// absent from the provided faces render as that face's `.notdef` box,
    /// which is still deterministic. Sources that fail to parse are
    /// skipped; in debug builds a fully-empty db trips an assertion here
    /// rather than deferring to the cryptic shape-time panic.
    pub fn with_bundled_fonts<'a>(
        fonts: impl IntoIterator<Item = &'a [u8]>,
        default_family: &str,
    ) -> Self {
        use cosmic_text::fontdb;

        let mut db = fontdb::Database::new();
        let mut loaded_faces = 0usize;
        for data in fonts {
            loaded_faces += db
                .load_font_source(fontdb::Source::Binary(Arc::new(data.to_vec())))
                .len();
        }
        debug_assert!(
            loaded_faces > 0,
            "TextSystem::with_bundled_fonts: no parseable face in `fonts`; \
             cosmic-text would panic at shape time on the empty font db",
        );
        // Alias every generic family to the bundled font so default text
        // (`Family::SansSerif`) and any unmatched family name resolve to
        // it — the "sole fallback" contract.
        db.set_sans_serif_family(default_family);
        db.set_serif_family(default_family);
        db.set_monospace_family(default_family);
        db.set_cursive_family(default_family);
        db.set_fantasy_family(default_family);
        // Pin the locale: `FontSystem::new` derives it from the host env
        // (`get_locale`), which would let script/fallback ordering vary by
        // machine. A fixed locale keeps measurement deterministic.
        let font_system = CosmicFontSystem::new_with_locale_and_db("en-US".to_string(), db);

        Self {
            font_system,
            match_ledger: FontMatchLedger::default(),
            shaped_text_cache: Arc::new(ShapedTextCache::new()),
        }
    }

    /// The shaped-text cache this system feeds, shared by every
    /// `TextMeasurer` and renderer built over it.
    #[must_use]
    pub fn shaped_text_cache(&self) -> Arc<ShapedTextCache> {
        Arc::clone(&self.shaped_text_cache)
    }

    /// Load a font from bytes.
    ///
    /// Returns the number of fonts loaded from the data (can be multiple for font collections).
    pub fn load_font(&mut self, data: &[u8]) -> usize {
        let ids = self
            .font_system
            .db_mut()
            .load_font_source(cosmic_text::fontdb::Source::Binary(Arc::new(data.to_vec())));
        // `db_mut()` cleared cosmic's match cache, whether or not a face
        // loaded.
        self.match_ledger.clear();
        let count = ids.len();
        if count > 0 {
            // A new face can change which fallback resolves for any cached
            // string: drop every entry and move to a new generation, so a
            // shape made against the old font db is never stored or served.
            self.shaped_text_cache.invalidate();
        }
        count
    }

    /// Load a font from a file path.
    pub fn load_font_file(&mut self, path: &std::path::Path) -> std::io::Result<usize> {
        let data = std::fs::read(path)?;
        Ok(self.load_font(&data))
    }

    /// The font-db version: the shaped-text cache's generation, which
    /// every font load moves.
    pub fn version(&self) -> u64 {
        self.shaped_text_cache.generation()
    }

    /// Get a reference to the underlying cosmic-text FontSystem.
    pub fn cosmic_font_system(&self) -> &CosmicFontSystem {
        &self.font_system
    }

    /// Get a mutable reference to the underlying cosmic-text FontSystem.
    pub fn cosmic_font_system_mut(&mut self) -> &mut CosmicFontSystem {
        &mut self.font_system
    }

    /// Create a new text buffer for the given text and style.
    pub fn create_buffer(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> TextBuffer {
        self.match_ledger.observe_buffer(style);
        TextBuffer::new(&mut self.font_system, text, style, max_width)
    }
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new()
    }
}

/// A shaped text buffer ready for rendering.
///
/// Contains the shaped glyphs and layout information for a piece of text.
pub struct TextBuffer {
    buffer: Buffer,
    size: Size,
    max_lines: u32,
    /// Letter spacing (tracking) the buffer was styled with, in pixels.
    ///
    /// cosmic-text has no per-cluster tracking, so spacing is applied
    /// POST-shape: `measure_buffer` folds it into the measured width and
    /// `ShapedText::from_buffer` shifts each painted cluster by
    /// `letter_spacing x visual_cluster_index` — counted from the line's
    /// visual left edge, direction-aware for RTL-base lines (audit F1).
    /// Stored here so the render side reads the exact value this buffer
    /// was measured with.
    letter_spacing: f32,
    /// Whether the ellipsis search rewrote the text: the shape is not the
    /// caller's string, so the shaped-text cache never shares it across
    /// widths.
    truncated: bool,
}

impl TextBuffer {
    /// Create a new text buffer.
    pub fn new(
        font_system: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> Self {
        crate::note_shape();
        let display_text = match max_width.filter(|width| width.is_finite()) {
            Some(width)
                if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines == 1 =>
            {
                ellipsize_single_line(font_system, text, style, width)
            }
            Some(width)
                if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 1 =>
            {
                ellipsize_to_max_lines(font_system, text, style, width)
            }
            // With no width only line endings make lines: text with more
            // than `max_lines` of them keeps that many, the last ending in
            // the ellipsis, so the shape draws the lines it is measured at.
            None if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 1 => {
                ellipsize_unbounded(text, style.shape.max_lines).unwrap_or_else(|| text.to_string())
            }
            _ => text.to_string(),
        };
        let truncated = display_text != text;

        // Single-line text should not wrap while it is being shaped. Clipping
        // and ellipsis are handled by the style's overflow policy instead.
        //
        // F2: the wrap width handed to cosmic-text is the pipeline-wide
        // normalized width (1px-quantized for wrap/clip text, exact for
        // ellipsis text) so every occupant of a shaped-text cache lane —
        // on both the measure and render sides — saw the identical wrap
        // input. See `shaped_text_cache::shaping_max_width`.
        //
        // F4: unconstrained is `None`, never `Some(f32::MAX)`. cosmic-text
        // anchors RTL lines at the wrap width (`start_x = line_width`), so
        // a f32::MAX sentinel laid RTL text out at x ~ f32::MAX with a
        // ~f32::MAX measured width. `None` makes cosmic-text derive the
        // line width from the content. The key's width lane already
        // collapses `None` and non-finite widths into the one unbounded
        // lane (`WidthKey::Unbounded`), so cache keys are unchanged.
        let width = if style.shape.max_lines == 1 {
            None
        } else {
            crate::shaped_text_cache::shaping_max_width(style, max_width)
        };
        let buffer = shape_buffer(font_system, &display_text, style, width);

        // Calculate the actual size
        let size = measure_buffer(&buffer, style.shape.max_lines, style.shape.letter_spacing);

        Self {
            buffer,
            size,
            max_lines: style.shape.max_lines,
            letter_spacing: style.shape.letter_spacing,
            truncated,
        }
    }

    /// Get the size of the shaped text.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Get the width of the shaped text.
    pub fn width(&self) -> f32 {
        self.size.width
    }

    /// Get the height of the shaped text.
    pub fn height(&self) -> f32 {
        self.size.height
    }

    /// Get the underlying cosmic-text buffer.
    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    /// Get the maximum number of rendered lines.
    pub fn max_lines(&self) -> u32 {
        self.max_lines
    }

    /// Letter spacing (tracking) this buffer was styled with, in pixels.
    ///
    /// Applied post-shape per cluster — see the field docs. The render
    /// side reads this so painted glyph shifts match the tracking baked
    /// into [`Self::size`].
    pub fn letter_spacing(&self) -> f32 {
        self.letter_spacing
    }

    /// Whether the ellipsis search shortened the text.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Return caret x offsets for each grapheme boundary in the shaped text.
    ///
    /// Offsets are derived from this buffer's layout glyphs, so they match the
    /// actual glyph positions produced by shaping instead of independently
    /// measuring every prefix.
    ///
    /// KNOWN LIMITATION (audit F1): `letter_spacing` is NOT applied to
    /// caret offsets — they reflect untracked glyph positions. Tracked
    /// editable text is currently out of scope (tracking is used on
    /// static labels).
    pub fn caret_offsets(&self, text: &str) -> Vec<f32> {
        caret_offsets_from_layout(text, &self.buffer)
    }

    /// Get the Y offset of the first text baseline from the top of the buffer.
    ///
    /// Returns `None` if there are no layout runs (empty text).
    /// The baseline is where the bottom of most letters sit.
    pub fn first_baseline(&self) -> Option<f32> {
        self.buffer.layout_runs().next().map(|run| run.line_y)
    }

    /// Get the Y offset of the last text baseline from the top of the buffer.
    ///
    /// Returns `None` if there are no layout runs (empty text).
    /// For single-line text, this equals `first_baseline()`.
    ///
    /// Lines are counted VISUALLY: each layout run is one displayed line,
    /// so a soft-wrapped logical line contributes one count per wrap.
    /// (`run.line_i` is the *source* line index — every wrapped segment of
    /// one logical line shares it, so it must not drive the cap.)
    pub fn last_baseline(&self) -> Option<f32> {
        let cap = if self.max_lines > 0 {
            usize::try_from(self.max_lines).unwrap_or(usize::MAX)
        } else {
            usize::MAX
        };
        self.buffer
            .layout_runs()
            .take(cap)
            .last()
            .map(|run| run.line_y)
    }

    /// Calculate the position for the text based on alignment within bounds.
    ///
    /// Returns the top-left position where the text should be rendered.
    /// Uses optical centering for vertical center alignment - adjusts for the
    /// descent space so text appears visually centered rather than mathematically
    /// centered based on typographic bounds.
    pub fn position_in_bounds(&self, bounds: Rect, align: Align2) -> (f32, f32) {
        let text_size = self.size;

        let x = match align.horizontal() {
            Align::Min => bounds.left(),
            Align::Center => bounds.left() + (bounds.width() - text_size.width) / 2.0,
            Align::Max => bounds.right() - text_size.width,
        };

        let y = match align.vertical() {
            Align::Min => bounds.top(),
            Align::Center => bounds.top() + (bounds.height() - text_size.height) / 2.0,
            Align::Max => bounds.bottom() - text_size.height,
        };

        (x, y)
    }
}

/// Shape `text` wrapped at `width` logical pixels, or unbounded when
/// `width` is `None`.
///
/// F4: unconstrained shaping MUST pass `None` — cosmic-text uses the wrap
/// width as the RTL line anchor (`start_x = line_width`), so a finite
/// sentinel like `f32::MAX` would place every RTL glyph at x ~ f32::MAX.
/// With `None`, cosmic-text sizes the line to its content and RTL glyphs
/// span [0, content_width].
///
/// GPU-17: bidi paragraph separators cosmic-text keeps inside a line are
/// mapped first (see `text::separators`); this is the only `set_text` on
/// the production shaping path, so every shape kui makes is guarded.
fn shape_buffer(
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    width: Option<f32>,
) -> Buffer {
    let metrics = Metrics::new(style.font_size, style.font_size * style.shape.line_height);
    // `Buffer::new` would first shape an empty line in `Attrs::new()`: a
    // wasted shape, its allocations and a sans-serif font-match lookup on
    // every miss.
    // `set_text` below gives the buffer its only line.
    let mut buffer = Buffer::new_empty(metrics);
    buffer.set_size(width, None);

    let attrs = text_style_to_attrs(style);
    let shaping = match style.shape.shaping {
        TextShaping::Advanced | TextShaping::Numeric => Shaping::Advanced,
        TextShaping::Basic => Shaping::Basic,
    };
    // GPU-17: cosmic-text panics on a line holding bidi paragraphs of
    // different directions, and it splits lines at `\r` and `\n` only.
    let text = crate::separators::guard_paragraph_separators(text, style.shape.max_lines == 1);
    buffer.set_text(&text, &attrs, shaping, None);
    buffer.shape_until_scroll(font_system, false);
    buffer
}

fn ellipsize_single_line(
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    max_width: f32,
) -> String {
    if max_width <= 0.0 || text.is_empty() {
        return String::new();
    }

    if measure_single_line_width(font_system, text, style) <= max_width {
        return text.to_string();
    }

    if measure_single_line_width(font_system, ELLIPSIS, style) > max_width {
        return String::new();
    }

    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    let mut low = 0;
    let mut high = graphemes.len();

    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate = format!("{}{}", graphemes[..mid].concat(), ELLIPSIS);
        if measure_single_line_width(font_system, &candidate, style) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }

    format!("{}{}", graphemes[..low].concat(), ELLIPSIS)
}

fn measure_single_line_width(
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
) -> f32 {
    measure_buffer(
        &shape_buffer(font_system, text, style, None),
        1,
        style.shape.letter_spacing,
    )
    .width
}

/// Count the VISUAL lines in a shaped buffer: one per layout run.
///
/// See [`measure_buffer`] for why `run.line_i` must not drive this count.
fn visual_line_count(buffer: &Buffer) -> u32 {
    u32::try_from(buffer.layout_runs().count()).unwrap_or(u32::MAX)
}

/// Rewrite `text` so that, wrapped at `max_width`, it occupies at most
/// `style.shape.max_lines` visual lines, ending in an ellipsis when truncated.
///
/// Multi-line sibling of [`ellipsize_single_line`]: the same grapheme-prefix
/// binary search, but with a *line-count* predicate — wrapping at
/// `max_width` already guarantees each line fits the width, so only the
/// line budget needs checking. Returns the text unchanged when it already
/// fits, and an empty string when not even the ellipsis fits on one line.
fn ellipsize_to_max_lines(
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    max_width: f32,
) -> String {
    if max_width <= 0.0 || text.is_empty() {
        return String::new();
    }

    let line_budget = style.shape.max_lines;
    let fits = |font_system: &mut CosmicFontSystem, candidate: &str| {
        visual_line_count(&shape_buffer(
            font_system,
            candidate,
            style,
            Some(max_width),
        )) <= line_budget
    };

    if fits(font_system, text) {
        return text.to_string();
    }

    if measure_single_line_width(font_system, ELLIPSIS, style) > max_width {
        return String::new();
    }

    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    let mut low = 0;
    let mut high = graphemes.len();

    while low < high {
        let mid = (low + high).div_ceil(2);
        let candidate = format!("{}{}", graphemes[..mid].concat(), ELLIPSIS);
        if fits(font_system, &candidate) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }

    format!("{}{}", graphemes[..low].concat(), ELLIPSIS)
}

/// `text` with no width and more lines than `max_lines` (split as
/// cosmic-text splits them, after the separator guard [`shape_buffer`]
/// applies): its first `max_lines` lines, the last ending in the ellipsis;
/// `None` when it has no more lines than that. With no width only line
/// endings make lines, and each is a grapheme boundary, so this is the
/// prefix [`ellipsize_to_max_lines`]'s search would find, with no shape.
fn ellipsize_unbounded(text: &str, max_lines: u32) -> Option<String> {
    let guarded = crate::separators::guard_paragraph_separators(text, false);
    let last = (max_lines as usize).checked_sub(1)?;
    let (line, ending) = LineIter::new(&guarded).nth(last)?;
    // A line that ends in a line ending has another after it: more text,
    // or the empty last line `Buffer::set_text` adds.
    if ending == LineEnding::None {
        return None;
    }
    let mut cut = String::with_capacity(line.end + ELLIPSIS.len());
    cut.push_str(&guarded[..line.end]);
    cut.push_str(ELLIPSIS);
    Some(cut)
}

/// Measure the size of a shaped buffer.
///
/// Lines are counted VISUALLY: each layout run is one displayed line, so a
/// soft-wrapped logical line contributes one count per wrap. (`run.line_i`
/// is the *source* line index — every wrapped segment of one logical line
/// shares it, so grouping by it would measure wrapped text one line tall
/// and cap `max_lines` against logical lines.)
///
/// `letter_spacing` is applied POST-shape (audit F1): each line widens by
/// `letter_spacing x (cluster_count - 1)` — one tracking gap between each
/// pair of visually adjacent clusters, none after the last. This mirrors
/// exactly the per-cluster shifts `ShapedText::from_buffer` applies at
/// paint time (visual-order indexing, direction-aware for RTL-base
/// lines), so measure == paint in both directions: the widening equals
/// the visually-rightmost cluster's paint shift regardless of which end
/// of the glyph vec that cluster sits at. Because the spacing is added
/// AFTER cosmic-text laid the line out, wrap decisions use untracked
/// advances — a documented limitation pinned by
/// `letter_spacing_does_not_change_wrap_decisions`.
///
/// A line's untracked width is the maximum glyph right edge (`x + w`),
/// not the LAST glyph's right edge: cosmic-text emits RTL-base lines
/// right-to-left with x DECREASING, so their last emitted glyph is the
/// LEFTMOST one (F4). For LTR lines the two formulas agree — glyph x is
/// non-decreasing in emission order.
fn measure_buffer(buffer: &Buffer, max_lines: u32, letter_spacing: f32) -> Size {
    let mut width: f32 = 0.0;
    let mut displayed_lines: u32 = 0;

    let metrics = buffer.metrics();

    for run in buffer.layout_runs() {
        if max_lines > 0 && displayed_lines >= max_lines {
            break;
        }
        displayed_lines += 1;

        // Track maximum width (max glyph right edge — see the doc above
        // for why this must not read only the last glyph).
        if !run.glyphs.is_empty() {
            let tracking = letter_spacing
                * crate::buffer_cache::cluster_count(run.glyphs).saturating_sub(1) as f32;
            let right_edge = run
                .glyphs
                .iter()
                .map(|glyph| glyph.x + glyph.w)
                .fold(0.0_f32, f32::max);
            // A style that can wrap takes cosmic-text's own line width too:
            // its word-by-word sum can land past the glyph chain's edge, and
            // the wrap test compares that sum, so text measured unbounded
            // would wrap at its own measured width. Single-line styles never
            // wrap and keep the edge, which a numeric table repeats bit for
            // bit (`NumericFace::place`). Two cases still re-wrap at their
            // own width: a line hidden by `max_lines` wider than the shown
            // ones (not counted here; one more shape, the same lines drawn),
            // and negative tracking, which brings the width under the
            // untracked line width (a label committed tight wraps).
            let edge = if max_lines == 1 {
                right_edge
            } else {
                right_edge.max(run.line_w)
            };
            width = width.max(edge + tracking);
        }
    }

    // Height is number of lines times line height
    let line_count = displayed_lines.max(1) as f32;
    let height = line_count * metrics.line_height;

    Size::new(width.ceil(), height.ceil())
}

fn caret_offsets_from_layout(text: &str, buffer: &Buffer) -> Vec<f32> {
    let grapheme_count = UnicodeSegmentation::graphemes(text, true).count();
    let mut offsets = Vec::with_capacity(grapheme_count + 1);
    push_caret_stops(text, &mut offsets, |byte_index| {
        caret_x_for_byte_index(buffer, byte_index)
    });
    offsets
}

/// Push one caret stop per grapheme boundary of `text`, start and end
/// included, reading each through `caret_x` at its byte index in the
/// guarded text.
pub(crate) fn push_caret_stops(
    text: &str,
    out: &mut Vec<f32>,
    mut caret_x: impl FnMut(usize) -> f32,
) {
    use crate::separators::guarded_byte_index;

    // GPU-17: the buffer holds the guarded text, where each separator is
    // one byte, so each stop is read at its guarded byte index. The guard
    // maps char by char, so that index grows by each grapheme's guarded
    // length: one walk over the text for all stops.
    let mut byte_index = 0;
    for grapheme in UnicodeSegmentation::graphemes(text, true) {
        out.push(caret_x(byte_index));
        byte_index += guarded_byte_index(grapheme, grapheme.len());
    }
    out.push(caret_x(byte_index));
}

fn caret_x_for_byte_index(buffer: &Buffer, byte_index: usize) -> f32 {
    let Some(run) = buffer.layout_runs().next() else {
        return 0.0;
    };
    caret_x_in_line(run.glyphs.iter(), run.text, byte_index)
}

/// The caret x at `byte_index` of `line_text` (the guarded text of the
/// line `glyphs` lay out). A stop inside a cluster, such as a ligature,
/// splits the cluster's advance by characters.
pub(crate) fn caret_x_in_line<'a>(
    glyphs: impl Iterator<Item = &'a cosmic_text::LayoutGlyph> + Clone,
    line_text: &str,
    byte_index: usize,
) -> f32 {
    for glyph in glyphs.clone() {
        if byte_index == glyph.start {
            return if glyph.level.is_rtl() {
                glyph.x + glyph.w
            } else {
                glyph.x
            };
        }

        if byte_index > glyph.start && byte_index < glyph.end {
            // The engine's line text is the caller's: a shape of other text
            // (an ellipsis cut) can name a range it does not hold, which
            // falls back to the cluster's leading edge.
            let offset = line_text
                .get(glyph.start..glyph.end)
                .and_then(|cluster| {
                    let before = cluster.get(..byte_index - glyph.start)?.chars().count();
                    let total = cluster.chars().count().max(1);
                    Some(glyph.w * (before as f32) / (total as f32))
                })
                .unwrap_or(0.0);

            return if glyph.level.is_rtl() {
                glyph.x + glyph.w - offset
            } else {
                glyph.x + offset
            };
        }

        if byte_index == glyph.end {
            return if glyph.level.is_rtl() {
                glyph.x
            } else {
                glyph.x + glyph.w
            };
        }
    }

    glyphs.last().map_or(0.0, |glyph| {
        if glyph.level.is_rtl() {
            glyph.x
        } else {
            glyph.x + glyph.w
        }
    })
}

/// Convert KUI TextStyle to cosmic-text Attrs.
///
/// The family name is the interned `&'static str`, so the attrs borrow
/// nothing from `style`.
///
/// Only [`TextShaping::Numeric`] carries font features, and they cost
/// allocations on a shaping miss (none on a hit). Each numeric buffer
/// shaped allocates this feature `Vec`, cosmic-text's copy of it into each
/// line's owned attrs, and, for every word shaped and every fallback font
/// tried, two more: the attrs copy `AttrsList::get_span` returns and the
/// harfrust feature list. So a numeric miss costs at least four `Vec`s more
/// than an `Advanced` one. An ellipsized single-line miss shapes one buffer
/// per width probe (the full text, the ellipsis, then a binary search over
/// the graphemes, about log2 of their count), and pays that per probe.
pub(crate) fn text_style_to_attrs(style: &TextStyle) -> Attrs<'static> {
    let family = match style.shape.family {
        Some(family) => Family::Name(family.name()),
        None => Family::SansSerif,
    };

    let attrs = Attrs::new()
        .weight(font_weight_to_cosmic(style.shape.weight))
        .style(font_style_to_cosmic(style.shape.style))
        .family(family);
    match style.shape.shaping {
        TextShaping::Numeric => attrs.font_features(numeric_features()),
        TextShaping::Advanced | TextShaping::Basic => attrs,
    }
}

/// [`NUMERIC_FEATURES`] as cosmic-text font features.
fn numeric_features() -> FontFeatures {
    FontFeatures {
        features: NUMERIC_FEATURES
            .iter()
            .map(|(tag, value)| Feature {
                tag: FeatureTag::new(tag),
                value: *value,
            })
            .collect(),
    }
}

/// Convert KUI FontWeight to cosmic-text Weight.
fn font_weight_to_cosmic(weight: FontWeight) -> Weight {
    Weight(weight.to_numeric())
}

/// Convert KUI FontStyle to cosmic-text Style.
fn font_style_to_cosmic(style: FontStyle) -> Style {
    match style {
        FontStyle::Normal => Style::Normal,
        FontStyle::Italic => Style::Italic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_text_system_creation() {
        let system = TextSystem::new();
        assert_eq!(system.version(), 0);
    }

    #[test]
    fn test_text_buffer_creation() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Hello, World!", &style, None);

        // Buffer should have non-zero size
        assert!(buffer.width() > 0.0);
        assert!(buffer.height() > 0.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_follow_shaped_width() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("abc", &style, None);
        let offsets = buffer.caret_offsets("abc");

        assert_eq!(offsets.len(), 4);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!((offsets[3] - buffer.width()).abs() < 1.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_follow_grapheme_boundaries() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("e\u{301}b", &style, None);
        let offsets = buffer.caret_offsets("e\u{301}b");

        assert_eq!(offsets.len(), 3);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!((offsets[2] - buffer.width()).abs() < 1.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_empty_text() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("", &style, None);

        assert_eq!(buffer.caret_offsets(""), vec![0.0]);
    }

    #[test]
    fn test_text_buffer_empty() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("", &style, None);

        // Empty buffer should still have height (one line)
        assert!(buffer.height() > 0.0);
    }

    #[test]
    fn test_text_buffer_multiline() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let single_line = system.create_buffer("Hello", &style, None);
        let multi_line = system.create_buffer("Hello\nWorld", &style, None);

        // Multi-line should be taller
        assert!(multi_line.height() > single_line.height());
    }

    #[test]
    fn test_text_buffer_with_custom_font_family() {
        let mut system = TextSystem::new();
        let style = TextStyle::default().font_family("AFontThatProbablyDoesNotExist");

        // Should shape successfully (cosmic-text will fall back if unavailable).
        let buffer = system.create_buffer("Hello", &style, None);
        assert!(buffer.height() > 0.0);
    }

    #[test]
    fn numeric_attrs_carry_the_feature_table() {
        let attrs = text_style_to_attrs(&TextStyle::default().numeric());
        let features: Vec<([u8; 4], u32)> = attrs
            .font_features
            .features
            .iter()
            .map(|feature| (*feature.tag.as_bytes(), feature.value))
            .collect();
        assert_eq!(features, NUMERIC_FEATURES);
        assert_eq!(
            NUMERIC_FEATURES
                .map(|(tag, value)| (String::from_utf8_lossy(&tag).into_owned(), value)),
            [
                ("calt".to_owned(), 0),
                ("liga".to_owned(), 0),
                ("clig".to_owned(), 0),
                ("kern".to_owned(), 0),
                ("rand".to_owned(), 0),
                ("tnum".to_owned(), 1),
            ],
            "the numeric table: contextual alternates, ligatures, kerning and random \
             alternates off, tabular figures on"
        );
        assert_eq!(
            attrs,
            text_style_to_attrs(&TextStyle::default()).font_features(attrs.font_features.clone())
        );
    }

    #[test]
    fn default_and_basic_attrs_carry_no_features() {
        for style in [
            TextStyle::default(),
            TextStyle::default().disable_ligatures(),
            TextStyle::default().font_family("Inter").bold().italic(),
        ] {
            assert!(
                text_style_to_attrs(&style)
                    .font_features
                    .features
                    .is_empty(),
                "{style:?}"
            );
        }
    }

    #[test]
    fn test_position_in_bounds_left_top() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        let bounds = Rect::from_xywh(100.0, 100.0, 200.0, 50.0);
        let (x, y) = buffer.position_in_bounds(bounds, Align2::LEFT_TOP);

        assert_eq!(x, 100.0);
        assert_eq!(y, 100.0);
    }

    #[test]
    fn test_position_in_bounds_center() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let (x, y) = buffer.position_in_bounds(bounds, Align2::CENTER_CENTER);

        // Should be centered
        let expected_x = (200.0 - buffer.width()) / 2.0;
        let expected_y = (100.0 - buffer.height()) / 2.0;

        assert!((x - expected_x).abs() < 0.1);
        assert!((y - expected_y).abs() < 0.1);
    }

    #[test]
    fn test_position_in_bounds_right_bottom() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let (x, y) = buffer.position_in_bounds(bounds, Align2::RIGHT_BOTTOM);

        // Should be at right-bottom
        let expected_x = 200.0 - buffer.width();
        let expected_y = 100.0 - buffer.height();

        assert!((x - expected_x).abs() < 0.1);
        assert!((y - expected_y).abs() < 0.1);
    }

    #[test]
    fn test_font_weight_conversion() {
        assert_eq!(font_weight_to_cosmic(FontWeight::Normal).0, 400);
        assert_eq!(font_weight_to_cosmic(FontWeight::Bold).0, 700);
        assert_eq!(font_weight_to_cosmic(FontWeight::Thin).0, 100);
    }

    #[test]
    fn test_font_style_conversion() {
        assert!(matches!(
            font_style_to_cosmic(FontStyle::Normal),
            Style::Normal
        ));
        assert!(matches!(
            font_style_to_cosmic(FontStyle::Italic),
            Style::Italic
        ));
    }

    #[test]
    fn test_all_nine_alignment_positions() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);
        let text_w = buffer.width();
        let text_h = buffer.height();

        // Test all 9 alignment positions
        let test_cases = [
            (Align2::LEFT_TOP, 0.0, 0.0),
            (Align2::CENTER_TOP, (200.0 - text_w) / 2.0, 0.0),
            (Align2::RIGHT_TOP, 200.0 - text_w, 0.0),
            (Align2::LEFT_CENTER, 0.0, (100.0 - text_h) / 2.0),
            (
                Align2::CENTER_CENTER,
                (200.0 - text_w) / 2.0,
                (100.0 - text_h) / 2.0,
            ),
            (Align2::RIGHT_CENTER, 200.0 - text_w, (100.0 - text_h) / 2.0),
            (Align2::LEFT_BOTTOM, 0.0, 100.0 - text_h),
            (
                Align2::CENTER_BOTTOM,
                (200.0 - text_w) / 2.0,
                100.0 - text_h,
            ),
            (Align2::RIGHT_BOTTOM, 200.0 - text_w, 100.0 - text_h),
        ];

        for (align, expected_x, expected_y) in test_cases {
            let (x, y) = buffer.position_in_bounds(bounds, align);
            assert!(
                (x - expected_x).abs() < 0.1,
                "Alignment {:?}: x={}, expected={}",
                align,
                x,
                expected_x
            );
            assert!(
                (y - expected_y).abs() < 0.1,
                "Alignment {:?}: y={}, expected={}",
                align,
                y,
                expected_y
            );
        }
    }

    #[test]
    fn test_text_wrapping() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();

        // Create buffer without width constraint
        let no_wrap = system.create_buffer("Hello World This Is A Long Text", &style, None);

        // Create buffer with width constraint (should wrap)
        let wrapped = system.create_buffer("Hello World This Is A Long Text", &style, Some(50.0));

        // Wrapped text should be narrower but taller
        assert!(wrapped.width() <= 50.0 + 10.0); // Allow some tolerance
        assert!(wrapped.height() >= no_wrap.height());
    }

    #[test]
    fn single_line_text_does_not_wrap_when_width_constrained() {
        let mut system = TextSystem::new();
        let style = TextStyle::default()
            .max_lines(1)
            .overflow(TextOverflow::Clip);

        let unconstrained = system.create_buffer("Hello World This Is A Long Text", &style, None);
        let constrained =
            system.create_buffer("Hello World This Is A Long Text", &style, Some(50.0));

        assert_eq!(constrained.height(), unconstrained.height());
        assert!(constrained.width() > 50.0);
    }

    /// F4: unconstrained shaping must hand cosmic-text `None`, not
    /// `Some(f32::MAX)`. cosmic-text anchors RTL lines at the wrap width
    /// (`start_x = line_width` in `ShapeLine::layout`), so a `f32::MAX`
    /// wrap width laid RTL text out at x ~ f32::MAX with a ~f32::MAX
    /// measured width — RTL text was unusable end-to-end.
    #[test]
    fn unconstrained_rtl_text_lays_out_finite_and_content_sized() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        // Hebrew "shalom" — pure RTL, four letter clusters.
        let buffer = system.create_buffer("\u{5e9}\u{5dc}\u{5d5}\u{5dd}", &style, None);

        let width = buffer.width();
        assert!(
            width.is_finite(),
            "measured width must be finite, got {width}"
        );
        assert!(width > 0.0, "Hebrew glyphs must measure non-zero wide");

        let cosmic = buffer.buffer();
        let run = cosmic.layout_runs().next().expect("one layout run");
        assert!(!run.glyphs.is_empty(), "Hebrew text must produce glyphs");

        // Content-sized: a single unconstrained line is exactly as wide
        // as its glyph advances (modulo the public ceil()).
        let advance_sum: f32 = run.glyphs.iter().map(|glyph| glyph.w).sum();
        assert!(
            width >= advance_sum - 0.5 && width <= advance_sum + 1.0,
            "measured width {width} must be content-sized (advance sum {advance_sum})"
        );

        // Every glyph must lie within [0, measured_width] — RTL lines
        // anchor at the line width and walk leftward to x = 0.
        for (i, glyph) in run.glyphs.iter().enumerate() {
            assert!(
                glyph.x >= -0.01 && glyph.x + glyph.w <= width + 0.01,
                "glyph {i} spans [{}, {}], outside [0, {width}]",
                glyph.x,
                glyph.x + glyph.w
            );
        }
    }

    #[test]
    fn single_line_ellipsis_text_fits_width_constraint() {
        let mut system = TextSystem::new();
        let style = TextStyle::default().single_line();
        let text = "Retry Secure Storage";

        let natural = system.create_buffer(text, &style, None);
        let constrained = system.create_buffer(text, &style, Some(72.0));

        assert!(natural.width() > constrained.width());
        assert!(constrained.width() <= 72.0);
        assert_eq!(constrained.height(), natural.height());
        assert_eq!(constrained.max_lines(), 1);
    }

    #[test]
    fn ellipsis_text_renders_empty_when_even_ellipsis_cannot_fit() {
        let mut system = TextSystem::new();
        let style = TextStyle::default().single_line();

        let constrained = system.create_buffer("Retry", &style, Some(1.0));

        assert_eq!(constrained.width(), 0.0);
        assert!(constrained.height() > 0.0);
    }

    /// Count VISUAL laid-out lines in a shaped buffer (one per layout run;
    /// `run.line_i` is the logical/source line and undercounts soft wraps).
    fn shaped_line_count(buffer: &TextBuffer) -> usize {
        buffer.buffer().layout_runs().count()
    }

    #[test]
    fn multi_line_ellipsis_caps_shaped_buffer_to_max_lines() {
        let mut system = TextSystem::new();
        let style = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let text = "U.S. International Trade in Goods and Services balance report";

        let constrained = system.create_buffer(text, &style, Some(90.0));

        // The rewritten display text must wrap to at most two laid-out
        // lines — not merely be *measured* as two lines while extra
        // lines linger in the buffer (and previously got rendered).
        assert!(
            shaped_line_count(&constrained) <= 2,
            "expected at most 2 shaped lines, got {}",
            shaped_line_count(&constrained)
        );
        assert!(constrained.width() <= 90.0);
        // Height stays exactly the two-line cap.
        let metrics_height = constrained.buffer().metrics().line_height * 2.0;
        assert!((constrained.height() - metrics_height.ceil()).abs() < 1.0);
    }

    #[test]
    fn multi_line_ellipsis_is_no_op_when_text_fits_max_lines() {
        let mut system = TextSystem::new();
        let plain = TextStyle::default().max_lines(2);
        let ellipsized = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let text = "Goods and Services";

        let baseline = system.create_buffer(text, &plain, Some(120.0));
        let constrained = system.create_buffer(text, &ellipsized, Some(120.0));

        // Fits within two wrapped lines: no rewrite, identical geometry.
        assert_eq!(constrained.size(), baseline.size());
        assert_eq!(
            shaped_line_count(&constrained),
            shaped_line_count(&baseline)
        );
    }

    #[test]
    fn multi_line_ellipsis_renders_empty_when_even_ellipsis_cannot_fit() {
        let mut system = TextSystem::new();
        let style = TextStyle::default()
            .max_lines(3)
            .overflow(TextOverflow::Ellipsis);

        let constrained = system.create_buffer("Pattern day", &style, Some(1.0));

        assert_eq!(constrained.width(), 0.0);
        assert!(constrained.height() > 0.0);
    }

    #[test]
    fn letter_spacing_widens_measured_width_per_cluster_gap() {
        let mut system = TextSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(2.0);

        let base = system.create_buffer("AAAA", &untracked, None);
        let spaced = system.create_buffer("AAAA", &tracked, None);

        // 4 clusters -> 3 inter-cluster gaps of 2px each. The raw width
        // grows by exactly 6.0 before the shared `ceil()`, so the
        // ceiled public widths differ by exactly 6.0 as well.
        let delta = spaced.width() - base.width();
        assert!(
            (delta - 6.0).abs() < 0.001,
            "expected +6.0px from 3 gaps x 2.0px tracking, got {delta}"
        );
    }

    #[test]
    fn letter_spacing_groups_combining_marks_into_one_cluster() {
        let mut system = TextSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(3.0);
        // "e" + COMBINING ACUTE ACCENT + "b": two grapheme clusters.
        // The combining mark must NOT receive its own tracking gap.
        let text = "e\u{301}b";

        let base = system.create_buffer(text, &untracked, None);
        let spaced = system.create_buffer(text, &tracked, None);

        let delta = spaced.width() - base.width();
        assert!(
            (delta - 3.0).abs() < 0.001,
            "expected +3.0px from exactly ONE inter-cluster gap, got {delta}"
        );
    }

    #[test]
    fn sub_pixel_letter_spacing_accumulates_across_clusters() {
        // client-app tracks 9px labels at 0.27px. Sub-pixel spacing must
        // accumulate in f32 across clusters — 10 gaps x 0.27px = +2.7px —
        // not vanish to zero (or blow up to 1px) via per-glyph rounding.
        let mut system = TextSystem::new();
        let untracked = TextStyle {
            font_size: 9.0,
            ..TextStyle::default()
        };
        let tracked = TextStyle {
            font_size: 9.0,
            ..TextStyle::default()
        }
        .letter_spacing(0.27);
        let text = "MMMMMMMMMMM"; // 11 clusters, 10 gaps

        let base = system.create_buffer(text, &untracked, None);
        let spaced = system.create_buffer(text, &tracked, None);

        // Raw delta is exactly 2.7px; the public widths are ceiled, so
        // the observable delta is 2.0..=3.0 px.
        let delta = spaced.width() - base.width();
        assert!(
            (2.0..=3.0).contains(&delta),
            "expected ~2.7px accumulated sub-pixel tracking, got {delta}"
        );
    }

    #[test]
    fn single_line_ellipsis_accounts_for_letter_spacing() {
        let mut system = TextSystem::new();
        let style = TextStyle::default().single_line().letter_spacing(2.0);
        let text = "Retry Secure Storage";

        let natural = system.create_buffer(text, &style, None);
        let constrained = system.create_buffer(text, &style, Some(72.0));

        // The ellipsis binary search must measure TRACKED widths, so the
        // truncated text still fits the constraint with tracking applied.
        assert!(natural.width() > constrained.width());
        assert!(
            constrained.width() <= 72.0,
            "tracked ellipsis text must fit its max width, got {}",
            constrained.width()
        );
    }

    /// KNOWN LIMITATION (audit F1, deliberate): letter spacing is applied
    /// POST-shape, so cosmic-text's wrap decisions are made with the
    /// UNTRACKED advances. Wrap-enabled tracked text therefore breaks
    /// lines exactly like its untracked twin, and the measured (and
    /// painted) line width includes the tracking and may exceed
    /// `max_width` by up to `letter_spacing x (clusters_per_line - 1)`.
    /// Single-line and ellipsized text (every client-app call site) is
    /// exact. This test pins the behavior so a change to it is a
    /// conscious decision, not drift.
    #[test]
    fn letter_spacing_does_not_change_wrap_decisions() {
        let mut system = TextSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(3.0);
        let text = "Hello World This Is A Long Text";

        let base = system.create_buffer(text, &untracked, Some(100.0));
        let spaced = system.create_buffer(text, &tracked, Some(100.0));

        assert_eq!(
            shaped_line_count(&spaced),
            shaped_line_count(&base),
            "wrap decisions must use untracked advances (documented F1 limitation)"
        );
        assert!(
            spaced.width() > base.width(),
            "tracking must still widen the measured lines"
        );
    }

    #[test]
    fn test_text_buffer_with_different_font_sizes() {
        let mut system = TextSystem::new();

        let small_style = TextStyle {
            font_size: 10.0,
            ..Default::default()
        };

        let large_style = TextStyle {
            font_size: 24.0,
            ..Default::default()
        };

        let small = system.create_buffer("Test", &small_style, None);
        let large = system.create_buffer("Test", &large_style, None);

        // Larger font should produce larger dimensions
        assert!(large.width() > small.width());
        assert!(large.height() > small.height());
    }

    #[test]
    fn test_text_buffer_unicode() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();

        // Test various Unicode characters
        let ascii = system.create_buffer("Hello", &style, None);
        let chinese = system.create_buffer("你好", &style, None);
        let emoji = system.create_buffer("😀", &style, None);

        // All should produce valid buffers
        assert!(ascii.width() > 0.0);
        assert!(ascii.height() > 0.0);
        assert!(chinese.height() > 0.0); // Width might be 0 if no CJK font
        assert!(emoji.height() > 0.0); // Width might be 0 if no emoji font
    }

    #[test]
    fn test_font_version_increments() {
        let system = TextSystem::new();
        assert_eq!(system.version(), 0);

        // Note: We can't easily test font loading without a font file,
        // but we can verify the version mechanism works
        let initial_version = system.version();
        assert_eq!(initial_version, 0);
    }

    #[test]
    fn load_font_with_invalid_bytes_does_not_bump_version() {
        // Failed loads register zero faces: the font db is unchanged,
        // so no cache generation rolls over (the version is the
        // shaped-text cache's generation; a spurious bump would drop
        // every shaped entry for nothing).
        let mut system = TextSystem::new();
        assert_eq!(system.load_font(&[0xDE, 0xAD, 0xBE, 0xEF]), 0);
        assert_eq!(system.version(), 0);
    }

    #[test]
    fn test_text_buffer_size_struct() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        let size = buffer.size();
        assert_eq!(size.width, buffer.width());
        assert_eq!(size.height, buffer.height());
    }

    #[test]
    fn test_position_with_offset_bounds() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Test", &style, None);

        // Test with non-zero origin bounds
        let bounds = Rect::from_xywh(50.0, 75.0, 200.0, 100.0);
        let (x, y) = buffer.position_in_bounds(bounds, Align2::LEFT_TOP);

        assert_eq!(x, 50.0);
        assert_eq!(y, 75.0);
    }

    #[test]
    fn test_first_baseline() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Hello", &style, None);

        // Single line text should have a first baseline
        let baseline = buffer.first_baseline();
        assert!(baseline.is_some());

        // Baseline should be within the text height
        let bl = baseline.unwrap();
        assert!(bl >= 0.0);
        assert!(bl <= buffer.height());
    }

    #[test]
    fn test_last_baseline() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Hello", &style, None);

        // Single line text: first and last baseline should be the same
        let first = buffer.first_baseline();
        let last = buffer.last_baseline();
        assert_eq!(first, last);
    }

    #[test]
    fn test_multiline_baselines() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("Hello\nWorld", &style, None);

        let first = buffer.first_baseline();
        let last = buffer.last_baseline();

        assert!(first.is_some());
        assert!(last.is_some());

        // Last baseline should be below first baseline for multiline
        assert!(last.unwrap() > first.unwrap());
    }

    #[test]
    fn test_empty_text_baseline() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("", &style, None);

        // Empty text should have no layout runs, hence no baseline
        // Note: cosmic-text might still return a run for empty text
        // so we just verify the result is sensible
        let first = buffer.first_baseline();
        let last = buffer.last_baseline();

        // Both should be consistent (either both Some or both None)
        assert_eq!(first.is_some(), last.is_some());
    }

    /// The deterministic face this crate's tests bundle (`fonts/`), so this test scans one face
    /// rather than the host's system fonts.
    const TUFFY: &[u8] = include_bytes!("../fonts/Tuffy.ttf");

    /// Shaping in a style the text system has not matched counts one
    /// scan; a font load clears cosmic's match cache, so the next shape in
    /// any style scans again.
    #[test]
    fn a_new_style_counts_one_scan_and_a_font_load_resets_it() {
        use crate::FontMatchScans;
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        let mut scans = |text: &str, style: &TextStyle| {
            let before = FontMatchScans::this_thread();
            let _ = system.create_buffer(text, style, None);
            FontMatchScans::this_thread().since(before).total()
        };
        assert_eq!(scans("first", &TextStyle::default()), 1);
        assert_eq!(scans("second", &TextStyle::default()), 0);
        assert_eq!(scans("bold", &TextStyle::default().bold()), 1);
        assert_eq!(scans("bold again", &TextStyle::default().bold()), 0);
        assert!(system.load_font(TUFFY) > 0);
        let before = FontMatchScans::this_thread();
        let _ = system.create_buffer("after a load", &TextStyle::default(), None);
        assert_eq!(FontMatchScans::this_thread().since(before).total(), 1);
    }

    /// `db_mut()` clears cosmic's match cache even when the bytes hold no
    /// face, so a load that finds none resets the ledger too. cosmic's
    /// cached match list is an `Arc`, so a new one after the load proves
    /// cosmic matched the style again.
    #[test]
    fn a_font_load_that_finds_no_face_still_resets_the_match_cache() {
        use crate::FontMatchScans;
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        let style = TextStyle::default();
        let _ = system.create_buffer("first", &style, None);
        let matched = system
            .cosmic_font_system_mut()
            .get_font_matches(&text_style_to_attrs(&style));
        assert_eq!(system.load_font(b"not a font"), 0);
        let before = FontMatchScans::this_thread();
        let _ = system.create_buffer("after a load that found no face", &style, None);
        assert_eq!(FontMatchScans::this_thread().since(before).total(), 1);
        let rematched = system
            .cosmic_font_system_mut()
            .get_font_matches(&text_style_to_attrs(&style));
        assert!(
            !Arc::ptr_eq(&matched, &rematched),
            "cosmic matched the style again"
        );
    }

    /// A buffer matches its own style alone: shaping no empty line first,
    /// it never looks up the default style for itself.
    #[test]
    fn a_buffer_matches_only_its_own_style() {
        use crate::FontMatchScans;
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        let mut scans = |text: &str, style: &TextStyle| {
            let before = FontMatchScans::this_thread();
            let _ = system.create_buffer(text, style, None);
            FontMatchScans::this_thread().since(before).total()
        };
        assert_eq!(scans("bold", &TextStyle::default().bold()), 1, "bold only");
        assert_eq!(scans("bold again", &TextStyle::default().bold()), 0);
        assert_eq!(
            scans("plain", &TextStyle::default()),
            1,
            "the bold buffer did not match the default style"
        );
    }

    /// A shaping miss shapes the caller's text and nothing else: no empty
    /// line in `Attrs::new()` first. Read in cosmic's own match cache,
    /// which clears when a lookup finds it at 256 entries: 254 family
    /// buffers leave 254 entries, so the 255th family's buffer (two lookups
    /// of its key) does not clear it. A phantom sans-serif key would be the
    /// 256th entry and the second lookup would clear it.
    #[test]
    fn a_miss_shapes_no_empty_line() {
        use crate::TextCounters;
        use crate::match_ledger::COSMIC_MATCH_CACHE_LIMIT;
        let family = |index: usize| TextStyle::default().font_family(format!("Family {index}"));
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        let filling = COSMIC_MATCH_CACHE_LIMIT - 2;
        let before = TextCounters::this_thread();
        for index in 0..filling {
            let _ = system.create_buffer("x", &family(index), None);
        }
        assert_eq!(
            TextCounters::this_thread().since(before).shape_invocations,
            filling as u64,
            "one shape per buffer"
        );
        let first = system
            .cosmic_font_system_mut()
            .get_font_matches(&text_style_to_attrs(&family(0)));
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic holds the first family"
        );
        let _ = system.create_buffer("x", &family(filling), None);
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic's cache holds the families alone, so it did not fill and clear"
        );
    }

    /// The ledger's limit at cosmic's 256-entry cap: a buffer of non-empty
    /// text looks its key up at least twice (its run, then its ellipsis),
    /// so the buffer whose first lookup fills cosmic's cache finds it full
    /// on the next, clears it and scans that key again, while the ledger
    /// counts one scan. A match list cosmic has dropped is held by this
    /// test alone.
    #[test]
    fn the_buffer_that_fills_cosmics_match_cache_scans_its_style_twice() {
        use crate::FontMatchScans;
        use crate::match_ledger::COSMIC_MATCH_CACHE_LIMIT;
        let family = |index: usize| TextStyle::default().font_family(format!("Family {index}"));
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        // 255 families: one entry short of the cap.
        let filling = COSMIC_MATCH_CACHE_LIMIT - 1;
        for index in 0..filling {
            let _ = system.create_buffer("x", &family(index), None);
        }
        let first = system
            .cosmic_font_system_mut()
            .get_font_matches(&text_style_to_attrs(&family(0)));
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic holds the first family"
        );
        let before = FontMatchScans::this_thread();
        let _ = system.create_buffer("x", &family(filling), None);
        assert_eq!(FontMatchScans::this_thread().since(before).total(), 1);
        assert_eq!(
            Arc::strong_count(&first),
            1,
            "cosmic cleared its full cache inside that one buffer"
        );
    }
}

/// GPU-17 (`framework-audit-2026-09-22-correctness.md:135`): mixed-direction
/// text with a bidi paragraph separator cosmic-text does not split on.
#[cfg(test)]
mod gpu17 {
    use super::*;
    use crate::{ShapedText, TextMeasurer};

    const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
    const ARABIC: &str = "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}";

    /// The audit's five inputs. Each panicked in `ShapeLine::build`.
    fn inputs() -> [String; 5] {
        [
            format!("a\u{2029}{HEBREW}"),
            format!("{HEBREW}\u{2029}a"),
            format!("x\u{0085}{ARABIC}"),
            format!("\u{001C}{HEBREW}"),
            format!("{HEBREW}\u{2029}123"),
        ]
    }

    fn layout_runs(
        system: &mut TextSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> usize {
        system
            .create_buffer(text, style, max_width)
            .buffer()
            .layout_runs()
            .count()
    }

    #[test]
    fn each_input_shapes_as_two_lines() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        for input in inputs() {
            for max_width in [None, Some(400.0)] {
                assert_eq!(
                    layout_runs(&mut system, &input, &style, max_width),
                    2,
                    "{input:?} at {max_width:?}"
                );
            }
            let buffer = system.create_buffer(&input, &style, None);
            assert_eq!(
                ShapedText::from_buffer(&buffer).glyph_runs.len(),
                2,
                "{input:?}: the render side's glyph runs"
            );
        }
    }

    #[test]
    fn each_input_shapes_as_one_line_in_a_single_line_style() {
        let mut system = TextSystem::new();
        for style in [
            TextStyle::default().max_lines(1),
            TextStyle::default().single_line(),
        ] {
            for input in inputs() {
                assert_eq!(
                    layout_runs(&mut system, &input, &style, Some(400.0)),
                    1,
                    "{input:?} with {style:?}"
                );
            }
        }
    }

    #[test]
    fn each_input_measures_through_the_measurer() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        for input in inputs() {
            for max_width in [None, Some(300.0)] {
                let metrics = measurer.measure_with_metrics(&input, &style, max_width);
                let (Some(first), Some(last)) = (metrics.first_baseline, metrics.last_baseline)
                else {
                    panic!("{input:?} at {max_width:?}: no baselines");
                };
                assert!(last > first, "{input:?} at {max_width:?}: two lines");
                assert!(metrics.size.width > 0.0, "{input:?} at {max_width:?}");
            }
        }
    }

    #[test]
    fn each_input_reports_a_caret_stop_per_grapheme() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default().max_lines(1);
        for input in inputs() {
            let graphemes = UnicodeSegmentation::graphemes(input.as_str(), true).count();
            let offsets = measurer.caret_offsets(&input, &style, None);
            assert_eq!(offsets.len(), graphemes + 1, "{input:?}");
            assert!(
                offsets.iter().all(|x| x.is_finite()),
                "{input:?}: {offsets:?}"
            );
        }
    }

    /// The buffer holds the guarded text, where each separator is one
    /// byte, so a caret stop after a 2- or 3-byte separator must be read
    /// at its guarded index, not at its index in the caller's text.
    #[test]
    fn caret_stops_after_a_separator_match_the_guarded_text() {
        let mut system = TextSystem::new();
        let style = TextStyle::default().max_lines(1);
        let expected = system
            .create_buffer("ab cd", &style, None)
            .caret_offsets("ab cd");
        for separator in ['\u{001C}', '\u{0085}', '\u{2029}'] {
            let text = format!("ab{separator}cd");
            let offsets = system
                .create_buffer(&text, &style, None)
                .caret_offsets(&text);
            assert_eq!(offsets, expected, "{separator:?}");
        }

        // Each separator's extra bytes add to the shift of every later
        // stop: 1 byte before `c`, 3 before `d`.
        let expected = system
            .create_buffer("a b c d", &style, None)
            .caret_offsets("a b c d");
        let text = "a\u{001C}b\u{0085}c\u{2029}d";
        let offsets = system.create_buffer(text, &style, None).caret_offsets(text);
        assert_eq!(offsets, expected);
    }

    /// Controls: inputs that never panicked keep a sensible line count.
    #[test]
    fn separators_that_never_panicked_keep_their_meaning() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        // U+2029 between two left-to-right paragraphs did not panic; it now
        // breaks the line, as a paragraph separator should.
        assert_eq!(layout_runs(&mut system, "a\u{2029}b", &style, None), 2);
        // U+2028 is bidi class WS, not B, and cosmic-text does not break on
        // it: one paragraph, one line, untouched by the guard.
        assert_eq!(
            layout_runs(&mut system, &format!("a\u{2028}{HEBREW}"), &style, None),
            1
        );
        // `\n` is split by cosmic-text itself.
        assert_eq!(
            layout_runs(&mut system, &format!("a\n{HEBREW}"), &style, None),
            2
        );
        let single = TextStyle::default().max_lines(1);
        assert_eq!(layout_runs(&mut system, "a\u{2029}b", &single, None), 1);
    }
}
