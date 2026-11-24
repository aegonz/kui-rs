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

use kui_text::{
    ALPHABET, DeclaredStyles, FontLibrary, GlyphKey, GlyphPlace, GlyphRasterizer, NumericFace,
    PrewarmReport, RasterImage, StyleId, TextEngine, TextShaping, TextStyle,
};

use super::{Config, Lease, MeasureCx, PaintCx, Phases};
use crate::layout::Size;
use crate::numeric::MAX_NUM_BYTES;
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

/// Cached measured raster ink envelope for one numeric `(StyleId, scale)` pair.
#[derive(Clone, Copy)]
struct NumericInkEntry {
    style: StyleId,
    scale_bits: u32,
    envelope: Option<[i32; 4]>,
}

/// Cap on cached `(StyleId, scale)` numeric ink envelopes per window so
/// repeated scale transitions never grow unboundedly.
const MAX_NUMERIC_INK_ENTRIES: usize = 64;

/// Scale threshold below which numeric glyphs snap to whole-pixel pitch
/// (matching F-305's hinting cutoff: hinted 1x/1.25x up to 24 device px).
const SNAP_PITCH_BELOW_SCALE: f32 = 1.5;

/// Device-pixel font-size ceiling for 1x integer digit pitch (matching F-305).
const SNAP_PITCH_MAX_PX: f32 = 24.0;

/// A window's text engine, its per-window glyph slot cache, reusable format
/// scratch, cached numeric ink envelopes, and what preparing the engine cost.
pub(crate) struct WindowText {
    pub(crate) engine: TextEngine,
    pub(crate) slots: LocalSlots,
    pub(crate) scratch: String,
    fonts: Arc<FontLibrary>,
    numeric_ink: Vec<NumericInkEntry>,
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
            fonts: Arc::clone(&config.fonts),
            numeric_ink: Vec::new(),
            prewarm,
        }
    }

    /// The engine, for Measure's text verbs.
    pub(super) const fn engine_mut(&mut self) -> &mut TextEngine {
        &mut self.engine
    }

    /// Start a frame for the engine's shape cache
    /// ([`TextEngine::begin_frame`]).
    pub(super) fn begin_frame(&mut self) {
        self.engine.begin_frame();
    }

    /// Measured raster ink envelope `[left, top, right, bottom]` relative to a
    /// glyph's `(gx, gy)` across every accepted character of `table` and all
    /// four x subpixel bins at `(device_size, scale)`.
    ///
    /// Cached per `(style, scale)`: warm frames scan a tiny slice (0 allocs,
    /// 0 locks, 0 atomics, 0 hashes) and keep `bounds` invariant across
    /// equal-width digit changes (`same_shape`).
    #[inline]
    pub(super) fn numeric_ink_envelope(
        &mut self,
        style: StyleId,
        table: &NumericFace,
        device_size: f32,
        scale: f32,
    ) -> Option<[i32; 4]> {
        let scale_bits = scale.to_bits();
        if let Some(entry) = self
            .numeric_ink
            .iter()
            .find(|entry| entry.style == style && entry.scale_bits == scale_bits)
        {
            return entry.envelope;
        }
        self.measure_and_cache_numeric_ink(style, table, device_size, scale)
    }

    #[cold]
    #[inline(never)]
    fn measure_and_cache_numeric_ink(
        &mut self,
        style: StyleId,
        table: &NumericFace,
        device_size: f32,
        scale: f32,
    ) -> Option<[i32; 4]> {
        let envelope = measure_numeric_ink_envelope(&self.fonts, table, device_size, scale);
        if self.numeric_ink.len() >= MAX_NUMERIC_INK_ENTRIES {
            self.numeric_ink.clear();
        }
        self.numeric_ink.push(NumericInkEntry {
            style,
            scale_bits: scale.to_bits(),
            envelope,
        });
        envelope
    }
}

/// Measure the exact rasterized ink envelope `[left, top, right, bottom]`
/// across every accepted character of `table` and all four x subpixel bins.
fn measure_numeric_ink_envelope(
    fonts: &FontLibrary,
    table: &NumericFace,
    device_size: f32,
    scale: f32,
) -> Option<[i32; 4]> {
    let mut faces = fonts.raster_faces();
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();
    let mut placed = [GlyphPlace::default(); 1];
    let mut envelope: Option<[i32; 4]> = None;
    for byte in ALPHABET {
        if !table.accepts(byte) {
            continue;
        }
        if table.place(&[byte], device_size, &mut placed).is_none() {
            continue;
        }
        for bin in 0..4_u8 {
            let mut shifted = placed[0];
            shifted.x = f32::from(bin) * 0.25;
            let (key, _) = table.locate(&shifted, device_size, scale, 0.0);
            let Ok(true) = faces.rasterize(key, &mut raster, &mut img) else {
                continue;
            };
            let [w, h] = img.size();
            if w == 0 || h == 0 {
                continue;
            }
            let [off_x, off_y] = img.offset();
            let box_px = [
                off_x,
                off_y,
                off_x.saturating_add(i32::try_from(w).unwrap_or(i32::MAX)),
                off_y.saturating_add(i32::try_from(h).unwrap_or(i32::MAX)),
            ];
            envelope = Some(match envelope {
                None => box_px,
                Some(cur) => [
                    cur[0].min(box_px[0]),
                    cur[1].min(box_px[1]),
                    cur[2].max(box_px[2]),
                    cur[3].max(box_px[3]),
                ],
            });
        }
    }
    envelope
}

