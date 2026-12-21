//! The shaping core: a [`TextBuffer`] is one cosmic-text shape of a
//! string in a style, with the ellipsis search, the paragraph-separator
//! guard and letter spacing applied. An engine builds one on a cache miss
//! (`TextEngine::shape_miss`) and keeps the [`ShapedText`](crate::ShapedText)
//! made from it; the numeric probe builds them to read a face's digits.

use cosmic_text::{
    Attrs, Buffer, CacheKeyFlags, Family, Feature, FeatureTag, FontFeatures,
    FontSystem as CosmicFontSystem, LineEnding, LineIter, Metrics, Shaping, Style, Weight,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::style::{FontStyle, FontWeight, NUMERIC_FEATURES, TextOverflow, TextShaping, TextStyle};
use kui_types::Size;

const ELLIPSIS: &str = "...";

/// The metrics an empty buffer is made with when a shape will set its own
/// ([`TextBuffer::new_in`] does): any nonzero line height. An empty buffer
/// allocates nothing.
pub(crate) const PLACEHOLDER_METRICS: Metrics = Metrics::new(1.0, 1.0);

/// Cached one-line measurements of [`ELLIPSIS`] (`"..."`) shaped in one style
/// and hinting mode: its measured width (`measure_single_line_width`, with
/// letter spacing and ceiling applied), its untracked glyph reach, and its
/// cluster count (`line_reach`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EllipsisMetrics {
    pub(crate) width: f32,
    pub(crate) reach: f32,
    pub(crate) clusters: u32,
}

/// Engine-owned reusable scratch buffers for ellipsis cuts so warm cuts
/// allocate neither boundary vectors nor candidate strings.
#[derive(Default)]
pub(crate) struct EllipsisScratch {
    boundaries: Vec<Boundary>,
    ends: Vec<usize>,
    cut: String,
}

