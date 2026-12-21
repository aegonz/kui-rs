//! Shaped text: glyph runs with their cluster-tracked positions, and the
//! fit facts the shaped-text cache keys on.

use cosmic_text::LayoutGlyph;

use crate::TextBuffer;
use crate::glyph_key::{GlyphKey, NO_FACE};
use crate::line_face::LineFace;
use crate::style::TextOverflow;
use crate::style::TextStyle;
use kui_types::Size;

/// Pair each glyph of a layout run with its CLUSTER index, in the run's
/// EMISSION order.
///
/// Emission order is visual left-to-right for LTR-base lines but visual
/// RIGHT-TO-LEFT for RTL-base lines — cosmic-text walks RTL lines from
/// the right edge with x decreasing (audit F1/F4) — so cluster index 0
/// is the visually leftmost cluster only for LTR-base lines; on
/// RTL-base lines it is the visually RIGHTMOST. Consumers that need
/// visual positions must direction-flip via `LayoutRun::rtl` (see
/// [`ShapedText::on_face`]).
///
/// A cluster is a maximal run of consecutive glyphs sharing the same
/// source `start` byte: combining marks and multi-glyph decompositions
/// stay grouped with their base, so letter spacing (which is applied
/// per cluster, audit F1) never splits a grapheme apart. Glyphs of one
/// cluster are emitted contiguously in both directions. Both the
/// measure side ([`cluster_count`] via `measure_buffer`) and the render
/// side ([`ShapedText::on_face`]) derive tracking from this one
/// grouping so measured and painted geometry can never disagree.
pub(crate) fn cluster_indices(
    glyphs: &[LayoutGlyph],
) -> impl Iterator<Item = (usize, &LayoutGlyph)> {
    let mut previous_start: Option<usize> = None;
    let mut cluster = 0usize;
    glyphs.iter().map(move |glyph| {
        match previous_start {
            Some(start) if start != glyph.start => {
                cluster += 1;
                previous_start = Some(glyph.start);
            }
            None => previous_start = Some(glyph.start),
            Some(_) => {}
        }
        (cluster, glyph)
    })
}

/// Number of clusters in a layout run's glyphs (see [`cluster_indices`]).
pub(crate) fn cluster_count(glyphs: &[LayoutGlyph]) -> usize {
    cluster_indices(glyphs)
        .last()
        .map_or(0, |(index, _)| index + 1)
}

/// Maximum byte offset representable in [`PositionedGlyph::end_and_rtl`]
/// (bits `0..31`; bit `31` holds the bidi RTL flag).
const MAX_BYTE_END: usize = (u32::MAX >> 1) as usize;
pub(crate) const RTL_BIT: u32 = 1 << 31;

/// Compact shaped glyph: its kept key and whole-pixel place worked out when
/// the shape is made, plus the extent and caret fields read after shaping.
#[derive(Debug, Clone, Copy)]
pub struct PositionedGlyph {
    /// Kept raster key and whole-pixel position at run origin `(0, line_y)`
    /// (updated by [`Self::set_face`], [`Self::set_weight`],
    /// [`Self::snap_to_pixel`], and [`Self::snap_to_pitch`]), so a paint reads
    /// it with no cosmic-text call ([`GlyphRun::located`], F-966): 24 bytes.
    place: (GlyphKey, [i32; 2]),
    /// Pen x in device pixels (letter spacing and digit pitch applied).
    x: f32,
    /// Advance width in device pixels (digit pitch applied).
    w: f32,
    /// Cluster start byte offset in guarded line text.
    start: u32,
    /// Cluster end byte offset (bits 0..31) and bidi RTL bit (bit 31).
    end_and_rtl: u32,
}

const _: () = assert!(
    size_of::<PositionedGlyph>() == 40,
    "a compact glyph is 40 bytes"
);
const _: () = assert!(
    align_of::<PositionedGlyph>() == 4,
    "a compact glyph is 4-byte aligned"
);

impl PositionedGlyph {
    /// Create from a cosmic-text `LayoutGlyph` shifted right by `x_offset`
    /// logical pixels — the per-cluster letter-spacing advance (audit F1;
    /// `0.0` for untracked text).
    ///
    /// The offset stays in `f32` so sub-pixel tracking (e.g. `0.27` px)
    /// accumulates exactly across clusters; rounding happens only when
    /// resolving the final pixel position + subpixel bin, identical to
    /// untracked glyphs.
    /// Its face index is [`NO_FACE`] and its key's tag `0` until the engine
    /// that shaped it sets them ([`Self::set_face`]); `line_y` is its run's
    /// baseline, for its place.
    pub(crate) fn from_layout_glyph_tracked(
        glyph: &LayoutGlyph,
        x_offset: f32,
        line_y: f32,
    ) -> Self {
        let (x, physical) = if x_offset == 0.0 {
            (glyph.x, glyph.physical((0.0, line_y), 1.0))
        } else {
            let mut moved = glyph.clone();
            moved.x += x_offset;
            (moved.x, moved.physical((0.0, line_y), 1.0))
        };
        let place = (
            GlyphKey::of(0, NO_FACE, &physical.cache_key),
            [physical.x, physical.y],
        );
        debug_assert!(u32::try_from(glyph.start).is_ok());
        debug_assert!(glyph.end <= MAX_BYTE_END);
        let start = u32::try_from(glyph.start).unwrap_or(u32::MAX);
        let end = glyph.end.min(MAX_BYTE_END) as u32;
        let end_and_rtl = end | (u32::from(glyph.level.is_rtl()) << 31);
        Self {
            place,
            x,
            w: glyph.w,
            start,
            end_and_rtl,
        }
    }

    /// The face's index in its library's face table: [`NO_FACE`] for a
    /// glyph no engine shaped.
    #[inline]
    pub(crate) const fn face(&self) -> u16 {
        self.place.0.face_index()
    }

    /// Set the face's index in the face table of the library tagged `tag`,
    /// the tag its run gets.
    #[inline]
    pub(crate) const fn set_face(&mut self, tag: u32, face: u16) {
        self.place.0 = self.place.0.placed(tag, face);
    }

    /// Put the glyph's pen on the nearest whole pixel, so
    /// [`GlyphRun::located`] gives it x bin `0`: for a colour bitmap face's
    /// glyph, whose image ignores the subpixel offset (swash offsets outlines
    /// only), so one raster serves every position and none is drawn up to
    /// ¾ px left of its pen. The pen moves through the glyph's drawing offset
    /// alone; its advance and its x (carets, hit tests) stay. The engine that
    /// shapes the glyph calls this once, when the shape is made, passing the
    /// corresponding `cosmic` layout glyph from the live shaping buffer. A
    /// glyph whose new offset would not be finite (at a subnormal size, or
    /// from a pen or offset that is not) keeps its place untouched. `line_y`
    /// and `tag` are its run's, for its place.
    pub(crate) fn snap_to_pixel(&mut self, cosmic: &LayoutGlyph, line_y: f32, tag: u32) {
        let size = cosmic.font_size;
        if size == 0.0 || !size.is_finite() {
            return;
        }
        let pen = size.mul_add(cosmic.x_offset, self.x);
        // `physical` adds `x + size × x_offset` back: the whole pixel, to
        // well inside the ⅛ px that rounds to bin 0.
        let offset = (pen.round() - self.x) / size;
        if offset.is_finite() {
            let mut snapped = cosmic.clone();
            snapped.x = self.x;
            snapped.x_offset = offset;
            // Preserve any weight rewritten by `rewrite_weights` (e.g. a
            // static bitmap face shaped under `.bold()`).
            snapped.font_weight = fontdb::Weight(self.place.0.weight());
            let physical = snapped.physical((0.0, line_y), 1.0);
            self.place = (
                GlyphKey::of(tag, self.face(), &physical.cache_key),
                [physical.x, physical.y],
            );
        }
    }