/// Whether numeric placement snaps advances to whole device pixels at
/// `(scale, device_size)` (1x/1.25x hinted regime up to 24 px, matching F-305).
#[inline]
pub(super) fn snaps_digit_pitch(scale: f32, device_size: f32) -> bool {
    scale < SNAP_PITCH_BELOW_SCALE && device_size <= SNAP_PITCH_MAX_PX
}

/// Metrics produced by [`place_numeric`].
#[derive(Clone, Copy)]
pub(super) struct PlacedNumeric {
    pub(super) len: usize,
    pub(super) width_px: f32,
    pub(super) height_px: f32,
    pub(super) line_y: f32,
    pub(super) device_size: f32,
}

/// Place `bytes` on `table` for `style` at `scale` into `out`, applying 1x
/// integer digit pitch when [`snaps_digit_pitch`] holds.
#[inline]
pub(super) fn place_numeric(
    table: &NumericFace,
    bytes: &[u8],
    style: &TextStyle,
    scale: f32,
    out: &mut [GlyphPlace; MAX_NUM_BYTES],
) -> Option<PlacedNumeric> {
    let device_size = style.font_size * scale;
    let right = table.place(bytes, device_size, out)?;
    let len = bytes.len();
    let right_px = if snaps_digit_pitch(scale, device_size) {
        let mut x = 0.0_f32;
        let mut max_right = 0.0_f32;
        for glyph in &mut out[..len] {
            let w = if glyph.w > 0.0 {
                glyph.w.round().max(1.0)
            } else {
                0.0
            };
            glyph.x = x;
            glyph.w = w;
            max_right = max_right.max(x + w);
            x += w;
        }
        max_right
    } else {
        right
    };
    let line_height_px = device_size * style.shape.line_height;
    let line_y = table.baseline(device_size, line_height_px);
    Some(PlacedNumeric {
        len,
        width_px: right_px.ceil(),
        height_px: line_height_px.ceil(),
        line_y,
        device_size,
    })
}

/// Look up `id`'s style and its landed numeric table (when eligible).
///
/// Returns `None` when `id` is past the engine's style table (already counted
/// in `TextEngine::unknown_styles`). Once an eligible style's table has
/// landed, `engine.numeric(id)` hits directly with zero atomic loads.
#[inline]
pub(super) fn resolve_numeric(
    engine: &mut TextEngine,
    id: StyleId,
) -> Option<(TextStyle, Option<NumericFace>)> {
    let style = *engine.text_style(id)?;
    let eligible = style.shape.shaping == TextShaping::Numeric
        && style.shape.max_lines == 1
        && style.shape.letter_spacing == 0.0;
    if !eligible {
        return Some((style, None));
    }
    if let Some(&table) = engine.numeric(id) {
        return Some((style, Some(table)));
    }
    engine.drain_numeric();
    Some((style, engine.numeric(id).copied()))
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
#[allow(clippy::inline_always)]
#[inline(always)]
pub(super) fn measure(
    engine: &mut TextEngine,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<TextSize> {
    if text.is_empty() {
        return measure_empty(engine, style, scale);
    }
    let shape = engine.shape(text, style, max_px, scale)?;
    let size = shape.size();
    let (width, height) = (size.width, size.height);
    let (first, last) = (shape.first_baseline(), shape.last_baseline());
    // Lines past `max_lines` are not drawn: only the shown ones count.
    let glyphless = shape
        .displayed_runs()
        .iter()
        .all(|run| run.located().len() == 0);
    if glyphless {
        return measure_glyphless(engine, style, scale, width, height, first, last);
    }
    // Glyphs are drawn on the baseline's whole pixel, truncated.
    let row = |y: f32| y.trunc() / scale;
    Some(TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: first.map(row),
        last_baseline: last.map(row),
    })
}

#[cold]
#[inline(never)]
fn measure_empty(engine: &mut TextEngine, style: StyleId, scale: f32) -> Option<TextSize> {
    let line = engine.line_box(style, scale)?;
    let row = line.baseline.trunc() / scale;
    Some(TextSize {
        size: Size::new(0.0, line.height / scale),
        first_baseline: Some(row),
        last_baseline: Some(row),
    })
}

#[cold]
#[inline(never)]
fn measure_glyphless(
    engine: &mut TextEngine,
    style: StyleId,
    scale: f32,
    width: f32,
    height: f32,
    first: Option<f32>,
    last: Option<f32>,
) -> Option<TextSize> {
    let line = engine.line_box(style, scale)?;
    // One line is the line box's exactly (no round trip through
    // the shift); more keep their distance below the first.
    let last = match (first, last) {
        (Some(first), Some(last)) if last != first => last + (line.baseline - first),
        _ => line.baseline,
    };
    let row = |y: f32| y.trunc() / scale;
    Some(TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: Some(row(line.baseline)),
        last_baseline: Some(row(last)),
    })
}