impl EllipsisScratch {
    /// Clear lengths and drop backing allocations that grew past `max_text`
    /// (mirroring `TextEngine::keep_scratch`) so one unusually large cut
    /// cannot pin memory for the engine's lifetime.
    pub(crate) fn trim_to_bound(&mut self, max_text: usize) {
        let max_cut = max_text + ELLIPSIS.len();
        if self.boundaries.len() > max_text || self.boundaries.capacity() > max_text * 2 {
            self.boundaries = Vec::new();
        } else {
            self.boundaries.clear();
        }
        if self.ends.len() > max_text || self.ends.capacity() > max_text * 2 {
            self.ends = Vec::new();
        } else {
            self.ends.clear();
        }
        if self.cut.len() > max_cut || self.cut.capacity() > max_cut * 2 {
            self.cut = String::new();
        } else {
            self.cut.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn capacities(&self) -> (usize, usize, usize) {
        (
            self.boundaries.capacity(),
            self.ends.capacity(),
            self.cut.capacity(),
        )
    }
}

/// Borrowed scratch storage and per-style ellipsis metric cache handed into
/// [`TextBuffer::new_in_with_ellipsis`].
pub(crate) struct EllipsisContext<'a> {
    pub(crate) scratch: &'a mut EllipsisScratch,
    pub(crate) metrics: &'a mut Option<EllipsisMetrics>,
    /// The shape takes the digit pitch after it is made (the engine's
    /// shape miss, [`crate::numeric::snap_shape`]): a one-line figure that
    /// fits its width on the pitch is kept whole, though the shaper's own
    /// width does not fit, as its numeric table draws it.
    pub(crate) pitch: bool,
}

/// What the ellipsis search gives [`TextBuffer::new_in_with_ellipsis`] to
/// shape.
enum Ellipsized {
    /// The whole text; `shaped`, its measured size, when the search's first
    /// probe left its shape in the buffer, made at the width, style and
    /// flags [`TextBuffer::new_in_with_ellipsis`] shapes at.
    Whole { shaped: Option<Size> },
    /// A prefix ending in the ellipsis (left in `scratch.cut`), or empty when
    /// not even the ellipsis fits: never the text itself. `shaped`, its
    /// measured size, when the search left its shape in the buffer, made at
    /// the width and style [`TextBuffer::new_in_with_ellipsis`] shapes at.
    Cut { shaped: Option<Size> },
}

impl Ellipsized {
    /// A cut written into `scratch.cut` that the buffer does not yet hold the
    /// shape of.
    const fn cut() -> Self {
        Self::Cut { shaped: None }
    }
}

/// A shaped text buffer ready for rendering.
///
/// Contains the shaped glyphs and layout information for a piece of text.
pub(crate) struct TextBuffer {
    buffer: Buffer,
    size: Size,
    max_lines: u32,
    /// Letter spacing (tracking) the buffer was styled with, in pixels.
    ///
    /// cosmic-text has no per-cluster tracking, so spacing is applied
    /// POST-shape: `measure_buffer` folds it into the measured width and
    /// `ShapedText::on_face` shifts each painted cluster by
    /// `letter_spacing x visual_cluster_index` — counted from the line's
    /// visual left edge, direction-aware for RTL-base lines (audit F1).
    /// Stored here so the shape made from this buffer places its glyphs
    /// with the value it was measured with.
    letter_spacing: f32,
    /// Whether the ellipsis search rewrote the text: the shape is not the
    /// caller's string, so an engine's shape cache never shares it across
    /// widths.
    truncated: bool,
}

impl TextBuffer {
    /// Shape `text` in `style` at `max_width` device pixels, or unbounded
    /// when it is `None`, its glyphs hinted at every size. An engine hands
    /// a whole width
    /// ([`WidthKey::shaping_width`](crate::text_key::WidthKey::shaping_width));
    /// a non-finite one is taken as unbounded.
    pub fn new(
        font_system: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> Self {
        Self::with_flags(font_system, text, style, max_width, CacheKeyFlags::empty())
    }

    /// Create a new text buffer whose glyphs carry `flags` as cache-key
    /// flags: the engine's shapes pass F-305's hinting flag
    /// ([`crate::raster::hinting`]). cosmic-text adds synthesized italic
    /// to them where a face needs it.
    pub(crate) fn with_flags(
        font_system: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        flags: CacheKeyFlags,
    ) -> Self {
        Self::new_in(
            Buffer::new_empty(metrics_of(style)),
            font_system,
            text,
            style,
            max_width,
            flags,
        )
    }

    /// [`Self::with_flags`], shaped in `buffer`: one an earlier shape gave
    /// back ([`Self::into_buffer`]), whose lines' text, attribute and
    /// layout allocations this shape reuses. Nothing else of it carries
    /// over: every setting a shape reads is set again, and the text
    /// replaces all of its lines.
    pub(crate) fn new_in(
        buffer: Buffer,
        font_system: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        flags: CacheKeyFlags,
    ) -> Self {
        let mut scratch = EllipsisScratch::default();
        let mut metrics = None;
        let mut ctx = EllipsisContext {
            scratch: &mut scratch,
            metrics: &mut metrics,
            pitch: false,
        };
        Self::new_in_with_ellipsis(buffer, font_system, text, style, max_width, flags, &mut ctx)
    }

    /// [`Self::new_in`], reusing `ellipsis`'s scratch buffers and per-style
    /// cached ellipsis metrics on ellipsis cuts.
    pub(crate) fn new_in_with_ellipsis(
        mut buffer: Buffer,
        font_system: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        flags: CacheKeyFlags,
        ellipsis: &mut EllipsisContext<'_>,
    ) -> Self {
        #[cfg(test)]
        crate::note_shape();
        let ellipsized = match max_width.filter(|width| width.is_finite()) {
            Some(width)
                if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines == 1 =>
            {
                ellipsize_single_line(
                    &mut buffer,
                    font_system,
                    text,
                    style,
                    width,
                    flags,
                    ellipsis,
                )
            }
            Some(width)
                if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 1 =>
            {
                ellipsize_to_max_lines(
                    &mut buffer,
                    font_system,
                    text,
                    style,
                    width,
                    flags,
                    ellipsis,
                )
            }
            // With no width only line endings make lines: text with more
            // than `max_lines` of them keeps that many, the last ending in
            // the ellipsis, so the shape draws the lines it is measured at.
            None if style.shape.overflow == TextOverflow::Ellipsis && style.shape.max_lines > 1 => {
                if ellipsize_unbounded(text, style.shape.max_lines, &mut ellipsis.scratch.cut) {
                    Ellipsized::cut()
                } else {
                    Ellipsized::Whole { shaped: None }
                }
            }
            _ => Ellipsized::Whole { shaped: None },
        };

        // Single-line text should not wrap while it is being shaped: the
        // ellipsis cut is made above, and `Visible` keeps the whole line
        // (a container that clips its children cuts what is drawn past it).
        //
        // Unconstrained is `None`, never `Some(f32::MAX)`: cosmic-text
        // anchors RTL lines at the wrap width (`start_x = line_width`), so
        // a f32::MAX sentinel laid RTL text out at x ~ f32::MAX with a
        // ~f32::MAX measured width. `None` makes cosmic-text derive the
        // line width from the content.
        let width = if style.shape.max_lines == 1 {
            None
        } else {
            max_width.filter(|width| width.is_finite())
        };
        let (truncated, measured) = match ellipsized {
            // The search's first probe shaped the whole text at this same
            // width, style and flags, and measured it: it is the shape.
            Ellipsized::Whole { shaped: Some(size) } => (false, Some(size)),
            Ellipsized::Whole { shaped: None } => {
                shape_into(&mut buffer, font_system, text, style, width, flags);
                (false, None)
            }
            // The search's last shape was the cut, at this width, style and
            // flags, and it measured it.
            Ellipsized::Cut { shaped: Some(size) } => (true, Some(size)),
            Ellipsized::Cut { shaped: None } => {
                shape_into(
                    &mut buffer,
                    font_system,
                    &ellipsis.scratch.cut,
                    style,
                    width,
                    flags,
                );
                (true, None)
            }
        };

        // The size the search measured the shape it left at, as
        // `measure_buffer` measures it here: a miss scans its glyphs once.
        let size = measured.unwrap_or_else(|| {
            measure_buffer(&buffer, style.shape.max_lines, style.shape.letter_spacing)
        });
        // Debug builds measure again, so every test that cuts or fits a
        // label checks the size the search handed back.
        debug_assert!(
            measured.is_none_or(|size| {
                size == measure_buffer(&buffer, style.shape.max_lines, style.shape.letter_spacing)
            }),
            "the search's size is its shape's"
        );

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

    /// The cosmic-text buffer, for the next shape to reuse
    /// ([`Self::new_in`]).
    pub(crate) fn into_buffer(self) -> Buffer {
        self.buffer
    }

    /// Get the width of the shaped text.
    #[cfg(test)]
    pub fn width(&self) -> f32 {
        self.size.width
    }

    /// Get the height of the shaped text.
    #[cfg(test)]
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
    ///
    /// Tests only: callers read stops directly from the shape
    /// ([`crate::ShapedText::caret_stops`]), and its test holds the two equal.
    #[cfg(test)]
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
    #[cfg(test)]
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
}

/// Shape `text` in `buffer`, wrapped at `width` pixels, or unbounded when
/// `width` is `None`. The text replaces every line `buffer` held, and the
/// metrics and width are set again; kui sets no other buffer setting, so
/// the shape is the one a fresh buffer makes.
///
/// F4: unconstrained shaping MUST pass `None` — cosmic-text uses the wrap
/// width as the RTL line anchor (`start_x = line_width`), so a finite
/// sentinel like `f32::MAX` would place every RTL glyph at x ~ f32::MAX.
/// With `None`, cosmic-text sizes the line to its content and RTL glyphs
/// span [0, content_width].
///
/// GPU-17: bidi paragraph separators cosmic-text keeps inside a line are
/// mapped first (see `crate::separators`); this is the only `set_text` on
/// the production shaping path, so every shape kui makes is guarded.
///
/// Its glyphs carry `flags` as cache-key flags. They move no glyph, so an
/// ellipsis search's probes carry the flags of the shape they search for:
/// the first probe is kept as the shape when the whole text fits.
///
/// The text takes one `Attrs`, with no spans, so every glyph of the shape
/// asks the style's one weight: the engine's `note_faces` reads it once
/// per shape (F-712).
fn shape_into(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    width: Option<f32>,
    flags: CacheKeyFlags,
) {
    #[cfg(test)]
    crate::note_text_shaped();
    buffer.set_metrics(metrics_of(style));
    buffer.set_size(width, None);

    let attrs = text_style_to_attrs(style).cache_key_flags(flags);
    let shaping = match style.shape.shaping {
        TextShaping::Advanced | TextShaping::Numeric => Shaping::Advanced,
        TextShaping::Basic => Shaping::Basic,
    };
    // GPU-17: cosmic-text panics on a line holding bidi paragraphs of
    // different directions, and it splits lines at `\r` and `\n` only.
    let text = crate::separators::guard_paragraph_separators(text, style.shape.max_lines == 1);
    buffer.set_text(&text, &attrs, shaping, None);
    buffer.shape_until_scroll(font_system, false);
}

/// The cosmic-text metrics of `style`: its size and line height.
fn metrics_of(style: &TextStyle) -> Metrics {
    Metrics::new(style.font_size, style.font_size * style.shape.line_height)
}

/// Shape [`ELLIPSIS`] on one line in `style` with `flags` and read its
/// measured width, untracked glyph reach, and cluster count.
fn measure_ellipsis(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    style: &TextStyle,
    flags: CacheKeyFlags,
) -> EllipsisMetrics {
    let width = measure_single_line_width(buffer, font_system, ELLIPSIS, style, flags);
    let (reach, clusters) = line_reach(buffer);
    EllipsisMetrics {
        width,
        reach,
        clusters,
    }
}

/// Fit `text` on one line of `max_width` pixels: whole, with the probe's
/// shape, when it fits; otherwise the longest grapheme prefix that fits
/// with the ellipsis after it, or nothing when not even the ellipsis fits.
///
/// The prefix is read from the whole text's shape: how far each prefix's
/// glyphs reach, plus the ellipsis, estimates each candidate's width. Two
/// shapes then confirm the estimate with the test a binary search over the
/// prefixes makes (the prefix chosen fits, one grapheme more does not), so
/// the cut is the search's whenever no longer prefix fits once a shorter
/// one does not. The search itself runs when the confirmation fails
/// (kerning, a ligature or a shaping change at the cut) and when the text
/// is not one left-to-right line.
fn ellipsize_single_line(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    max_width: f32,
    flags: CacheKeyFlags,
    ctx: &mut EllipsisContext<'_>,
) -> Ellipsized {
    if text.is_empty() {
        return Ellipsized::Whole { shaped: None };
    }
    if max_width <= 0.0 {
        ctx.scratch.cut.clear();
        return Ellipsized::cut();
    }

    // Shaped as `TextBuffer::new_in` shapes a single line: unbounded.
    let whole = measure_single_line(buffer, font_system, text, style, flags);
    if whole.width <= max_width || (ctx.pitch && fits_on_pitch(buffer, text, max_width)) {
        return Ellipsized::Whole {
            shaped: Some(whole),
        };
    }
    if let Some(metrics) = *ctx.metrics
        && metrics.width > max_width
    {
        ctx.scratch.cut.clear();
        return Ellipsized::cut();
    }
    // Read while the buffer still holds the whole text's shape.
    let has_boundaries = grapheme_boundaries(buffer, text, &mut ctx.scratch.boundaries);

    let ellipsis = *ctx
        .metrics
        .get_or_insert_with(|| measure_ellipsis(buffer, font_system, style, flags));
    if ellipsis.width > max_width {
        ctx.scratch.cut.clear();
        return Ellipsized::cut();
    }
    if has_boundaries
        && let Some(cut) = confirmed_cut(
            buffer,
            font_system,
            text,
            ctx.scratch,
            ellipsis,
            style,
            max_width,
            flags,
        )
    {
        return cut;
    }
    #[cfg(test)]
    crate::note_cut_search();
    searched_cut(
        buffer,
        font_system,
        text,
        ctx.scratch,
        style,
        max_width,
        flags,
    )
}

/// The end of a grapheme prefix of a text, and from the whole text's
/// one-line shape, the reach of the prefix's glyphs (the right edge of
/// the last) and the clusters they make.
#[derive(Clone, Copy, Debug)]
struct Boundary {
    end: usize,
    reach: f32,
    clusters: u32,
}

/// Fill `boundaries` with each grapheme boundary of `text` after its first
/// grapheme, in order, with reaches read from `buffer`, which holds `text`'s
/// one-line shape; returns `false`, before allocating, when the reaches do
/// not hold: the shape is not one left-to-right line of `text` as given (a
/// second line, or a paragraph separator the guard rewrote).
fn grapheme_boundaries(buffer: &Buffer, text: &str, boundaries: &mut Vec<Boundary>) -> bool {
    let mut runs = buffer.layout_runs();
    let (Some(run), None) = (runs.next(), runs.next()) else {
        return false;
    };
    if run.rtl
        || run.glyphs.iter().any(|glyph| glyph.level.is_rtl())
        || text
            .chars()
            .any(crate::separators::is_unsplit_paragraph_separator)
    {
        return false;
    }
    boundaries.clear();
    // At most one grapheme a byte, so at most one growth on cold scratch.
    boundaries.reserve(text.len());
    // Left to right, glyphs come in source order: a glyph that ends past a
    // boundary (a ligature over it) holds back every glyph after it too.
    let mut glyphs = run.glyphs.iter().peekable();
    let mut reach = 0.0_f32;
    let mut clusters = 0_u32;
    let mut cluster_start = None;
    for (start, grapheme) in text.grapheme_indices(true) {
        let end = start + grapheme.len();
        while let Some(glyph) = glyphs.next_if(|glyph| glyph.end <= end) {
            reach = reach.max(glyph.x + glyph.w);
            if cluster_start != Some(glyph.start) {
                cluster_start = Some(glyph.start);
                clusters += 1;
            }
        }
        boundaries.push(Boundary {
            end,
            reach,
            clusters,
        });
    }
    true
}

/// The reach and cluster count of the one-line shape `buffer` holds.
fn line_reach(buffer: &Buffer) -> (f32, u32) {
    buffer.layout_runs().next().map_or((0.0, 0), |run| {
        let reach = run
            .glyphs
            .iter()
            .map(|glyph| glyph.x + glyph.w)
            .fold(0.0_f32, f32::max);
        let clusters = crate::buffer_cache::cluster_count(run.glyphs);
        (reach, u32::try_from(clusters).unwrap_or(u32::MAX))
    })
}

/// The cut the boundaries' reaches pick, confirmed by shaping it and the
/// cut one grapheme longer: `None` unless the first fits and the second
/// does not. The buffer ends holding the cut, shaped with `flags`, and
/// `scratch.cut` holds its text. `ellipsis` is the ellipsis shape's cached
/// measurements; its measured width fits.
#[expect(
    clippy::too_many_arguments,
    reason = "the search's borrowed parts and the shape's flags"
)]
fn confirmed_cut(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    scratch: &mut EllipsisScratch,
    ellipsis: EllipsisMetrics,
    style: &TextStyle,
    max_width: f32,
    flags: CacheKeyFlags,
) -> Option<Ellipsized> {
    let boundaries = scratch.boundaries.as_slice();
    let spacing = style.shape.letter_spacing;
    // As `measure_buffer` measures the candidate: its glyphs' reach, plus
    // the tracking between its clusters, rounded up.
    let estimate = |boundary: &Boundary| {
        let clusters = boundary.clusters + ellipsis.clusters;
        (boundary.reach + ellipsis.reach + spacing * clusters.saturating_sub(1) as f32).ceil()
    };
    // Graphemes kept: past the last boundary whose estimate fits, or none.
    let kept = boundaries
        .iter()
        .rposition(|boundary| estimate(boundary) <= max_width)
        .map_or(0, |index| index + 1);
    // The bytes the first `graphemes` graphemes take.
    let end = |graphemes: usize| {
        graphemes
            .checked_sub(1)
            .map_or(0, |last| boundaries[last].end)
    };
    // Reuse `scratch.cut` for both candidates: the cut is a prefix of the
    // longer, which is the cut itself when every grapheme is kept.
    let longer = (kept + 1).min(boundaries.len());
    let cut = &mut scratch.cut;
    cut.clear();
    cut.reserve(end(longer) + ELLIPSIS.len());
    cut.push_str(&text[..end(longer)]);
    cut.push_str(ELLIPSIS);
    if longer > kept {
        if measure_single_line_width(buffer, font_system, cut, style, flags) <= max_width {
            return None;
        }
        cut.truncate(end(kept));
        cut.push_str(ELLIPSIS);
    }
    let size = measure_single_line(buffer, font_system, cut, style, flags);
    if size.width > max_width {
        return None;
    }
    Some(Ellipsized::Cut { shaped: Some(size) })
}

/// The longest grapheme prefix of `text` that fits on one line of
/// `max_width` with the ellipsis after it: a binary search that shapes
/// each candidate it tries, with `flags`, writing candidates into
/// `scratch.cut`. The ellipsis alone fits. When the last candidate tried
/// is the cut (it fit), its shape is left in the buffer and handed back
/// with its size.
fn searched_cut(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    scratch: &mut EllipsisScratch,
    style: &TextStyle,
    max_width: f32,
    flags: CacheKeyFlags,
) -> Ellipsized {
    // Each grapheme's end; at most one a byte, so at most one growth on cold
    // scratch.
    scratch.ends.clear();
    scratch.ends.reserve(text.len());
    scratch.ends.extend(
        text.grapheme_indices(true)
            .map(|(start, grapheme)| start + grapheme.len()),
    );
    scratch.cut.clear();
    scratch.cut.reserve(text.len() + ELLIPSIS.len());
    let ends = scratch.ends.as_slice();
    let cut = &mut scratch.cut;
    let prefix = |graphemes: usize| match graphemes {
        0 => "",
        _ => &text[..ends[graphemes - 1]],
    };
    let mut low = 0;
    let mut high = ends.len();
    // The last candidate's size while it is the buffer's shape and the
    // cut: a candidate that fits becomes `low`, one that does not is left
    // in the buffer instead.
    let mut held = None;
    while low < high {
        let mid = (low + high).div_ceil(2);
        cut.clear();
        cut.push_str(prefix(mid));
        cut.push_str(ELLIPSIS);
        let size = measure_single_line(buffer, font_system, cut, style, flags);
        if size.width <= max_width {
            low = mid;
            held = Some(size);
        } else {
            high = mid - 1;
            held = None;
        }
    }
    if held.is_none() {
        cut.clear();
        cut.push_str(prefix(low));
        cut.push_str(ELLIPSIS);
    }
    Ellipsized::Cut { shaped: held }
}

/// The width of `text` shaped on one line in `buffer`, which keeps the
/// shape.
fn measure_single_line_width(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    flags: CacheKeyFlags,
) -> f32 {
    measure_single_line(buffer, font_system, text, style, flags).width
}

/// The size of `text` shaped on one line in `buffer`, which keeps the
/// shape: what [`TextBuffer::new_in_with_ellipsis`] measures a one-line
/// shape at.
fn measure_single_line(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    flags: CacheKeyFlags,
) -> Size {
    shape_into(buffer, font_system, text, style, None, flags);
    measure_buffer(buffer, 1, style.shape.letter_spacing)
}

/// Whether `buffer`, holding `text`'s one-line shape, fits `max_width` on
/// the digit pitch ([`crate::numeric::pitched_span`]): one left-to-right
/// line whose right edge on the pitch rounds up to at most `max_width`.
fn fits_on_pitch(buffer: &Buffer, text: &str, max_width: f32) -> bool {
    let mut runs = buffer.layout_runs();
    let (Some(run), None) = (runs.next(), runs.next()) else {
        return false;
    };
    !run.rtl
        && crate::numeric::pitched_span(text, run.glyphs.iter())
            .is_some_and(|(_, right)| right.ceil() <= max_width)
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
/// line budget needs checking. Returns the text whole, with the probe's
/// shape, when it already fits, the cut with its shape when the search's
/// last candidate is the cut, and an empty cut when not even the ellipsis
/// fits on one line.
fn ellipsize_to_max_lines(
    buffer: &mut Buffer,
    font_system: &mut CosmicFontSystem,
    text: &str,
    style: &TextStyle,
    max_width: f32,
    flags: CacheKeyFlags,
    ctx: &mut EllipsisContext<'_>,
) -> Ellipsized {
    if text.is_empty() {
        return Ellipsized::Whole { shaped: None };
    }
    if max_width <= 0.0 {
        ctx.scratch.cut.clear();
        return Ellipsized::cut();
    }

    let line_budget = style.shape.max_lines;
    let fits = |buffer: &mut Buffer, font_system: &mut CosmicFontSystem, candidate: &str| {
        shape_into(
            buffer,
            font_system,
            candidate,
            style,
            Some(max_width),
            flags,
        );
        visual_line_count(buffer) <= line_budget
    };

    // Shaped as `TextBuffer::new_in` shapes wrapping text: at the width,
    // and measured as it measures it.
    if fits(buffer, font_system, text) {
        return Ellipsized::Whole {
            shaped: Some(measure_buffer(
                buffer,
                line_budget,
                style.shape.letter_spacing,
            )),
        };
    }

    let ellipsis = *ctx
        .metrics
        .get_or_insert_with(|| measure_ellipsis(buffer, font_system, style, flags));
    if ellipsis.width > max_width {
        ctx.scratch.cut.clear();
        return Ellipsized::cut();
    }

    ctx.scratch.ends.clear();
    ctx.scratch.ends.reserve(text.len());
    ctx.scratch.ends.extend(
        text.grapheme_indices(true)
            .map(|(start, grapheme)| start + grapheme.len()),
    );
    ctx.scratch.cut.clear();
    ctx.scratch.cut.reserve(text.len() + ELLIPSIS.len());
    let ends = ctx.scratch.ends.as_slice();
    let cut = &mut ctx.scratch.cut;
    let prefix = |graphemes: usize| match graphemes {
        0 => "",
        _ => &text[..ends[graphemes - 1]],
    };
    let mut low = 0;
    let mut high = ends.len();
    // Whether the last candidate is the buffer's shape and the cut, as in
    // the single-line search.
    let mut held = false;

    while low < high {
        let mid = (low + high).div_ceil(2);
        cut.clear();
        cut.push_str(prefix(mid));
        cut.push_str(ELLIPSIS);
        held = fits(buffer, font_system, cut);
        if held {
            low = mid;
        } else {
            high = mid - 1;
        }
    }

    if held {
        // Measured as `TextBuffer::new_in` measures wrapping text.
        return Ellipsized::Cut {
            shaped: Some(measure_buffer(
                buffer,
                line_budget,
                style.shape.letter_spacing,
            )),
        };
    }
    cut.clear();
    cut.push_str(prefix(low));
    cut.push_str(ELLIPSIS);
    Ellipsized::cut()
}

/// Write into `out` `text` with no width and more lines than `max_lines`
/// (split as cosmic-text splits them, after the separator guard [`shape_into`]
/// applies): its first `max_lines` lines, the last ending in the ellipsis;
/// returns `false` when it has no more lines than that. With no width only
/// line endings make lines, and each is a grapheme boundary, so this is the
/// prefix [`ellipsize_to_max_lines`]'s search would find, with no shape.
fn ellipsize_unbounded(text: &str, max_lines: u32, out: &mut String) -> bool {
    let guarded = crate::separators::guard_paragraph_separators(text, false);
    let Some(last) = (max_lines as usize).checked_sub(1) else {
        return false;
    };
    let Some((line, ending)) = LineIter::new(&guarded).nth(last) else {
        return false;
    };
    // A line that ends in a line ending has another after it: more text,
    // or the empty last line `Buffer::set_text` adds.
    if ending == LineEnding::None {
        return false;
    }
    out.clear();
    out.reserve(line.end + ELLIPSIS.len());
    out.push_str(&guarded[..line.end]);
    out.push_str(ELLIPSIS);
    true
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
/// exactly the per-cluster shifts `ShapedText::on_face` applies at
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

#[cfg(test)]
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
#[cfg(test)]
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

/// The fields caret-stop resolution reads from a glyph, whether cosmic-text's
/// [`cosmic_text::LayoutGlyph`] or a compact [`crate::buffer_cache::PositionedGlyph`].
#[derive(Clone, Copy)]
pub(crate) struct GlyphSpan {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) x: f32,
    pub(crate) w: f32,
    pub(crate) rtl: bool,
}

#[cfg(test)]
impl GlyphSpan {
    #[inline]
    pub(crate) fn of_cosmic(glyph: &cosmic_text::LayoutGlyph) -> Self {
        Self {
            start: glyph.start,
            end: glyph.end,
            x: glyph.x,
            w: glyph.w,
            rtl: glyph.level.is_rtl(),
        }
    }
}

#[cfg(test)]
fn caret_x_for_byte_index(buffer: &Buffer, byte_index: usize) -> f32 {
    let Some(run) = buffer.layout_runs().next() else {
        return 0.0;
    };
    caret_x_in_line(
        run.glyphs.iter().map(GlyphSpan::of_cosmic),
        run.text,
        byte_index,
    )
}

/// Push one caret stop (and optional UTF-8 byte offset in `text`) per extended
/// grapheme boundary of `text`, start and end included.
///
/// When `glyphs` are monotone in source byte order (all left-to-right lines),
/// resolves every boundary in a single forward cursor pass
/// (`O(text.len() + glyphs.len())`); falls back to [`caret_x_in_line`] only on
/// non-monotone bidi/RTL lines.
pub(crate) fn push_caret_stops_slice(
    glyphs: &[crate::buffer_cache::PositionedGlyph],
    guarded: &str,
    text: &str,
    out: &mut Vec<f32>,
    mut bytes: Option<&mut Vec<u32>>,
) {
    use crate::buffer_cache::RTL_BIT;
    use crate::separators::guarded_byte_index;

    let mut monotone = true;
    let mut or_end_rtl = 0u32;
    let mut prev_start = 0u32;
    let mut prev_end = 0u32;
    for g in glyphs {
        let s = g.start_u32();
        let er = g.end_and_rtl_u32();
        or_end_rtl |= er;
        let e = er & !RTL_BIT;
        if s < prev_start || e < prev_end {
            monotone = false;
            break;
        }
        prev_start = s;
        prev_end = e;
    }

    let fallback_end = glyphs
        .last()
        .map_or(0.0, |g| if g.is_rtl() { g.x() } else { g.x() + g.w() });

    if monotone && (or_end_rtl & RTL_BIT) == 0 {
        // Monotone all-LTR line (common path): every glyph's RTL bit is 0, so
        // `end_and_rtl_u32()` equals `end` with no masking and no RTL branch.
        let mut raw_byte = 0usize;
        let mut guarded_byte = 0usize;
        let mut cursor = 0usize;
        let len = glyphs.len();

        let mut emit_ltr = |raw: usize, g_byte: usize| {
            while cursor < len && (glyphs[cursor].end_and_rtl_u32() as usize) < g_byte {
                cursor += 1;
            }
            let x = if cursor < len {
                let g = &glyphs[cursor];
                let start = g.start();
                if g_byte == start {
                    g.x()
                } else {
                    let end = g.end_and_rtl_u32() as usize;
                    if g_byte == end {
                        g.x() + g.w()
                    } else if g_byte > start && g_byte < end {
                        let offset = guarded
                            .get(start..end)
                            .and_then(|cluster| {
                                let before = cluster.get(..g_byte - start)?.chars().count();
                                let total = cluster.chars().count().max(1);
                                Some(g.w() * (before as f32) / (total as f32))
                            })
                            .unwrap_or(0.0);
                        g.x() + offset
                    } else {
                        fallback_end
                    }
                }
            } else {
                fallback_end
            };
            out.push(x);
            if let Some(b) = bytes.as_deref_mut() {
                b.push(u32::try_from(raw).unwrap_or(u32::MAX));
            }
        };

        for grapheme in UnicodeSegmentation::graphemes(text, true) {
            emit_ltr(raw_byte, guarded_byte);
            raw_byte += grapheme.len();
            guarded_byte += guarded_byte_index(grapheme, grapheme.len());
        }
        emit_ltr(raw_byte, guarded_byte);
        return;
    }

    let mut raw_byte = 0usize;
    let mut guarded_byte = 0usize;
    let mut cursor = 0usize;

    let mut emit = |raw: usize, g_byte: usize| {
        let x = if monotone {
            while cursor < glyphs.len() && glyphs[cursor].end() < g_byte {
                cursor += 1;
            }
            glyphs
                .get(cursor)
                .and_then(|g| glyph_caret_x(g.span(), guarded, g_byte))
                .unwrap_or(fallback_end)
        } else {
            caret_x_in_line(
                glyphs
                    .iter()
                    .map(crate::buffer_cache::PositionedGlyph::span),
                guarded,
                g_byte,
            )
        };
        out.push(x);
        if let Some(b) = bytes.as_deref_mut() {
            b.push(u32::try_from(raw).unwrap_or(u32::MAX));
        }
    };

    for grapheme in UnicodeSegmentation::graphemes(text, true) {
        emit(raw_byte, guarded_byte);
        raw_byte += grapheme.len();
        guarded_byte += guarded_byte_index(grapheme, grapheme.len());
    }
    emit(raw_byte, guarded_byte);
}

#[inline]
fn glyph_caret_x(glyph: GlyphSpan, line_text: &str, byte_index: usize) -> Option<f32> {
    if byte_index == glyph.start {
        return Some(if glyph.rtl {
            glyph.x + glyph.w
        } else {
            glyph.x
        });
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

        return Some(if glyph.rtl {
            glyph.x + glyph.w - offset
        } else {
            glyph.x + offset
        });
    }

    if byte_index == glyph.end {
        return Some(if glyph.rtl {
            glyph.x
        } else {
            glyph.x + glyph.w
        });
    }

    None
}

/// The caret x at `byte_index` of `line_text` (the guarded text of the
/// line `glyphs` lay out). A stop inside a cluster, such as a ligature,
/// splits the cluster's advance by characters.
pub(crate) fn caret_x_in_line(
    glyphs: impl Iterator<Item = GlyphSpan> + Clone,
    line_text: &str,
    byte_index: usize,
) -> f32 {
    for glyph in glyphs.clone() {
        if let Some(x) = glyph_caret_x(glyph, line_text, byte_index) {
            return x;
        }
    }

    glyphs.last().map_or(0.0, |glyph| {
        if glyph.rtl {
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
/// than an `Advanced` one. An ellipsized miss pays that per shape. One
/// that fits shapes once. A single left-to-right line that is cut shapes
/// four times on a cold style (the full text, the ellipsis, and the two
/// candidates that confirm the cut its reaches pick), and three times once
/// the engine has cached that style's ellipsis metrics (two when the whole
/// text with the ellipsis fits), reusing the engine's ellipsis scratch
/// buffers. Any other cut, and one whose confirmation fails, runs a binary
/// search over the graphemes, a shape per probe (about log2 of their
/// count), and then shapes the cut.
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
    use std::sync::Arc;

    use super::*;
    use crate::ShapedText;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled, tuffy};

    /// Every layout run cosmic-text gives for the buffer, whole: each
    /// glyph's every field and each line's place, size and direction.
    fn laid_out(buffer: &TextBuffer) -> Vec<String> {
        buffer
            .buffer()
            .layout_runs()
            .map(|run| format!("{run:?}"))
            .collect()
    }

    #[test]
    fn test_text_buffer_creation() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "Hello, World!", &style, None);

        // Buffer should have non-zero size
        assert!(buffer.width() > 0.0);
        assert!(buffer.height() > 0.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_follow_shaped_width() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "abc", &style, None);
        let offsets = buffer.caret_offsets("abc");

        assert_eq!(offsets.len(), 4);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!((offsets[3] - buffer.width()).abs() < 1.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_follow_grapheme_boundaries() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "e\u{301}b", &style, None);
        let offsets = buffer.caret_offsets("e\u{301}b");

        assert_eq!(offsets.len(), 3);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!((offsets[2] - buffer.width()).abs() < 1.0);
    }

    #[test]
    fn test_text_buffer_caret_offsets_empty_text() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "", &style, None);

        assert_eq!(buffer.caret_offsets(""), vec![0.0]);
    }