    /// Set the weight its key carries: the weight its face draws
    /// ([`crate::raster::DrawnWeight`]), where cosmic-text gives the
    /// weight the style asked for.
    #[inline]
    pub(crate) const fn set_weight(&mut self, weight: fontdb::Weight) {
        self.place.0 = self.place.0.weighted(weight);
    }

    /// Put the glyph at `x` with advance `w` on the digit pitch
    /// ([`crate::numeric::snap_shape`]), updating its kept place for its
    /// run's baseline `line_y` and library tag `tag`.
    #[inline]
    pub(crate) fn snap_to_pitch(
        &mut self,
        cosmic: &LayoutGlyph,
        x: f32,
        w: f32,
        line_y: f32,
        tag: u32,
    ) {
        self.x = x;
        self.w = w;
        let mut shifted = cosmic.clone();
        shifted.x = x;
        shifted.w = w;
        shifted.font_weight = fontdb::Weight(self.place.0.weight());
        let physical = shifted.physical((0.0, line_y), 1.0);
        self.place = (
            GlyphKey::of(tag, self.face(), &physical.cache_key),
            [physical.x, physical.y],
        );
    }

    /// Pen x in device pixels (letter spacing and digit pitch applied).
    #[inline]
    pub(crate) const fn x(&self) -> f32 {
        self.x
    }

    /// Advance width in device pixels (digit pitch applied).
    #[inline]
    pub(crate) const fn w(&self) -> f32 {
        self.w
    }

    /// Cluster start byte offset in guarded line text.
    #[inline]
    pub(crate) const fn start(&self) -> usize {
        self.start as usize
    }

    /// Raw `u32` cluster start byte offset, for [`crate::text_buffer::push_caret_stops_slice`].
    #[inline]
    pub(crate) const fn start_u32(&self) -> u32 {
        self.start
    }

    /// Raw packed end-byte + RTL bit word, for [`crate::text_buffer::push_caret_stops_slice`].
    #[inline]
    pub(crate) const fn end_and_rtl_u32(&self) -> u32 {
        self.end_and_rtl
    }

    /// Cluster end byte offset in guarded line text.
    #[inline]
    pub(crate) const fn end(&self) -> usize {
        (self.end_and_rtl & !RTL_BIT) as usize
    }

    /// Whether this glyph belongs to a right-to-left bidi level.
    #[inline]
    pub(crate) const fn is_rtl(&self) -> bool {
        self.end_and_rtl & RTL_BIT != 0
    }

    /// Caret-stop span view of this glyph.
    #[inline]
    pub(crate) const fn span(&self) -> crate::text_buffer::GlyphSpan {
        crate::text_buffer::GlyphSpan {
            start: self.start(),
            end: self.end(),
            x: self.x,
            w: self.w,
            rtl: self.is_rtl(),
        }
    }

    /// Kept `(GlyphKey, [x, y])` pair, for tests.
    #[cfg(test)]
    #[inline]
    pub(crate) const fn place(&self) -> (GlyphKey, [i32; 2]) {
        self.place
    }
}

/// A run of glyphs with the same style on a single line.
#[derive(Debug, Clone)]
pub struct GlyphRun {
    /// Positioned glyphs in this run.
    pub(crate) glyphs: Vec<PositionedGlyph>,
    /// Line Y position (baseline offset from top).
    pub(crate) line_y: f32,
    /// The tag of the library whose face table the glyphs' face indices
    /// are in: 0 until the engine that shaped it sets it.
    pub(crate) tag: u32,
}

// A run is indexed on every measure: at a power of two, its offset is one
// shift. A stored extent made it 48 bytes, and the paired timing check read
// an instruction more a lookup (1.13b A), so the extent is worked out on
// demand instead.
const _: () = assert!(size_of::<GlyphRun>() == 32, "a glyph run is 32 bytes");

impl GlyphRun {
    /// The run's glyphs, in emission order.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn glyphs(&self) -> &[PositionedGlyph] {
        &self.glyphs
    }

    /// The line's baseline, from the top of the text.
    #[must_use]
    pub const fn line_y(&self) -> f32 {
        self.line_y
    }

    /// The row its glyphs are drawn on: the line's baseline, truncated to
    /// a whole device pixel as each glyph's position is
    /// ([`Self::located`]). A decoration line hangs from it.
    #[must_use]
    pub const fn baseline(&self) -> i32 {
        self.line_y as i32
    }

    /// The span its glyphs' advances cover, from the text's left, in
    /// device pixels: the leftmost glyph's pen position to the rightmost
    /// one's plus its advance, letter spacing included, by the least and
    /// greatest so right-to-left runs give it too. What a decoration line
    /// spans. `None` for a run of no glyph. Worked out from the glyphs on
    /// each call; a shape keeps its first run's ([`ShapedText::extents`]).
    #[must_use]
    pub fn extent(&self) -> Option<[f32; 2]> {
        self.glyphs.iter().fold(None, |span, glyph| {
            let (x0, x1) = (glyph.x(), glyph.x() + glyph.w());
            Some(span.map_or([x0, x1], |[a, b]: [f32; 2]| [a.min(x0), b.max(x1)]))
        })
    }

    /// Each glyph's key and whole-pixel position (x, then the baseline y)
    /// relative to the text's top-left, in emission order, from the shape
    /// alone. A key packs the shape's own fields with no lookup: the face
    /// index and tag were set when the engine shaped it. (A shape made
    /// outside an engine, which only tests make, gives keys of tag 0 and
    /// face [`u16::MAX`], which no raster thread takes and
    /// [`GlyphKey::from_bits`] refuses.)
    ///
    /// Drawn at a whole-pixel origin, a glyph is at its position plus the
    /// origin with the same key, so a label keeps its keys wherever it is
    /// drawn. (Resolving the glyph at the final origin instead adds the
    /// origin in `f32` before binning: the bin can change with the origin,
    /// and the y truncation toward zero differs above the origin.)
    ///
    /// ```
    /// fn first(text: &kui_text::ShapedText) -> Option<(kui_text::GlyphKey, [i32; 2])> {
    ///     text.displayed_runs().first()?.located().next()
    /// }
    /// ```
    ///
    /// The glyphs themselves stay inside the crate, so none is located
    /// against a baseline of the caller's choosing:
    ///
    /// ```compile_fail,E0599
    /// fn count(run: &kui_text::GlyphRun) -> usize {
    ///     run.glyphs().len()
    /// }
    /// ```
    ///
    /// Each place was worked out when the shape was made and kept as the
    /// engine named its face and weight and snapped a bitmap glyph to a
    /// whole pixel (F-966): a paint makes no cosmic-text call per glyph.
    #[inline]
    pub fn located(&self) -> impl ExactSizeIterator<Item = (GlyphKey, [i32; 2])> + '_ {
        self.glyphs.iter().map(|glyph| glyph.place)
    }
}