/// Measure `text` as a numeric value in `style` at `scale`: uses TL4's
/// [`NumericFace`] (0 shapes, 0 allocations, 0 atomics once landed, with 1x
/// integer digit pitch when [`snaps_digit_pitch`] holds) and falls back to
/// unbounded [`measure`] (`max_px = None`) before the table lands, for a
/// non-numeric style, or for a rejected byte.
///
/// Kept out of line so `[GlyphPlace; MAX_NUM_BYTES]` never bloats recursive
/// `Measure` stack frames.
#[inline(never)]
pub(super) fn measure_numeric(
    engine: &mut TextEngine,
    text: &str,
    style: StyleId,
    scale: f32,
) -> Option<TextSize> {
    let (text_style, table) = resolve_numeric(engine, style)?;
    if text.is_empty() {
        let line = engine.line_box(style, scale)?;
        let row = line.baseline.trunc() / scale;
        return Some(TextSize {
            size: Size::new(0.0, line.height / scale),
            first_baseline: Some(row),
            last_baseline: Some(row),
        });
    }
    if let Some(table) = table
        && table.accepted != 0
    {
        let mut placed = [GlyphPlace::default(); MAX_NUM_BYTES];
        if let Some(info) = place_numeric(&table, text.as_bytes(), &text_style, scale, &mut placed)
        {
            let row = info.line_y.trunc() / scale;
            return Some(TextSize {
                size: Size::new(info.width_px / scale, info.height_px / scale),
                first_baseline: Some(row),
                last_baseline: Some(row),
            });
        }
    }
    measure(engine, text, style, None, scale)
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

impl Lease<'_> {
    /// Device pixels per logical unit (the window's current scale).
    pub const fn scale(&self) -> f32 {
        self.phases.layout.scale
    }

    /// The window's text engine, when [`Config::text`] is set.
    pub fn text(&self) -> Option<&TextEngine> {
        self.phases.text()
    }

    /// The window's text engine, mutable: see [`Self::text`].
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.phases.text_mut()
    }
}

impl MeasureCx<'_> {
    /// The declared [`TextStyle`] registered under `id`, when [`Config::text`]
    /// is set and `id` is known.
    #[must_use]
    pub fn text_style(&self, id: StyleId) -> Option<&TextStyle> {
        self.nest.text.as_deref()?.text_style(id)
    }
}

impl PaintCx<'_> {
    /// Device pixels per logical unit (the window's current scale).
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// The window's text engine, when [`Config::text`] is set, for querying
    /// cached shapes and caret stops during Paint without re-shaping.
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.text.as_deref_mut().map(|wt| &mut wt.engine)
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

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Arc;

    use kui_records::FrameDelta;
    use kui_text::{DeclaredStyles, TextStyle};

    use super::*;
    use crate::layout::Size;
    use crate::node::{MountSpec, NodeKind, SegmentSpec};
    use crate::phase::{Body, BuildCx, MeasureCx, PaintCx, Rd, lane};
    use crate::slots::At;

    struct PaintTextProbe {
        style: StyleId,
        saw_scale: f32,
        saw_stops: usize,
    }

    impl Body for PaintTextProbe {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            assert_eq!(
                cx.text_style(self.style).map(|s| s.shape.max_lines),
                Some(1)
            );
            cx.text("hi", self.style).size
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            self.saw_scale = cx.scale();
            if let Some(engine) = cx.text_mut()
                && let Some(shaped) = engine.shape("hi", self.style, None, self.saw_scale)
            {
                let mut stops = Vec::new();
                let mut bytes = Vec::new();
                shaped.caret_stops("hi", &mut stops, &mut bytes);
                self.saw_stops = stops.len();
            }
        }
    }

    struct RootProbe {
        style: StyleId,
        child: Option<crate::node::NodeId>,
    }

    impl Body for RootProbe {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.child.is_none() {
                let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default());
                self.child = cx
                    .mount(
                        Some(cx.node()),
                        At::End,
                        spec,
                        PaintTextProbe {
                            style: self.style,
                            saw_scale: 0.0,
                            saw_stops: 0,
                        },
                    )
                    .ok();
            }
        }
    }

    #[test]
    fn lease_and_paint_cx_expose_scale_and_text_engine() {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
        let cfg = Config::default().with_text(TextConfig::new(fonts, declared));
        let mut phases = Phases::new(cfg, || {}, RootProbe { style, child: None });
        phases.set_viewport(300, 120, 2.0);
        {
            let mut lease = phases.lease();
            assert_eq!(lease.scale(), 2.0);
            assert!(lease.text().is_some());
            assert!(lease.text_mut().unwrap().line_box(style, 2.0).is_some());
        }
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        let root = phases.root();
        let child = phases.body::<RootProbe>(root).unwrap().child.unwrap();
        let probe = phases.body::<PaintTextProbe>(child).unwrap();
        assert_eq!(probe.saw_scale, 2.0);
        assert_eq!(probe.saw_stops, 3);
    }
}