    #[test]
    fn test_text_buffer_empty() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "", &style, None);

        // Empty buffer should still have height (one line)
        assert!(buffer.height() > 0.0);
    }

    #[test]
    fn test_text_buffer_multiline() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let single_line = TextBuffer::new(&mut fonts, "Hello", &style, None);
        let multi_line = TextBuffer::new(&mut fonts, "Hello\nWorld", &style, None);

        // Multi-line should be taller
        assert!(multi_line.height() > single_line.height());
    }

    #[test]
    fn test_text_buffer_with_custom_font_family() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().font_family("AFontThatProbablyDoesNotExist");

        // Should shape successfully (cosmic-text will fall back if unavailable).
        let buffer = TextBuffer::new(&mut fonts, "Hello", &style, None);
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
    fn test_text_wrapping() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();

        // Create buffer without width constraint
        let no_wrap = TextBuffer::new(&mut fonts, "Hello World This Is A Long Text", &style, None);

        // Create buffer with width constraint (should wrap)
        let wrapped = TextBuffer::new(
            &mut fonts,
            "Hello World This Is A Long Text",
            &style,
            Some(50.0),
        );

        // Wrapped text should be narrower but taller
        assert!(wrapped.width() <= 50.0 + 10.0); // Allow some tolerance
        assert!(wrapped.height() >= no_wrap.height());
    }

    #[test]
    fn single_line_text_does_not_wrap_when_width_constrained() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default()
            .max_lines(1)
            .overflow(TextOverflow::Visible);

        let unconstrained =
            TextBuffer::new(&mut fonts, "Hello World This Is A Long Text", &style, None);
        let constrained = TextBuffer::new(
            &mut fonts,
            "Hello World This Is A Long Text",
            &style,
            Some(50.0),
        );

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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        // Hebrew "shalom" — pure RTL, four letter clusters.
        let buffer = TextBuffer::new(&mut fonts, "\u{5e9}\u{5dc}\u{5d5}\u{5dd}", &style, None);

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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().single_line();
        let text = "Retry Secure Storage";

        let natural = TextBuffer::new(&mut fonts, text, &style, None);
        let constrained = TextBuffer::new(&mut fonts, text, &style, Some(72.0));

        assert!(natural.width() > constrained.width());
        assert!(constrained.width() <= 72.0);
        assert_eq!(constrained.height(), natural.height());
        assert_eq!(constrained.max_lines(), 1);
    }

    /// A label that fits shapes once: the search's first probe is its
    /// shape, the one a style without the ellipsis makes. A cut keeps its
    /// last probe: a left-to-right line shapes the whole text, the ellipsis
    /// and the two candidates that confirm its cut, the second the cut. A
    /// right-to-left line searches, then shapes the cut.
    #[test]
    fn a_fitting_ellipsis_label_keeps_its_probe() {
        use crate::TextCounters;
        let mut fonts = tuffy().font_system();
        let text = "TEMP 187.42 +1.3%";
        let wrapping = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        // 117 px wide in one line: two lines at 80. Spaced, its size counts
        // the spacing.
        for (style, width, lines) in [
            (TextStyle::default().single_line(), 400.0, 1),
            (wrapping, 80.0, 2),
            (wrapping.max_lines(3).letter_spacing(1.5), 80.0, 2),
        ] {
            let before = TextCounters::this_thread();
            let buffer = TextBuffer::new(&mut fonts, text, &style, Some(width));
            let work = TextCounters::this_thread().since(before);
            assert!(!buffer.truncated(), "{style:?}: it fits");
            assert_eq!(
                buffer.buffer().layout_runs().count(),
                lines,
                "anchor: {style:?} lays out in {lines} lines"
            );
            assert_eq!(work.texts_shaped, 1, "{style:?}: shaped once");
            let plain = TextStyle {
                shape: crate::ShapeAttrs {
                    overflow: TextOverflow::Visible,
                    ..style.shape
                },
                ..style
            };
            let fresh = TextBuffer::new(&mut fonts, text, &plain, Some(width));
            assert_eq!(buffer.size(), fresh.size(), "{style:?}: size");
            assert!(!laid_out(&buffer).is_empty(), "anchor: glyphs");
            assert_eq!(
                laid_out(&buffer),
                laid_out(&fresh),
                "{style:?}: the shape a style without the ellipsis makes"
            );
        }
        let style = TextStyle::default().single_line();
        let visible = style.overflow(TextOverflow::Visible);
        let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5e9}\u{5dc}\u{5d5}\u{5dd}";
        for (text, read) in [(text, true), (hebrew, false)] {
            let before = TextCounters::this_thread();
            let cut = TextBuffer::new(&mut fonts, text, &style, Some(60.0));
            let work = TextCounters::this_thread().since(before);
            assert!(cut.truncated(), "anchor: {text:?} is cut");
            if read {
                assert_eq!(
                    (work.texts_shaped, work.cut_searches),
                    (4, 0),
                    "{text:?}: read from the shape, the confirmation kept"
                );
            } else {
                assert_eq!(work.cut_searches, 1, "{text:?}: searched");
                assert!(work.texts_shaped > 4, "{text:?}: the search probes");
            }
            let shown = cut.buffer().lines[0].text().to_string();
            let fresh = TextBuffer::new(&mut fonts, &shown, &visible, None);
            assert_eq!(cut.size(), fresh.size(), "{text:?}: the cut's size");
            assert!(!laid_out(&cut).is_empty(), "anchor: glyphs");
            assert_eq!(
                laid_out(&cut),
                laid_out(&fresh),
                "{text:?}: the cut's shape"
            );
        }
    }

    /// The cut the binary search over the prefixes finds, as the single-line
    /// search made it before reaches picked the cut (756d4179), with none
    /// of the cut's own helpers, only the width it measures: `None` when
    /// the text is kept whole.
    fn searched(
        fonts: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: f32,
    ) -> Option<String> {
        let mut buffer = Buffer::new_empty(PLACEHOLDER_METRICS);
        if text.is_empty() {
            return None;
        }
        if max_width <= 0.0 {
            return Some(String::new());
        }
        let flags = CacheKeyFlags::empty();
        if measure_single_line_width(&mut buffer, fonts, text, style, flags) <= max_width {
            return None;
        }
        if measure_single_line_width(&mut buffer, fonts, ELLIPSIS, style, flags) > max_width {
            return Some(String::new());
        }
        let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
        let (mut low, mut high) = (0, graphemes.len());
        while low < high {
            let mid = (low + high).div_ceil(2);
            let candidate = format!("{}{ELLIPSIS}", graphemes[..mid].concat());
            if measure_single_line_width(&mut buffer, fonts, &candidate, style, flags) <= max_width
            {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        Some(format!("{}{ELLIPSIS}", graphemes[..low].concat()))
    }

    /// The single-line shape `buffer` holds, as the label `style` cut.
    fn held(buffer: Buffer, style: &TextStyle) -> TextBuffer {
        TextBuffer {
            size: measure_buffer(&buffer, 1, style.shape.letter_spacing),
            buffer,
            max_lines: 1,
            letter_spacing: style.shape.letter_spacing,
            truncated: true,
        }
    }

    /// The texts of the cut corpus: whether the search finds the text's
    /// cuts, and the text.
    const CUT_CORPUS: [(bool, &str); 17] = [
        (false, "TEMP 187.42 +1.3%"),
        (false, "LOAD  411.20"),
        (false, "Avoid To Wave, AV AT LT Ty"),
        (false, "office affluent fjord"),
        (false, "na\u{ef}ve caf\u{e9}"),
        (false, "e\u{301}te\u{301} cre\u{300}me"),
        (false, "WWWWWWWWWWWW"),
        (false, "iiiiiiiiiiiiiiiiiiii"),
        (false, "1,234,567.89"),
        (false, "x\u{2014}y\u{2026}z (min/max)"),
        (false, "tab\there"),
        (false, "trailing spaces   "),
        (false, "a"),
        (
            true,
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd}",
        ),
        (true, "mixed \u{5e9}\u{5dc}\u{5d5}\u{5dd} text"),
        (true, "para\u{2029}graph"),
        (true, "first line is long\nsecond line"),
    ];

    /// Over a corpus of faces, sizes, spacings, texts and widths, the cut
    /// read from the whole text's shape is the binary search's, and a cut
    /// label's shape is its cut's, its flags too. Left-to-right cuts almost
    /// never need the search: the reaches pick them and two shapes confirm
    /// them. Right-to-left text, text with a paragraph separator and text
    /// of two lines always do.
    #[test]
    fn a_cut_read_from_the_shape_is_the_searched_cut() {
        use crate::{FontFamily, TextCounters};
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build();
        let mut fonts = library.font_system();
        let plex = TextStyle::default().font_family(FontFamily::intern("IBM Plex Sans"));
        let mut styles = Vec::new();
        for face in [TextStyle::default(), plex, plex.italic()] {
            for size in [9.0, 13.0, 22.0] {
                for spacing in [0.0, 0.6, -0.3] {
                    styles.push(face.font_size(size).letter_spacing(spacing).single_line());
                }
            }
            styles.push(face.font_size(13.0).numeric().single_line());
        }
        let mut mismatches = Vec::new();
        // Cuts and searches, for texts read from the shape and for the rest.
        let mut cuts = [0_u64; 2];
        let mut searches = [0_u64; 2];
        // Whole texts and cuts handed back with their measured size.
        let mut measured = [0_u64; 2];
        let mut scratch = EllipsisScratch::default();
        for style in &styles {
            let visible = style.overflow(TextOverflow::Visible);
            let mut cached = [None; 2];
            for (searching, text) in CUT_CORPUS {
                let whole = TextBuffer::new(&mut fonts, text, &visible, None).width();
                // Thirteen widths from 1 px to just past the whole text.
                for step in 0..=12_u8 {
                    let width = 1.0 + (whole * f32::from(step) / 12.0).floor();
                    // Every other width unhinted: a held cut carries its flags.
                    let flag_slot = usize::from(step % 2 != 0);
                    let flags = if flag_slot == 0 {
                        CacheKeyFlags::empty()
                    } else {
                        CacheKeyFlags::DISABLE_HINTING
                    };
                    let expected = searched(&mut fonts, text, style, width);
                    let before = TextCounters::this_thread();
                    let mut buffer = Buffer::new_empty(PLACEHOLDER_METRICS);
                    let mut ctx = EllipsisContext {
                        scratch: &mut scratch,
                        metrics: &mut cached[flag_slot],
                        pitch: false,
                    };
                    // The buffer holds `shown`'s shape, and `size` is its
                    // measure.
                    let holds = |fonts: &mut CosmicFontSystem,
                                 buffer: Buffer,
                                 shown: &str,
                                 size: Size,
                                 what: &str| {
                        let fresh = TextBuffer::with_flags(fonts, shown, &visible, None, flags);
                        let at = format!("{text:?} at {width} in {style:?}: the {what}");
                        assert_eq!(size, fresh.size(), "{at}'s size");
                        assert_eq!(
                            laid_out(&held(buffer, style)),
                            laid_out(&fresh),
                            "{at}'s shape"
                        );
                    };
                    let got = match ellipsize_single_line(
                        &mut buffer,
                        &mut fonts,
                        text,
                        style,
                        width,
                        flags,
                        &mut ctx,
                    ) {
                        Ellipsized::Whole { shaped } => {
                            if let Some(size) = shaped {
                                holds(&mut fonts, buffer, text, size, "probe");
                                measured[0] += 1;
                            }
                            None
                        }
                        Ellipsized::Cut { shaped } => {
                            let cut = ctx.scratch.cut.clone();
                            if let Some(size) = shaped {
                                holds(&mut fonts, buffer, &cut, size, "held cut");
                                measured[1] += 1;
                            }
                            Some(cut)
                        }
                    };
                    let group = usize::from(searching);
                    searches[group] += TextCounters::this_thread().since(before).cut_searches;
                    if got.as_deref().is_some_and(|cut| !cut.is_empty()) {
                        cuts[group] += 1;
                    }
                    if got != expected {
                        mismatches.push(format!(
                            "{text:?} at {width} in {style:?}: {got:?}, the search {expected:?}"
                        ));
                    }
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} of the cuts differ, first: {:#?}",
            mismatches.len(),
            &mismatches[..mismatches.len().min(8)]
        );
        let [ltr, other] = cuts;
        assert!(
            ltr > 1_000 && other > 0,
            "anchor: the corpus cuts ({cuts:?})"
        );
        assert_eq!(searches[1], other, "every cut of the other texts searches");
        assert!(
            measured[0] > 100 && measured[1] > 1_000,
            "anchor: the search hands back measured shapes ({measured:?})"
        );
        // About 2 % search (65 of 3,644 when written): a confirmation
        // failed by a pixel at the cut.
        assert!(
            searches[0] * 20 < ltr,
            "left-to-right cuts are read from the shape: {} searched of {ltr}",
            searches[0]
        );
    }

    /// With tracking tight enough that the text and the ellipsis are
    /// narrower than the text, the cut keeps every grapheme: read from the
    /// shape, as the search finds it, in three shapes (no longer candidate
    /// to rule out).
    #[test]
    fn a_cut_can_keep_every_grapheme() {
        use crate::TextCounters;
        let mut fonts = tuffy().font_system();
        let style = TextStyle::default()
            .font_size(9.0)
            .letter_spacing(-4.0)
            .single_line();
        let visible = style.overflow(TextOverflow::Visible);
        let text = "WW";
        let width = TextBuffer::new(&mut fonts, text, &visible, None).width() - 1.0;
        let mut buffer = Buffer::new_empty(PLACEHOLDER_METRICS);
        let mut scratch = EllipsisScratch::default();
        let mut metrics = None;
        let before = TextCounters::this_thread();
        let mut ctx = EllipsisContext {
            scratch: &mut scratch,
            metrics: &mut metrics,
            pitch: false,
        };
        let cut = ellipsize_single_line(
            &mut buffer,
            &mut fonts,
            text,
            &style,
            width,
            CacheKeyFlags::empty(),
            &mut ctx,
        );
        let work = TextCounters::this_thread().since(before);
        let Ellipsized::Cut { shaped: Some(size) } = cut else {
            panic!("a cut read from the shape");
        };
        let cut = ctx.scratch.cut.clone();
        assert_eq!(cut, "WW...", "anchor: the text and the ellipsis fit");
        assert_eq!(Some(cut.clone()), searched(&mut fonts, text, &style, width));
        assert_eq!((work.texts_shaped, work.cut_searches), (3, 0));
        let fresh = TextBuffer::new(&mut fonts, &cut, &visible, None);
        assert_eq!(size, fresh.size(), "the cut's size");
        assert_eq!(laid_out(&held(buffer, &style)), laid_out(&fresh));
        // Second call with cached ellipsis metrics skips shaping `"..."` (2 shapes).
        let mut buffer = Buffer::new_empty(PLACEHOLDER_METRICS);
        let before = TextCounters::this_thread();
        let mut ctx = EllipsisContext {
            scratch: &mut scratch,
            metrics: &mut metrics,
            pitch: false,
        };
        let cut2 = ellipsize_single_line(
            &mut buffer,
            &mut fonts,
            text,
            &style,
            width,
            CacheKeyFlags::empty(),
            &mut ctx,
        );
        let work2 = TextCounters::this_thread().since(before);
        let Ellipsized::Cut {
            shaped: Some(size2),
        } = cut2
        else {
            panic!("the second cut read from the shape");
        };
        assert_eq!(size2, fresh.size(), "the second cut's size");
        assert_eq!(ctx.scratch.cut, cut);
        assert_eq!((work2.texts_shaped, work2.cut_searches), (2, 0));
        assert_eq!(laid_out(&held(buffer, &style)), laid_out(&fresh));
    }

    /// A cut the binary search finds keeps its last candidate's shape when
    /// that candidate is the cut, so the label shapes nothing after the
    /// search; when the last candidate did not fit, the label shapes the
    /// cut once. Over right-to-left, mixed and two-line texts at many
    /// widths both happen in each search, each cut is the search's, and
    /// each kept shape and size is the cut's.
    #[test]
    fn a_searched_cut_keeps_its_last_candidate() {
        use crate::TextCounters;
        let mut fonts = tuffy().font_system();
        let single = TextStyle::default().single_line();
        let wrapping = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let flags = CacheKeyFlags::empty();
        // For each search (one line, several), the cuts that kept their
        // last candidate and those that did not.
        let mut cuts = [[0_u32; 2]; 2];
        for (style, text) in [
            (
                single,
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5e9}\u{5dc}\u{5d5}\u{5dd}",
            ),
            (single, "mixed \u{5e9}\u{5dc}\u{5d5}\u{5dd} text"),
            (
                wrapping,
                "City Environmental Study in Parks and Wetlands summary report",
            ),
        ] {
            let visible = style.overflow(TextOverflow::Visible);
            let lines = style.shape.max_lines;
            let whole = TextBuffer::new(&mut fonts, text, &visible, None).width();
            for step in 1..=24_u8 {
                let width = (whole * f32::from(step) / 25.0).floor().max(1.0);
                let (mut scratch, mut metrics) = (EllipsisScratch::default(), None);
                let mut ctx = EllipsisContext {
                    scratch: &mut scratch,
                    metrics: &mut metrics,
                    pitch: false,
                };
                let mut buffer = Buffer::new_empty(PLACEHOLDER_METRICS);
                let before = TextCounters::this_thread();
                let got = if lines == 1 {
                    ellipsize_single_line(
                        &mut buffer,
                        &mut fonts,
                        text,
                        &style,
                        width,
                        flags,
                        &mut ctx,
                    )
                } else {
                    ellipsize_to_max_lines(
                        &mut buffer,
                        &mut fonts,
                        text,
                        &style,
                        width,
                        flags,
                        &mut ctx,
                    )
                };
                let search = TextCounters::this_thread().since(before);
                let Ellipsized::Cut { shaped } = got else {
                    continue;
                };
                let cut = scratch.cut.clone();
                if cut.is_empty() {
                    continue;
                }
                let at = format!("{text:?} at {width}");
                if lines == 1 {
                    assert_eq!(search.cut_searches, 1, "anchor: {at} is searched");
                }
                assert_is_the_cut(&mut fonts, text, &style, width, &cut);
                let fresh_width = (lines > 1).then_some(width);
                let fresh = TextBuffer::new(&mut fonts, &cut, &visible, fresh_width);
                if let Some(size) = shaped {
                    assert_eq!(size, fresh.size(), "{at}: the kept size");
                    assert_eq!(
                        laid_out(&held(buffer, &style)),
                        laid_out(&fresh),
                        "{at}: the kept shape"
                    );
                }
                // The label searches again and shapes the cut only when
                // the search did not keep it.
                let before = TextCounters::this_thread();
                let label = TextBuffer::new(&mut fonts, text, &style, Some(width));
                let shapes = TextCounters::this_thread().since(before).texts_shaped;
                assert_eq!(
                    shapes,
                    search.texts_shaped + u64::from(shaped.is_none()),
                    "{at}: the label's shapes"
                );
                assert_eq!(label.size(), fresh.size(), "{at}: the label's size");
                assert_eq!(
                    laid_out(&label),
                    laid_out(&fresh),
                    "{at}: the label's shape"
                );
                cuts[usize::from(lines > 1)][usize::from(shaped.is_none())] += 1;
            }
        }
        assert!(
            cuts.iter().flatten().all(|&count| count > 0),
            "anchor: each search's cuts kept and not kept ({cuts:?})"
        );
    }

    /// Asserts `cut` is the cut of `text` at `width` in `style`: on one
    /// line, the reference search's; on several, it fits the lines, and
    /// one grapheme more does not (the binary search tried it).
    fn assert_is_the_cut(
        fonts: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        width: f32,
        cut: &str,
    ) {
        let lines = style.shape.max_lines as usize;
        if lines == 1 {
            let expected = searched(fonts, text, style, width);
            assert_eq!(Some(cut), expected.as_deref(), "{text:?} at {width}");
            return;
        }
        let visible = style.overflow(TextOverflow::Visible);
        let mut lines_of = |candidate: &str| {
            let shaped = TextBuffer::new(fonts, candidate, &visible, Some(width));
            shaped.buffer().layout_runs().count()
        };
        assert!(lines_of(cut) <= lines, "{text:?} at {width}: {cut:?} fits");
        let kept = cut
            .strip_suffix(ELLIPSIS)
            .expect("a cut ends in the ellipsis");
        let next = UnicodeSegmentation::graphemes(text, true).nth(kept.graphemes(true).count());
        if let Some(next) = next {
            let longer = format!("{kept}{next}{ELLIPSIS}");
            assert!(
                lines_of(&longer) > lines,
                "{text:?} at {width}: {longer:?} does not fit"
            );
        }
    }

    /// A shape made in a buffer an earlier shape handed back is the shape a
    /// fresh buffer makes, whatever the buffer held: more lines, another
    /// size and spacing, a width, right-to-left text, a cut, no text, other
    /// flags. A shape's glyphs carry its flags, the kept probe's too.
    #[test]
    fn a_reused_buffer_shapes_as_a_fresh_one() {
        let mut fonts = tuffy().font_system();
        let plain = TextStyle::default();
        let label = TextStyle::default().single_line();
        let wrapping = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let large = TextStyle::default().font_size(31.0).letter_spacing(1.5);
        let numeric = TextStyle::default().numeric();
        let unligated = TextStyle::default().disable_ligatures();
        let spaced = TextStyle::default().line_height(2.0);
        let requests = [
            ("first line\nsecond line\nthird line", plain, None),
            ("one", plain, None),
            ("a label that wraps at sixty pixels", plain, Some(60.0)),
            ("TEMP 187.42 +1.3%", label, Some(60.0)),
            ("TEMP 187.42 +1.3%", label, Some(400.0)),
            ("\u{5e9}\u{5dc}\u{5d5}\u{5dd} 42", plain, Some(80.0)),
            ("tracked", large, None),
            (
                "TEMP 187.42 +1.3% and a few more words",
                wrapping,
                Some(120.0),
            ),
            ("", plain, None),
            ("short\nand two lines", wrapping, None),
            ("a\r\nb\r\n", plain, None),
            ("1,234.50", numeric, None),
            ("tab\there", unligated, Some(400.0)),
            ("two lines\nspaced", spaced, None),
            ("last", plain, Some(400.0)),
        ];
        let unhinted = CacheKeyFlags::DISABLE_HINTING;
        let mut carried = Buffer::new_empty(PLACEHOLDER_METRICS);
        let mut cut = 0;
        let mut flagged = 0;
        for (at_request, (text, style, width)) in requests.into_iter().enumerate() {
            // Every other shape unhinted, so the buffer a shape is made in
            // last held the other flags; the fitting label at 400 px, whose
            // probe is kept, is one of them.
            let flags = if at_request % 2 == 0 {
                unhinted
            } else {
                CacheKeyFlags::empty()
            };
            let reused = TextBuffer::new_in(carried, &mut fonts, text, &style, width, flags);
            let fresh = TextBuffer::with_flags(&mut fonts, text, &style, width, flags);
            let at = format!("{text:?} at {width:?} with {flags:?}");
            let glyph_flags = reused
                .buffer()
                .layout_runs()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.cache_key_flags))
                .collect::<Vec<_>>();
            assert!(
                glyph_flags.iter().all(|&glyph| glyph == flags),
                "{at}: its glyphs carry its flags: {glyph_flags:?}"
            );
            flagged += usize::from(flags == unhinted && !glyph_flags.is_empty());
            assert_eq!(reused.size(), fresh.size(), "{at}: size");
            assert_eq!(reused.truncated(), fresh.truncated(), "{at}: cut");
            assert_eq!(laid_out(&reused), laid_out(&fresh), "{at}: glyphs");
            assert_eq!(
                reused.buffer().lines.len(),
                fresh.buffer().lines.len(),
                "{at}: lines"
            );
            assert_eq!(
                (reused.first_baseline(), reused.last_baseline()),
                (fresh.first_baseline(), fresh.last_baseline()),
                "{at}: baselines"
            );
            assert_eq!(
                format!("{:?}", ShapedText::from_buffer(&reused)),
                format!("{:?}", ShapedText::from_buffer(&fresh)),
                "{at}: the shape an engine keeps"
            );
            cut += usize::from(fresh.truncated());
            carried = reused.into_buffer();
        }
        assert_eq!(cut, 2, "anchor: the two cuts are cut");
        assert_eq!(flagged, 7, "anchor: the unhinted shapes with glyphs");
    }

    #[test]
    fn ellipsis_text_renders_empty_when_even_ellipsis_cannot_fit() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().single_line();

        let constrained = TextBuffer::new(&mut fonts, "Retry", &style, Some(1.0));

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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let text = "City Environmental Study in Parks and Wetlands summary report";

        let constrained = TextBuffer::new(&mut fonts, text, &style, Some(90.0));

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
        let mut fonts = CosmicFontSystem::new();
        let plain = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Visible);
        let ellipsized = TextStyle::default().max_lines(2);
        assert_ne!(plain, ellipsized, "the control: two overflows");
        assert_eq!(ellipsized.shape.overflow, TextOverflow::Ellipsis);
        let text = "Parks and Wetlands";

        let baseline = TextBuffer::new(&mut fonts, text, &plain, Some(120.0));
        let constrained = TextBuffer::new(&mut fonts, text, &ellipsized, Some(120.0));

        // Fits within two wrapped lines: no rewrite, identical geometry.
        assert!(!constrained.truncated());
        assert_eq!(constrained.size(), baseline.size());
        assert_eq!(
            shaped_line_count(&constrained),
            shaped_line_count(&baseline)
        );
        // The control: text that needs more lines is cut by the default
        // and not by `Visible`.
        let long = "City Environmental Study in Parks and Wetlands summary report";
        assert!(TextBuffer::new(&mut fonts, long, &ellipsized, Some(90.0)).truncated());
        assert!(!TextBuffer::new(&mut fonts, long, &plain, Some(90.0)).truncated());
    }

    #[test]
    fn multi_line_ellipsis_renders_empty_when_even_ellipsis_cannot_fit() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default()
            .max_lines(3)
            .overflow(TextOverflow::Ellipsis);

        let constrained = TextBuffer::new(&mut fonts, "Pattern day", &style, Some(1.0));

        assert_eq!(constrained.width(), 0.0);
        assert!(constrained.height() > 0.0);
    }

    #[test]
    fn letter_spacing_widens_measured_width_per_cluster_gap() {
        let mut fonts = CosmicFontSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(2.0);

        let base = TextBuffer::new(&mut fonts, "AAAA", &untracked, None);
        let spaced = TextBuffer::new(&mut fonts, "AAAA", &tracked, None);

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
        let mut fonts = CosmicFontSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(3.0);
        // "e" + COMBINING ACUTE ACCENT + "b": two grapheme clusters.
        // The combining mark must NOT receive its own tracking gap.
        let text = "e\u{301}b";

        let base = TextBuffer::new(&mut fonts, text, &untracked, None);
        let spaced = TextBuffer::new(&mut fonts, text, &tracked, None);

        let delta = spaced.width() - base.width();
        assert!(
            (delta - 3.0).abs() < 0.001,
            "expected +3.0px from exactly ONE inter-cluster gap, got {delta}"
        );
    }

    #[test]
    fn sub_pixel_letter_spacing_accumulates_across_clusters() {
        // An app may track 9px labels at 0.27px. Sub-pixel spacing must
        // accumulate in f32 across clusters — 10 gaps x 0.27px = +2.7px —
        // not vanish to zero (or blow up to 1px) via per-glyph rounding.
        let mut fonts = CosmicFontSystem::new();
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

        let base = TextBuffer::new(&mut fonts, text, &untracked, None);
        let spaced = TextBuffer::new(&mut fonts, text, &tracked, None);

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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().single_line().letter_spacing(2.0);
        let text = "Retry Secure Storage";

        let natural = TextBuffer::new(&mut fonts, text, &style, None);
        let constrained = TextBuffer::new(&mut fonts, text, &style, Some(72.0));

        // The ellipsis binary search must measure TRACKED widths, so the
        // truncated text still fits the constraint with tracking applied.
        assert!(natural.width() > constrained.width());
        assert!(
            constrained.width() <= 72.0,
            "tracked ellipsis text must fit its max width, got {}",
            constrained.width()
        );
    }

    /// The hinting flag moves no glyph: a cut label's probe measures the
    /// cut as wide with the flag as without it, the search finds the same
    /// cut either way, and the shape drawn, made with the flags its probes
    /// carried, is as wide as a probe measured it. Over sizes on both
    /// sides of the hinted range and widths that cut.
    #[test]
    fn a_cut_label_measures_as_its_shape_with_either_hinting() {
        let mut fonts = tuffy().font_system();
        let text = "TEMP 187.42 +1.3%";
        let hintings = [CacheKeyFlags::empty(), CacheKeyFlags::DISABLE_HINTING];
        let mut cuts = 0;
        for size in [9.0, 14.0, 23.0, 31.0] {
            let label = TextStyle::default().font_size(size).single_line();
            let visible = label.overflow(TextOverflow::Visible);
            let whole = TextBuffer::new(&mut fonts, text, &visible, None).width();
            for eighths in 1..8_u8 {
                let width = (whole * f32::from(eighths) / 8.0).floor();
                let at = format!("{size} px at {width} px");
                let drawn = hintings.map(|flags| {
                    let shape =
                        TextBuffer::with_flags(&mut fonts, text, &label, Some(width), flags);
                    assert!(shape.truncated(), "anchor: {at} cuts");
                    let cut = shape.buffer().lines[0].text().to_owned();
                    // The cut as a probe of either hinting measures it.
                    let probed = hintings.map(|probe_flags| {
                        let mut probe = Buffer::new_empty(PLACEHOLDER_METRICS);
                        measure_single_line_width(&mut probe, &mut fonts, &cut, &label, probe_flags)
                    });
                    assert_eq!(
                        probed,
                        [shape.width(); 2],
                        "{at} with {flags:?}: {cut:?} is drawn as wide as a probe measures it"
                    );
                    (cut, shape.size())
                });
                assert_eq!(drawn[0], drawn[1], "{at}: the same cut either way");
                cuts += usize::from(drawn[0].0.len() > ELLIPSIS.len());
            }
        }
        assert!(cuts >= 24, "anchor: the cuts keep text ({cuts} of 28)");
    }

    /// KNOWN LIMITATION (audit F1, deliberate): letter spacing is applied
    /// POST-shape, so cosmic-text's wrap decisions are made with the
    /// UNTRACKED advances. Wrap-enabled tracked text therefore breaks
    /// lines exactly like its untracked twin, and the measured (and
    /// painted) line width includes the tracking and may exceed
    /// `max_width` by up to `letter_spacing x (clusters_per_line - 1)`.
    /// Single-line and ellipsized text (the common case) is
    /// exact. This test pins the behavior so a change to it is a
    /// conscious decision, not drift.
    #[test]
    fn letter_spacing_does_not_change_wrap_decisions() {
        let mut fonts = CosmicFontSystem::new();
        let untracked = TextStyle::default();
        let tracked = TextStyle::default().letter_spacing(3.0);
        let text = "Hello World This Is A Long Text";

        let base = TextBuffer::new(&mut fonts, text, &untracked, Some(100.0));
        let spaced = TextBuffer::new(&mut fonts, text, &tracked, Some(100.0));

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
        let mut fonts = CosmicFontSystem::new();

        let small_style = TextStyle {
            font_size: 10.0,
            ..Default::default()
        };

        let large_style = TextStyle {
            font_size: 24.0,
            ..Default::default()
        };

        let small = TextBuffer::new(&mut fonts, "Test", &small_style, None);
        let large = TextBuffer::new(&mut fonts, "Test", &large_style, None);

        // Larger font should produce larger dimensions
        assert!(large.width() > small.width());
        assert!(large.height() > small.height());
    }

    #[test]
    fn test_text_buffer_unicode() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();

        // Test various Unicode characters
        let ascii = TextBuffer::new(&mut fonts, "Hello", &style, None);
        let chinese = TextBuffer::new(&mut fonts, "你好", &style, None);
        let emoji = TextBuffer::new(&mut fonts, "😀", &style, None);

        // All should produce valid buffers
        assert!(ascii.width() > 0.0);
        assert!(ascii.height() > 0.0);
        assert!(chinese.height() > 0.0); // Width might be 0 if no CJK font
        assert!(emoji.height() > 0.0); // Width might be 0 if no emoji font
    }

    #[test]
    fn test_text_buffer_size_struct() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "Test", &style, None);

        let size = buffer.size();
        assert_eq!(size.width, buffer.width());
        assert_eq!(size.height, buffer.height());
    }

    #[test]
    fn test_first_baseline() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "Hello", &style, None);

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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "Hello", &style, None);

        // Single line text: first and last baseline should be the same
        let first = buffer.first_baseline();
        let last = buffer.last_baseline();
        assert_eq!(first, last);
    }

    #[test]
    fn test_multiline_baselines() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "Hello\nWorld", &style, None);

        let first = buffer.first_baseline();
        let last = buffer.last_baseline();

        assert!(first.is_some());
        assert!(last.is_some());

        // Last baseline should be below first baseline for multiline
        assert!(last.unwrap() > first.unwrap());
    }

    #[test]
    fn test_empty_text_baseline() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "", &style, None);

        // Empty text should have no layout runs, hence no baseline
        // Note: cosmic-text might still return a run for empty text
        // so we just verify the result is sensible
        let first = buffer.first_baseline();
        let last = buffer.last_baseline();

        // Both should be consistent (either both Some or both None)
        assert_eq!(first.is_some(), last.is_some());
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
        let mut fonts = tuffy().font_system();
        let filling = COSMIC_MATCH_CACHE_LIMIT - 2;
        let before = TextCounters::this_thread();
        for index in 0..filling {
            let _ = TextBuffer::new(&mut fonts, "x", &family(index), None);
        }
        assert_eq!(
            TextCounters::this_thread().since(before).shape_invocations,
            filling as u64,
            "one shape per buffer"
        );
        let first = fonts.get_font_matches(&text_style_to_attrs(&family(0)));
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic holds the first family"
        );
        let _ = TextBuffer::new(&mut fonts, "x", &family(filling), None);
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic's cache holds the families alone, so it did not fill and clear"
        );
    }

    /// Cosmic's match cache at its 256-entry cap, the limit the ledger
    /// keeps: a buffer of non-empty text looks its key up at least twice
    /// (its run, then its ellipsis), so the buffer whose first lookup fills
    /// cosmic's cache finds it full on the next and clears it. A match
    /// list cosmic has dropped is held by this test alone.
    #[test]
    fn the_buffer_that_fills_cosmics_match_cache_clears_it() {
        use crate::match_ledger::COSMIC_MATCH_CACHE_LIMIT;
        let family = |index: usize| TextStyle::default().font_family(format!("Family {index}"));
        let mut fonts = tuffy().font_system();
        // 255 families: one entry short of the cap.
        let filling = COSMIC_MATCH_CACHE_LIMIT - 1;
        for index in 0..filling {
            let _ = TextBuffer::new(&mut fonts, "x", &family(index), None);
        }
        let first = fonts.get_font_matches(&text_style_to_attrs(&family(0)));
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "cosmic holds the first family"
        );
        let _ = TextBuffer::new(&mut fonts, "x", &family(filling), None);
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
    use crate::ShapedText;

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
        fonts: &mut CosmicFontSystem,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> usize {
        TextBuffer::new(fonts, text, style, max_width)
            .buffer()
            .layout_runs()
            .count()
    }

    #[test]
    fn each_input_shapes_as_two_lines() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        for input in inputs() {
            for max_width in [None, Some(400.0)] {
                assert_eq!(
                    layout_runs(&mut fonts, &input, &style, max_width),
                    2,
                    "{input:?} at {max_width:?}"
                );
            }
            let buffer = TextBuffer::new(&mut fonts, &input, &style, None);
            assert_eq!(
                ShapedText::from_buffer(&buffer).glyph_runs.len(),
                2,
                "{input:?}: the shape's glyph runs"
            );
        }
    }

    #[test]
    fn each_input_shapes_as_one_line_in_a_single_line_style() {
        let mut fonts = CosmicFontSystem::new();
        for style in [
            TextStyle::default()
                .max_lines(1)
                .overflow(TextOverflow::Visible),
            TextStyle::default().single_line(),
        ] {
            for input in inputs() {
                assert_eq!(
                    layout_runs(&mut fonts, &input, &style, Some(400.0)),
                    1,
                    "{input:?} with {style:?}"
                );
            }
        }
    }

    /// The shape an engine keeps for each input: two lines, as measured.
    #[test]
    fn each_input_measures_as_two_lines() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        for input in inputs() {
            for max_width in [None, Some(300.0)] {
                let shaped = ShapedText::from_buffer(&TextBuffer::new(
                    &mut fonts, &input, &style, max_width,
                ));
                let (Some(first), Some(last)) = (shaped.first_baseline(), shaped.last_baseline())
                else {
                    panic!("{input:?} at {max_width:?}: no baselines");
                };
                assert!(last > first, "{input:?} at {max_width:?}: two lines");
                assert!(shaped.size().width > 0.0, "{input:?} at {max_width:?}");
            }
        }
    }

    #[test]
    fn each_input_reports_a_caret_stop_per_grapheme() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().max_lines(1);
        for input in inputs() {
            let graphemes = UnicodeSegmentation::graphemes(input.as_str(), true).count();
            let offsets = TextBuffer::new(&mut fonts, &input, &style, None).caret_offsets(&input);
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
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().max_lines(1);
        let expected = TextBuffer::new(&mut fonts, "ab cd", &style, None).caret_offsets("ab cd");
        for separator in ['\u{001C}', '\u{0085}', '\u{2029}'] {
            let text = format!("ab{separator}cd");
            let offsets = TextBuffer::new(&mut fonts, &text, &style, None).caret_offsets(&text);
            assert_eq!(offsets, expected, "{separator:?}");
        }

        // Each separator's extra bytes add to the shift of every later
        // stop: 1 byte before `c`, 3 before `d`.
        let expected =
            TextBuffer::new(&mut fonts, "a b c d", &style, None).caret_offsets("a b c d");
        let text = "a\u{001C}b\u{0085}c\u{2029}d";
        let offsets = TextBuffer::new(&mut fonts, text, &style, None).caret_offsets(text);
        assert_eq!(offsets, expected);
    }

    /// Controls: inputs that never panicked keep a sensible line count.
    #[test]
    fn separators_that_never_panicked_keep_their_meaning() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        // U+2029 between two left-to-right paragraphs did not panic; it now
        // breaks the line, as a paragraph separator should.
        assert_eq!(layout_runs(&mut fonts, "a\u{2029}b", &style, None), 2);
        // U+2028 is bidi class WS, not B, and cosmic-text does not break on
        // it: one paragraph, one line, untouched by the guard.
        assert_eq!(
            layout_runs(&mut fonts, &format!("a\u{2028}{HEBREW}"), &style, None),
            1
        );
        // `\n` is split by cosmic-text itself.
        assert_eq!(
            layout_runs(&mut fonts, &format!("a\n{HEBREW}"), &style, None),
            2
        );
        let single = TextStyle::default().max_lines(1);
        assert_eq!(layout_runs(&mut fonts, "a\u{2029}b", &single, None), 1);
    }
}