/// Shaped text ready for rendering.
///
/// Contains pre-computed glyph positions and metrics, avoiding
/// the need to re-shape text every frame.
#[derive(Debug, Clone)]
pub struct ShapedText {
    /// Glyph runs (one per line segment).
    pub(crate) glyph_runs: Vec<GlyphRun>,
    /// Total size of the shaped text.
    pub(crate) size: Size,
    /// Y offset of the first baseline from the top; `None` for no line.
    pub(crate) first_baseline: Option<f32>,
    /// Y offset of the last displayed baseline (capped at `max_lines`).
    pub(crate) last_baseline: Option<f32>,
    /// How many of `glyph_runs` are displayed: at most `max_lines`.
    pub(crate) displayed: u32,
    /// The box the displayed glyphs raster into ([`Self::ink`]); set by
    /// the engine that made the shape, `None` from a shape made outside one.
    pub(crate) ink: Option<[i32; 4]>,
    /// Some displayed glyph comes from a colour face
    /// ([`Self::has_color_faces`]); set by the engine that made the shape.
    pub(crate) color_faces: bool,
    /// What an engine's shape cache needs to share this shape across widths.
    pub(crate) fit: FitInfo,
    /// The first run's [`GlyphRun::extent`], worked out when the shape was
    /// made ([`Self::extents`]).
    pub(crate) first_extent: Option<[f32; 2]>,
}

/// Facts about one shape that decide whether it is the shape another
/// width would produce (see [`ShapedText::fits`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct FitInfo {
    /// The widest line's width as cosmic-text measured it for wrapping
    /// (`LayoutRun::line_w`: no letter spacing; a wrapped line leaves out
    /// the blank it broke after, a source line's end keeps its blanks).
    pub(crate) untracked_width: f32,
    /// Whether any source line wrapped (more layout runs than lines).
    pub(crate) wrapped: bool,
    /// Whether any line is right-to-left. cosmic-text anchors those at the
    /// wrap width, so their glyph positions depend on it.
    pub(crate) rtl: bool,
    /// Whether the ellipsis search shortened the text.
    pub(crate) truncated: bool,
    /// Layout runs (visual lines), uncapped.
    pub(crate) line_count: u32,
    /// Whether this numeric figure kept the shaper's geometry because the
    /// digit pitch would have taken it past its width
    /// ([`crate::numeric::snap_shape`]): the unbounded shape takes the
    /// pitch, so this one is not it.
    pub(crate) off_pitch: bool,
}

impl ShapedText {
    /// Build shaped text from a [`TextBuffer`], applying the buffer's
    /// letter spacing as post-shape per-CLUSTER x advances (audit F1).
    ///
    /// This is the only way a shape is made (an engine's miss), so its
    /// glyph positions always match the tracking that
    /// `measure_buffer` folded into the buffer's measured size: each
    /// cluster shifts right by `letter_spacing x visual_index`, where
    /// the VISUAL index counts clusters from the line's visual LEFT
    /// edge. [`cluster_indices`] yields clusters in emission order —
    /// visual left-to-right for LTR-base lines, visual right-to-left
    /// for RTL-base lines — so RTL-base lines (`LayoutRun::rtl`) flip
    /// the index. In both directions the visually-leftmost cluster
    /// stays anchored, every visually-adjacent gap widens by exactly
    /// `letter_spacing`, and the visually-rightmost cluster's shift
    /// (`letter_spacing x (cluster_count - 1)`) is exactly the width
    /// increment the measure side reports — measure == paint for LTR,
    /// RTL, and mixed-bidi lines alike. (Within one line, BOTH bidi
    /// segments shift per the line's base direction because emission
    /// order is line-wide visual order; there is no per-segment
    /// residual.)
    ///
    /// Glyphs are grouped into clusters by their source `start` byte —
    /// combining marks share their base's cluster and therefore its
    /// shift — and offsets accumulate in f32 (no per-glyph rounding) so
    /// sub-pixel tracking values stay exact until quad emission.
    ///
    /// Each line stands on the baseline of `face`, the style's primary
    /// face, whatever faces its glyphs are from; with none, where
    /// cosmic-text puts it, by the tallest glyphs on it.
    pub(crate) fn on_face(buffer: &TextBuffer, face: Option<LineFace>) -> Self {
        let letter_spacing = buffer.letter_spacing();
        let size = buffer.buffer().metrics().font_size;
        // A shape lives as long as its cache entry, so its run list is made
        // at its length: a list grown by `push` holds four runs from the
        // first, 96 bytes spare for a one-line text.
        let mut glyph_runs = Vec::with_capacity(buffer.buffer().layout_runs().count());
        let mut untracked_width: f32 = 0.0;
        let mut rtl = false;

        for run in buffer.buffer().layout_runs() {
            untracked_width = untracked_width.max(run.line_w);
            rtl |= run.rtl;
            let line_y = face.map_or(run.line_y, |face| {
                face.baseline(run.line_top, size, run.line_height)
            });
            let cluster_count = cluster_count(run.glyphs);
            let glyphs: Vec<PositionedGlyph> = cluster_indices(run.glyphs)
                .map(|(cluster, glyph)| {
                    // Visual cluster index, counted from the line's
                    // visual left edge (audit F1): RTL-base lines are
                    // emitted right-to-left, so their emission index
                    // counts from the visual RIGHT and must flip.
                    let visual_index = if run.rtl {
                        cluster_count - 1 - cluster
                    } else {
                        cluster
                    };
                    PositionedGlyph::from_layout_glyph_tracked(
                        glyph,
                        letter_spacing * visual_index as f32,
                        line_y,
                    )
                })
                .collect();

            glyph_runs.push(GlyphRun {
                glyphs,
                line_y,
                tag: 0,
            });
        }

        let fit = FitInfo {
            untracked_width,
            wrapped: glyph_runs.len() > buffer.buffer().lines.len(),
            rtl,
            truncated: buffer.truncated(),
            line_count: u32::try_from(glyph_runs.len()).unwrap_or(u32::MAX),
            off_pitch: false,
        };
        // The runs `last_baseline` counts: the first `max_lines`, or all
        // of them when it is 0.
        let displayed = match buffer.max_lines() {
            0 => fit.line_count,
            cap => cap.min(fit.line_count),
        };
        Self {
            first_extent: glyph_runs.first().and_then(GlyphRun::extent),
            first_baseline: glyph_runs.first().map(GlyphRun::line_y),
            last_baseline: (glyph_runs.iter().take(displayed as usize).next_back())
                .map(GlyphRun::line_y),
            glyph_runs,
            size: buffer.size(),
            displayed,
            ink: None,
            color_faces: false,
            fit,
        }
    }

    /// [`Self::on_face`] with each line where cosmic-text puts it.
    #[cfg(test)]
    pub(crate) fn from_buffer(buffer: &TextBuffer) -> Self {
        Self::on_face(buffer, None)
    }

    /// Whether this shape, made without a width, is exactly what shaping
    /// the same text in `style` at `width` would produce. `width` is the
    /// width cosmic-text would get (`WidthKey::shaping_width`), in whole
    /// device pixels.
    ///
    /// - Single-line text shapes unbounded at every width; only the
    ///   ellipsis search reads the width, and it keeps the text when its
    ///   measured width fits (`ellipsize_single_line`'s own test), or, for
    ///   a figure that takes the digit pitch, when its width on the pitch
    ///   fits: the shape's own width, since it took the pitch.
    /// - Otherwise the text must be left-to-right (right-to-left lines are
    ///   anchored at the width) and its widest line must fit: cosmic-text
    ///   adds word widths in the order it measured `line_w`, so a line
    ///   whose width is at most `width` lays out the same at `width`.
    /// - Multi-line ellipsis text must also stay within `max_lines`, the
    ///   ellipsis search's test.
    pub(crate) fn fits(&self, style: &TextStyle, width: Option<f32>) -> bool {
        let Some(width) = width else {
            return true;
        };
        if self.fit.truncated {
            return false;
        }
        if style.shape.max_lines == 1 {
            return style.shape.overflow != TextOverflow::Ellipsis
                || (width > 0.0 && self.size.width <= width);
        }
        if self.fit.rtl || self.fit.untracked_width > width {
            return false;
        }
        !crate::text_key::ellipsis_truncates(style)
            || (width > 0.0 && self.fit.line_count <= style.shape.max_lines)
    }

    /// The narrowest whole width, in device pixels, at which this shape
    /// [`Self::fits`] in `style`, every wider whole width fitting too, or
    /// `None` when it fits at none: [`Self::fits`] at a whole width `px`
    /// up to [`MAX_EXACT_PX`](crate::MAX_EXACT_PX), the widest a key
    /// holds, is `px >=` it. A shape wider than that, or a width that is
    /// not a number, fits no such width. A shape cache keeps it beside the
    /// entry, to turn away a request this shape does not fit without
    /// reading the shape.
    pub(crate) fn min_fit_px(&self, style: &TextStyle) -> Option<u32> {
        // A width is at most a whole `px` exactly when its ceiling is.
        let from = |width: f32| (width <= crate::MAX_EXACT_PX as f32).then(|| width.ceil() as u32);
        if self.fit.truncated {
            return None;
        }
        if style.shape.max_lines == 1 {
            return Some(if style.shape.overflow == TextOverflow::Ellipsis {
                from(self.size.width)?.max(1)
            } else {
                0
            });
        }
        if self.fit.rtl {
            return None;
        }
        let widest = from(self.fit.untracked_width)?;
        if !crate::text_key::ellipsis_truncates(style) {
            return Some(widest);
        }
        (self.fit.line_count <= style.shape.max_lines).then_some(widest.max(1))
    }

    /// Whether this shape, made at `width`, is the unbounded shape: the
    /// cache then stores it once, under `WidthKey::Unbounded`. Implies
    /// [`Self::fits`] at `width`, so the request that stored it finds it.
    /// A figure its width kept off the digit pitch is not: the unbounded
    /// shape takes the pitch.
    pub(crate) fn equals_unbounded_shape(&self, style: &TextStyle, width: Option<f32>) -> bool {
        (style.shape.max_lines == 1 || !self.fit.wrapped)
            && !self.fit.off_pitch
            && self.fits(style, width)
    }

    /// The glyph runs, one per laid-out line.
    #[must_use]
    pub fn glyph_runs(&self) -> &[GlyphRun] {
        &self.glyph_runs
    }

    /// The glyph runs that are shown: the first `max_lines` of them (all
    /// when the style's `max_lines` is 0), down to
    /// [`Self::last_baseline`]. Text wrapped past `max_lines` keeps its
    /// other runs in [`Self::glyph_runs`], outside the shape's size.
    #[must_use]
    pub fn displayed_runs(&self) -> &[GlyphRun] {
        &self.glyph_runs[..self.displayed as usize]
    }

    /// Each displayed run's [`GlyphRun::extent`], in the order of
    /// [`Self::displayed_runs`]: the first's kept since the shape was made
    /// (one line, the common case, walks nothing), the others walked.
    pub fn extents(&self) -> impl Iterator<Item = Option<[f32; 2]>> + '_ {
        let runs = self.displayed_runs();
        let first = runs.first().map(|_| self.first_extent);
        first
            .into_iter()
            .chain(runs.iter().skip(1).map(GlyphRun::extent))
    }

    /// The box the displayed glyphs' pixels lie in, as `[left, top, right,
    /// bottom]` in whole device pixels from the text's top-left (x right,
    /// y down, max exclusive; `left` and `top` may be negative): the union
    /// of each displayed glyph's raster box at its located position
    /// ([`GlyphRun::located`]), measured once per glyph key when the shape
    /// was made. Drawn at a whole-pixel origin, the pixels are inside this
    /// box plus the origin. `None` when no displayed glyph draws a pixel
    /// (empty text, blanks).
    ///
    /// The [`TextEngine`](crate::TextEngine) that made the shape measured
    /// it. Reading it is a field read: no glyph is measured here.
    #[must_use]
    pub const fn ink(&self) -> Option<[i32; 4]> {
        self.ink
    }

    /// Whether some displayed glyph ([`Self::displayed_runs`]) comes from a
    /// colour face (colour bitmaps or colour outlines), so its raster may
    /// be RGBA: a text verb draws such a shape on the renderer's colour
    /// glyph pipeline, any other on the plain one. A glyph on a line
    /// `max_lines` hides does not count. Set by the engine that made the
    /// shape; a field read.
    #[must_use]
    pub const fn has_color_faces(&self) -> bool {
        self.color_faces
    }

    /// The laid-out size, letter spacing included.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// The first baseline from the top; `None` for no line.
    #[must_use]
    pub const fn first_baseline(&self) -> Option<f32> {
        self.first_baseline
    }

    /// The last displayed baseline from the top (capped at `max_lines`).
    #[must_use]
    pub const fn last_baseline(&self) -> Option<f32> {
        self.last_baseline
    }

    /// Get the width of the shaped text.
    pub fn width(&self) -> f32 {
        self.size.width
    }

    /// Get the height of the shaped text.
    pub fn height(&self) -> f32 {
        self.size.height
    }

    /// Check if this shaped text is empty (no glyphs).
    pub fn is_empty(&self) -> bool {
        self.glyph_runs.is_empty() || self.glyph_runs.iter().all(|run| run.glyphs.is_empty())
    }

    /// Caret x offsets (in device pixels) and UTF-8 byte offsets of `text` at
    /// each extended grapheme boundary, start and end included, read from this
    /// shape without re-shaping.
    ///
    /// Runs in a single linear pass over `text` and the first line's glyphs
    /// for left-to-right lines. `stops` and `bytes` are cleared and populated
    /// in lockstep (reusing existing capacity); `bytes` increases strictly
    /// from `0` to `text.len()`. Allocates only if `stops`/`bytes` must grow
    /// or `text` holds an unsplit paragraph separator.
    pub fn caret_stops(&self, text: &str, stops: &mut Vec<f32>, bytes: &mut Vec<u32>) {
        stops.clear();
        bytes.clear();
        let guarded = crate::separators::guard_paragraph_separators(text, true);
        let glyphs = self
            .glyph_runs
            .first()
            .map_or(&[][..], |run| run.glyphs.as_slice());
        crate::text_buffer::push_caret_stops_slice(glyphs, &guarded, text, stops, Some(bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::FontSystem as CosmicFontSystem;

    /// A shape's lists hold no spare room: its runs, one a line, and each
    /// run's glyphs are made at their length, for one line and for several.
    #[test]
    fn a_shape_holds_its_runs_and_glyphs_at_their_length() {
        let mut fonts = crate::library::tests::tuffy().font_system();
        for (text, lines) in [
            ("A123", 1),
            ("one\ntwo", 2),
            ("one\ntwo\nthree", 3),
            ("a\nb\nc\nd\ne", 5),
        ] {
            let shaped = ShapedText::from_buffer(&TextBuffer::new(
                &mut fonts,
                text,
                &TextStyle::default(),
                None,
            ));
            assert_eq!(shaped.glyph_runs.len(), lines, "{text:?}: a run a line");
            assert_eq!(
                shaped.glyph_runs.capacity(),
                lines,
                "{text:?}: the run list holds no spare room"
            );
            for run in &shaped.glyph_runs {
                assert_eq!(
                    run.glyphs.capacity(),
                    run.glyphs.len(),
                    "{text:?}: a run's glyph list holds no spare room"
                );
            }
        }
    }

    /// A snapped glyph sits on its pen's nearest whole pixel with x bin 0,
    /// for pens left and right of the origin, at sizes whose ems are not
    /// whole pixels, with and without a drawing offset; its x and advance
    /// stay, so carets and hit tests do not move.
    #[test]
    fn a_snapped_glyph_sits_on_the_nearest_whole_pixel() {
        let mut fonts = crate::library::tests::tuffy().font_system();
        let mut checked = 0;
        for size in [9.5_f32, 13.0, 13.3, 26.5, 61.0] {
            let buffer = TextBuffer::new(
                &mut fonts,
                "AV.A",
                &TextStyle::default().font_size(size),
                None,
            );
            let shaped = ShapedText::from_buffer(&buffer);
            for (run, cosmic_run) in shaped.glyph_runs.iter().zip(buffer.buffer().layout_runs()) {
                for cosmic in cosmic_run.glyphs {
                    for step in 0..200 {
                        let mut cosmic = cosmic.clone();
                        let track = step as f32 * 0.137 - 13.0;
                        cosmic.x_offset = (step % 5) as f32 * 0.011 - 0.02;
                        let mut moved =
                            PositionedGlyph::from_layout_glyph_tracked(&cosmic, track, run.line_y);
                        let (x, w) = (moved.x(), moved.w());
                        let pen = cosmic.font_size.mul_add(cosmic.x_offset, x);
                        moved.snap_to_pixel(&cosmic, run.line_y, run.tag);
                        let (key, at) = moved.place();
                        assert_eq!(
                            (key.x_bin(), at[0]),
                            (0, pen.round() as i32),
                            "{size} px, pen {pen}"
                        );
                        // Matches direct cosmic-text physical placement with snapped x_offset.
                        let mut expected = cosmic.clone();
                        expected.x = x;
                        expected.x_offset = (pen.round() - x) / cosmic.font_size;
                        let phys = expected.physical((0.0, run.line_y), 1.0);
                        assert_eq!(
                            moved.place(),
                            (
                                GlyphKey::of(run.tag, moved.face(), &phys.cache_key),
                                [phys.x, phys.y],
                            ),
                            "{size} px, pen {pen}: kept"
                        );
                        assert_eq!((moved.x(), moved.w()), (x, w));
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked >= 5 * 4 * 200, "{checked}");
    }

    /// At a subnormal size the snap's quotient overflows (a 0.3 px move
    /// over 1e-40 px is past `f32::MAX`): the glyph keeps its drawing
    /// offset, finite, and still locates. A pen or an offset that is not
    /// finite, at a normal size, keeps its offset too.
    #[test]
    fn a_subnormal_size_keeps_its_offset() {
        let mut fonts = crate::library::tests::tuffy().font_system();
        let buffer = TextBuffer::new(&mut fonts, "A", &TextStyle::default(), None);
        let shaped = ShapedText::from_buffer(&buffer);
        let run = &shaped.glyph_runs[0];
        let base_cosmic = &buffer.buffer().layout_runs().next().unwrap().glyphs[0];
        for size in [1e-40_f32, -1e-40, f32::from_bits(1)] {
            for x in [0.3_f32, -0.7, 12.6] {
                let mut cosmic = base_cosmic.clone();
                cosmic.font_size = size;
                cosmic.x = x;
                cosmic.x_offset = 0.0;
                let mut moved =
                    PositionedGlyph::from_layout_glyph_tracked(&cosmic, 0.0, run.line_y);
                let before = moved.place();
                moved.snap_to_pixel(&cosmic, run.line_y, run.tag);
                assert_eq!(moved.place(), before, "{size} px at {x}");
                assert_eq!(moved.place().1[0], x.floor() as i32, "{size} px at {x}");
            }
        }
        for (x, offset) in [
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (0.3, f32::NAN),
            (0.3, f32::NEG_INFINITY),
        ] {
            let mut cosmic = base_cosmic.clone();
            cosmic.font_size = 13.0;
            cosmic.x = x;
            cosmic.x_offset = offset;
            let mut moved = run.glyphs[0];
            moved.x = x;
            let before = moved.place();
            moved.snap_to_pixel(&cosmic, run.line_y, run.tag);
            assert_eq!(moved.place(), before, "at {x}, offset {offset}");
        }
    }

    /// A shape wider than [`crate::MAX_EXACT_PX`] fits no width a key
    /// holds, as [`ShapedText::fits`] says at that widest one. A width that
    /// is not a number (no shape has one) is served at none.
    #[test]
    fn a_shape_wider_than_a_key_fits_no_keyed_width() {
        let mut fonts = crate::library::tests::tuffy().font_system();
        let widest = crate::MAX_EXACT_PX as f32;
        for style in [
            TextStyle::default(),
            TextStyle::default()
                .max_lines(1)
                .overflow(TextOverflow::Ellipsis),
        ] {
            let shaped =
                ShapedText::from_buffer(&TextBuffer::new(&mut fonts, "wide", &style, None));
            for width in [widest + 2.0, 2.0e7, f32::INFINITY, f32::NAN] {
                let mut wide = shaped.clone();
                wide.size.width = width;
                wide.fit.untracked_width = width;
                assert!(
                    width.is_nan() || !wide.fits(&style, Some(widest)),
                    "anchor: {width} in {style:?}"
                );
                assert_eq!(wide.min_fit_px(&style), None, "{width} in {style:?}");
            }
        }
    }

    /// [`ShapedText::min_fit_px`] is where [`ShapedText::fits`] turns true
    /// and stays true, at every whole width from 0 to past the shape's
    /// widths, for unbounded shapes of one line and several, whole and
    /// cut, wrapping and not, tracked, right-to-left and empty.
    #[test]
    fn a_shape_fits_from_its_min_fit_px() {
        let mut fonts = crate::library::tests::tuffy().font_system();
        let styles = [
            TextStyle::default(),
            TextStyle::default().single_line(),
            TextStyle::default()
                .max_lines(1)
                .overflow(TextOverflow::Visible),
            TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Visible),
            TextStyle::default().overflow(TextOverflow::Visible),
            TextStyle::default()
                .letter_spacing(1.5)
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            TextStyle::default().letter_spacing(-0.5).single_line(),
        ];
        let texts = [
            "TEMP 187.42 +1.3%",
            "one\ntwo\nthree",
            "short\nlines",
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd} 42",
            "",
        ];
        let (mut never, mut from_zero, mut from_width) = (0, 0, 0);
        for style in &styles {
            for text in texts {
                let shaped =
                    ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, style, None));
                let min = shaped.min_fit_px(style);
                let past = shaped.size.width.max(shaped.fit.untracked_width).ceil() as u32 + 3;
                for px in 0..=past {
                    assert_eq!(
                        shaped.fits(style, Some(px as f32)),
                        min.is_some_and(|min| px >= min),
                        "{text:?} in {style:?} at {px} px (min fit {min:?})"
                    );
                }
                match min {
                    None => never += 1,
                    Some(0) => from_zero += 1,
                    Some(_) => from_width += 1,
                }
            }
        }
        assert!(
            never > 0 && from_zero > 0 && from_width > 10,
            "anchor: every kind ({never} never, {from_zero} from 0 px, {from_width} from a width)"
        );
    }

    /// Collect `(x, start)` for every glyph of every run in shaped text.
    fn glyph_x_and_cluster_starts(shaped: &ShapedText) -> Vec<(f32, usize)> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .map(|glyph| (glyph.x(), glyph.start()))
            .collect()
    }

    #[test]
    fn from_buffer_advances_each_cluster_by_letter_spacing() {
        let mut fonts = CosmicFontSystem::new();
        let spacing = 2.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle::default().letter_spacing(spacing);
        let text = "AVAX";

        let untracked =
            ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, &untracked_style, None));
        let tracked =
            ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, &tracked_style, None));

        let base = glyph_x_and_cluster_starts(&untracked);
        let spaced = glyph_x_and_cluster_starts(&tracked);
        assert_eq!(base.len(), spaced.len(), "same glyph count both ways");
        assert!(base.len() >= 2, "need at least two glyphs to observe gaps");

        // Re-derive the expected cluster index per glyph: a cluster is a
        // maximal run of consecutive glyphs sharing the same `start`.
        let mut cluster = 0usize;
        for (i, ((base_x, base_start), (spaced_x, spaced_start))) in
            base.iter().zip(spaced.iter()).enumerate()
        {
            assert_eq!(base_start, spaced_start, "glyph {i} cluster start");
            if i > 0 && base[i - 1].1 != *base_start {
                cluster += 1;
            }
            let expected = base_x + spacing * cluster as f32;
            assert!(
                (spaced_x - expected).abs() < 0.001,
                "glyph {i}: expected x {expected} (= {base_x} + {spacing} x cluster {cluster}), got {spaced_x}"
            );
        }
        assert!(cluster > 0, "test string must span multiple clusters");
    }

    #[test]
    fn from_buffer_does_not_split_combining_mark_clusters() {
        let mut fonts = CosmicFontSystem::new();
        let spacing = 3.0_f32;
        let tracked_style = TextStyle::default().letter_spacing(spacing);
        let untracked_style = TextStyle::default();
        // Two grapheme clusters; the combining mark shares the first.
        let text = "e\u{301}b";

        let untracked =
            ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, &untracked_style, None));
        let tracked =
            ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, &tracked_style, None));

        let base = glyph_x_and_cluster_starts(&untracked);
        let spaced = glyph_x_and_cluster_starts(&tracked);
        assert_eq!(base.len(), spaced.len());

        // Every glyph in the FIRST cluster keeps its untracked x (offset
        // 0 x spacing); the final cluster ("b") shifts by exactly one
        // spacing unit.
        let first_start = base[0].1;
        for (i, ((base_x, start), (spaced_x, _))) in base.iter().zip(spaced.iter()).enumerate() {
            let expected = if *start == first_start {
                *base_x
            } else {
                base_x + spacing
            };
            assert!(
                (spaced_x - expected).abs() < 0.001,
                "glyph {i}: expected {expected}, got {spaced_x}"
            );
        }
    }

    #[test]
    fn from_buffer_matches_buffer_size() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default().letter_spacing(1.5);
        let buffer = TextBuffer::new(&mut fonts, "Tracked Width", &style, None);
        let shaped = ShapedText::from_buffer(&buffer);
        assert_eq!(shaped.size, buffer.size());
    }

    /// Collect `(x, w)` for every glyph of every run in shaped text.
    fn glyph_extents(shaped: &ShapedText) -> Vec<(f32, f32)> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .map(|glyph| (glyph.x(), glyph.w()))
            .collect()
    }

    /// Reduce per-glyph `(x, start)` pairs to one representative `x` per
    /// cluster (the first glyph of each maximal same-`start` group), in
    /// the glyphs' stored order.
    fn cluster_representative_xs(glyphs: &[(f32, usize)]) -> Vec<f32> {
        let mut representatives = Vec::new();
        let mut previous_start: Option<usize> = None;
        for &(x, start) in glyphs {
            if previous_start != Some(start) {
                representatives.push(x);
                previous_start = Some(start);
            }
        }
        representatives
    }

    /// F1 (RTL): cosmic-text emits RTL-base lines right-to-left — the
    /// first stored cluster is the visually RIGHTMOST and x DECREASES
    /// along the vec. Tracking must widen every visually-adjacent
    /// cluster gap by exactly `letter_spacing`, anchored at the line's
    /// visual LEFT edge (x = 0), exactly as LTR tracking anchors left
    /// and grows rightward. Indexing clusters by stored order shifted
    /// visually-LEFTWARD clusters further RIGHT — compressing and
    /// scrambling RTL text.
    #[test]
    fn from_buffer_tracks_rtl_clusters_in_their_visual_direction() {
        let mut fonts = CosmicFontSystem::new();
        let spacing = 2.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle::default().letter_spacing(spacing);
        // Hebrew "shalom" — pure RTL, four single-glyph letter clusters.
        let text = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";

        let untracked_buffer = TextBuffer::new(&mut fonts, text, &untracked_style, None);
        let tracked_buffer = TextBuffer::new(&mut fonts, text, &tracked_style, None);
        let untracked = ShapedText::from_buffer(&untracked_buffer);
        let tracked = ShapedText::from_buffer(&tracked_buffer);

        let base = cluster_representative_xs(&glyph_x_and_cluster_starts(&untracked));
        let spaced = cluster_representative_xs(&glyph_x_and_cluster_starts(&tracked));
        assert_eq!(base.len(), spaced.len(), "same cluster count both ways");
        let clusters = base.len();
        assert!(clusters >= 3, "need several clusters to observe gaps");

        // Visual order must be preserved: x strictly decreasing along
        // the stored (right-to-left) order, tracked and untracked alike.
        assert!(
            base.windows(2).all(|pair| pair[0] > pair[1]),
            "untracked RTL clusters must walk right-to-left: {base:?}"
        );
        assert!(
            spaced.windows(2).all(|pair| pair[0] > pair[1]),
            "tracked RTL clusters must stay right-to-left, got {spaced:?}"
        );

        // Each visually-adjacent pair's gap grows by exactly `spacing`.
        for k in 0..clusters - 1 {
            let base_gap = base[k] - base[k + 1];
            let tracked_gap = spaced[k] - spaced[k + 1];
            assert!(
                (tracked_gap - base_gap - spacing).abs() < 0.001,
                "gap {k}: expected to widen by {spacing}, went {base_gap} -> {tracked_gap}"
            );
        }

        // The visually-leftmost cluster anchors the line: unshifted.
        assert!(
            (spaced[clusters - 1] - base[clusters - 1]).abs() < 0.001,
            "leftmost cluster must stay anchored, moved {} -> {}",
            base[clusters - 1],
            spaced[clusters - 1]
        );

        // Measured width widens by spacing x (clusters - 1), exactly as
        // for LTR (direction-independent).
        let width_delta = tracked_buffer.width() - untracked_buffer.width();
        let expected = spacing * (clusters - 1) as f32;
        assert!(
            (width_delta - expected).abs() < 0.001,
            "expected +{expected}px measured widening, got {width_delta}"
        );

        // Painted glyphs stay inside [0, measured_width].
        for (i, &(x, w)) in glyph_extents(&tracked).iter().enumerate() {
            assert!(
                x >= -0.01 && x + w <= tracked_buffer.width() + 0.01,
                "tracked glyph {i} spans [{x}, {}], outside [0, {}]",
                x + w,
                tracked_buffer.width()
            );
        }
    }

    /// F1 (mixed bidi): an RTL-base line with an embedded LTR segment
    /// ("abc" island). The stored glyph order walks the WHOLE line
    /// visually right-to-left, so the line-level visual indexing must
    /// hold across both segments: every visually-adjacent cluster gap
    /// widens by exactly `letter_spacing` — inside the RTL segment,
    /// inside the LTR island, and across the boundary — and the painted
    /// extent matches the measured width.
    #[test]
    fn from_buffer_tracks_mixed_bidi_segments_outward() {
        let mut fonts = CosmicFontSystem::new();
        let spacing = 3.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle::default().letter_spacing(spacing);
        // First-strong character is Hebrew, so the paragraph base
        // direction is RTL; "abc" forms an embedded LTR island.
        let text = "\u{5d0}\u{5d1}\u{5d2} abc";

        let untracked_buffer = TextBuffer::new(&mut fonts, text, &untracked_style, None);
        let tracked_buffer = TextBuffer::new(&mut fonts, text, &tracked_style, None);

        // Sanity: one line carrying BOTH directions.
        let runs: Vec<_> = untracked_buffer.buffer().layout_runs().collect();
        assert_eq!(runs.len(), 1, "single unconstrained line expected");
        assert!(
            runs[0].glyphs.iter().any(|glyph| glyph.level.is_rtl())
                && runs[0].glyphs.iter().any(|glyph| !glyph.level.is_rtl()),
            "test line must contain both RTL and LTR glyphs"
        );

        let untracked = ShapedText::from_buffer(&untracked_buffer);
        let tracked = ShapedText::from_buffer(&tracked_buffer);

        let base = cluster_representative_xs(&glyph_x_and_cluster_starts(&untracked));
        let spaced = cluster_representative_xs(&glyph_x_and_cluster_starts(&tracked));
        assert_eq!(base.len(), spaced.len());
        let clusters = base.len();
        assert!(clusters >= 5, "expected several clusters across segments");

        // RTL-base line: stored order is visual right-to-left for BOTH
        // segments; every adjacent gap must widen by exactly `spacing`.
        for k in 0..clusters - 1 {
            let base_gap = base[k] - base[k + 1];
            let tracked_gap = spaced[k] - spaced[k + 1];
            assert!(
                base_gap > 0.0,
                "untracked clusters must walk right-to-left at {k}: {base:?}"
            );
            assert!(
                (tracked_gap - base_gap - spacing).abs() < 0.001,
                "gap {k}: expected to widen by {spacing}, went {base_gap} -> {tracked_gap}"
            );
        }

        // Total measured width matches the painted extent: glyphs span
        // [0, max_right] and the public width is its ceil.
        let extents = glyph_extents(&tracked);
        let min_x = extents.iter().map(|&(x, _)| x).fold(f32::MAX, f32::min);
        let max_right = extents.iter().map(|&(x, w)| x + w).fold(0.0_f32, f32::max);
        let measured = tracked_buffer.width();
        assert!(min_x >= -0.01, "painted text must not escape left: {min_x}");
        assert!(
            max_right <= measured + 0.01 && measured - max_right < 1.01,
            "measured {measured} must equal the painted extent {max_right} (mod ceil)"
        );
    }

    #[test]
    fn test_shaped_text_is_empty() {
        let empty = ShapedText {
            glyph_runs: vec![],
            size: Size::new(0.0, 0.0),
            first_baseline: None,
            last_baseline: None,
            displayed: 0,
            ink: None,
            color_faces: false,
            fit: FitInfo::default(),
            first_extent: None,
        };
        assert!(empty.is_empty());

        let empty_runs = ShapedText {
            glyph_runs: vec![GlyphRun {
                glyphs: vec![],
                line_y: 14.0,
                tag: 0,
            }],
            size: Size::new(0.0, 20.0),
            first_baseline: None,
            last_baseline: None,
            displayed: 0,
            ink: None,
            color_faces: false,
            fit: FitInfo::default(),
            first_extent: None,
        };
        assert!(empty_runs.is_empty());

        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "A", &style, None);
        let run = buffer
            .buffer()
            .layout_runs()
            .next()
            .expect("text should produce a layout run");
        let glyph = run.glyphs.first().expect("text should produce a glyph");

        let non_empty = ShapedText {
            glyph_runs: vec![GlyphRun {
                glyphs: vec![PositionedGlyph::from_layout_glyph_tracked(glyph, 0.0, 14.0)],
                line_y: 14.0,
                tag: 0,
            }],
            size: Size::new(10.0, 20.0),
            first_baseline: None,
            last_baseline: None,
            displayed: 0,
            ink: None,
            color_faces: false,
            fit: FitInfo::default(),
            first_extent: None,
        };
        assert!(!non_empty.is_empty());
    }

    #[test]
    fn positioned_glyph_cache_key_uses_final_physical_base_position() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        let buffer = TextBuffer::new(&mut fonts, "A", &style, None);
        let run = buffer
            .buffer()
            .layout_runs()
            .next()
            .expect("text should produce a layout run");
        let cosmic = run.glyphs.first().expect("text should produce a glyph");
        let origin = PositionedGlyph::from_layout_glyph_tracked(cosmic, 0.0, run.line_y);
        let shifted = PositionedGlyph::from_layout_glyph_tracked(cosmic, 0.5, run.line_y);

        assert_ne!(origin.place().0, shifted.place().0);
    }

    #[test]
    fn fit_facts_record_width_wrap_direction_lines_and_truncation() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();

        let plain =
            ShapedText::from_buffer(&TextBuffer::new(&mut fonts, "fits here", &style, None));
        assert!(!plain.fit.wrapped && !plain.fit.rtl && !plain.fit.truncated);
        assert_eq!(plain.fit.line_count, 1);
        assert!(plain.fit.untracked_width > 0.0);
        assert!(plain.fit.untracked_width <= plain.size.width);

        let wrapped = ShapedText::from_buffer(&TextBuffer::new(
            &mut fonts,
            "the quick brown fox jumps",
            &style,
            Some(40.0),
        ));
        assert!(wrapped.fit.wrapped);
        assert!(wrapped.fit.line_count > 1);

        let two_lines = ShapedText::from_buffer(&TextBuffer::new(&mut fonts, "a\nb", &style, None));
        assert!(!two_lines.fit.wrapped, "a source line break is not a wrap");
        assert_eq!(two_lines.fit.line_count, 2);

        let rtl = ShapedText::from_buffer(&TextBuffer::new(
            &mut fonts,
            "\u{05E9}\u{05DC}\u{05D5}\u{05DD}",
            &style,
            None,
        ));
        assert!(rtl.fit.rtl);

        let truncated = ShapedText::from_buffer(&TextBuffer::new(
            &mut fonts,
            "a label far too long for thirty pixels",
            &TextStyle::default().single_line(),
            Some(30.0),
        ));
        assert!(truncated.fit.truncated);
    }

    #[test]
    fn shaped_text_carries_the_buffers_size_and_baselines() {
        let mut fonts = CosmicFontSystem::new();
        let style = TextStyle::default();
        for text in ["one", "one\ntwo", "a long line that wraps at sixty pixels"] {
            let buffer = TextBuffer::new(&mut fonts, text, &style, Some(60.0));
            let shaped = ShapedText::from_buffer(&buffer);
            assert_eq!(shaped.first_baseline, buffer.first_baseline(), "{text}");
            assert_eq!(shaped.last_baseline, buffer.last_baseline(), "{text}");
            assert_eq!(shaped.size(), buffer.size(), "{text}");
        }
    }

    #[test]
    fn shaped_text_caret_stops_matches_buffer_and_returns_exact_byte_offsets() {
        let mut fonts = CosmicFontSystem::new();
        let plain = TextStyle::default().max_lines(1);
        let tracked = TextStyle::default().max_lines(1).letter_spacing(0.75);
        let long_latin = "café über ß fi fl ".repeat(120);

        for (text, style, expected_bytes) in [
            ("", &plain, Some(vec![0u32])),
            ("abc", &plain, Some(vec![0, 1, 2, 3])),
            ("café", &plain, Some(vec![0, 1, 2, 3, 5])),
            ("e\u{301}b", &plain, Some(vec![0, 3, 4])),
            ("caret 12", &tracked, Some(vec![0, 1, 2, 3, 4, 5, 6, 7, 8])),
            ("ab\u{2029}cd", &plain, Some(vec![0, 1, 2, 5, 6, 7])),
            ("\u{05E9}\u{05DC}\u{05D5}\u{05DD}", &plain, None),
            (long_latin.as_str(), &plain, None),
        ] {
            let buffer = TextBuffer::new(&mut fonts, text, style, None);
            let shaped = ShapedText::from_buffer(&buffer);
            // Reference: brute-force `push_caret_stops` + `caret_x_in_line`
            // directly on the buffer's cosmic `LayoutGlyph`s (with the same
            // per-cluster letter spacing shift), independent of
            // `PositionedGlyph`'s packed fields.
            let guarded = crate::separators::guard_paragraph_separators(text, true);
            let cosmic_spans: Vec<crate::text_buffer::GlyphSpan> = buffer
                .buffer()
                .layout_runs()
                .next()
                .map_or_else(Vec::new, |run| {
                    let count = cluster_count(run.glyphs);
                    let spacing = buffer.letter_spacing();
                    cluster_indices(run.glyphs)
                        .map(|(cluster, glyph)| {
                            let visual = if run.rtl {
                                count - 1 - cluster
                            } else {
                                cluster
                            };
                            let mut span = crate::text_buffer::GlyphSpan::of_cosmic(glyph);
                            span.x += spacing * visual as f32;
                            span
                        })
                        .collect()
                });
            let mut expected = Vec::new();
            crate::text_buffer::push_caret_stops(text, &mut expected, |byte_index| {
                crate::text_buffer::caret_x_in_line(
                    cosmic_spans.iter().copied(),
                    &guarded,
                    byte_index,
                )
            });
            let mut stops = Vec::new();
            let mut bytes = Vec::new();
            shaped.caret_stops(text, &mut stops, &mut bytes);
            assert_eq!(stops, expected, "{text:?}");
            assert_eq!(bytes.len(), stops.len(), "{text:?}");
            assert_eq!(bytes[0], 0);
            assert_eq!(*bytes.last().unwrap() as usize, text.len());
            assert!(bytes.windows(2).all(|w| w[0] < w[1]), "{text:?}");
            if let Some(exp) = expected_bytes {
                assert_eq!(bytes, exp, "{text:?}");
            }
        }

        // Mismatched shape: first cluster ends inside caller's `é`.
        let other = ShapedText::from_buffer(&TextBuffer::new(&mut fonts, "\u{e9}a", &plain, None));
        let mut stops = Vec::new();
        let mut bytes = Vec::new();
        other.caret_stops("a\u{e9}b", &mut stops, &mut bytes);
        assert_eq!(bytes, vec![0, 1, 3, 4]);
        assert_eq!(stops.len(), 4);
        assert_eq!(stops[1], stops[0]);
        assert!(stops[2] > stops[1]);
    }

    /// Compact 40-byte `PositionedGlyph` preserves RTL/start/end, tracked
    /// coordinates, `extent()`, `caret_stops()`, and rewritten weight across
    /// both `snap_to_pixel` and `snap_to_pitch`.
    #[test]
    fn compact_glyph_round_trips_bidi_tracking_and_snaps() {
        let mut fonts = CosmicFontSystem::new();
        for (text, style) in [
            ("Hello 123", TextStyle::default().font_size(13.3)),
            (
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd} abc",
                TextStyle::default().font_size(13.3).letter_spacing(0.75),
            ),
        ] {
            let buffer = TextBuffer::new(&mut fonts, text, &style, None);
            let shaped = ShapedText::from_buffer(&buffer);
            let spacing = buffer.letter_spacing();
            for (run, cosmic_run) in shaped.glyph_runs.iter().zip(buffer.buffer().layout_runs()) {
                let count = cluster_count(cosmic_run.glyphs);
                for (glyph, (cluster, cosmic)) in
                    run.glyphs.iter().zip(cluster_indices(cosmic_run.glyphs))
                {
                    let visual = if cosmic_run.rtl {
                        count - 1 - cluster
                    } else {
                        cluster
                    };
                    let want_x = cosmic.x + spacing * visual as f32;
                    assert_eq!(glyph.x().to_bits(), want_x.to_bits());
                    assert_eq!(glyph.w().to_bits(), cosmic.w.to_bits());
                    assert_eq!(glyph.start(), cosmic.start);
                    assert_eq!(glyph.end(), cosmic.end);
                    assert_eq!(glyph.is_rtl(), cosmic.level.is_rtl());
                    // `snap_to_pixel` preserves rewritten weight and tracked x.
                    let mut snapped = *glyph;
                    snapped.set_face(7, 3);
                    snapped.set_weight(fontdb::Weight(400));
                    snapped.snap_to_pixel(cosmic, run.line_y, 7);
                    assert_eq!(snapped.place().0.weight(), 400);
                    assert_eq!(snapped.place().0.x_bin(), 0);
                    // `snap_to_pitch` preserves rewritten weight and updates place.
                    let mut pitched = *glyph;
                    pitched.set_face(7, 3);
                    pitched.set_weight(fontdb::Weight(600));
                    let new_x = want_x + 1.5;
                    let new_w = cosmic.w.round().max(1.0);
                    pitched.snap_to_pitch(cosmic, new_x, new_w, run.line_y, 7);
                    assert_eq!(pitched.x().to_bits(), new_x.to_bits());
                    assert_eq!(pitched.w().to_bits(), new_w.to_bits());
                    assert_eq!(pitched.place().0.weight(), 600);
                    let mut ref_g = cosmic.clone();
                    ref_g.x = new_x;
                    ref_g.w = new_w;
                    ref_g.font_weight = fontdb::Weight(600);
                    let phys = ref_g.physical((0.0, run.line_y), 1.0);
                    assert_eq!(
                        pitched.place(),
                        (GlyphKey::of(7, 3, &phys.cache_key), [phys.x, phys.y])
                    );
                }
            }
        }
    }
}
