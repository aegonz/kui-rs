//! Declared font styles and what prewarming them cost.
//!
//! An app declares the styles it draws ([`FontSpec`]); each window's
//! engine prewarms them before its first frame, on the thread that builds
//! the window ([`TextEngine::prepared`](crate::TextEngine::prepared),
//! [`TextEngine::prewarm`](crate::TextEngine::prewarm)), so a declared
//! style's first shape inside a frame pays no font cost: no font-match
//! scan, no face build, no shape-plan build. What cosmic-text 0.19.0 keeps
//! per engine limits it (`cosmic-text-0.19.0/src/font/system.rs`,
//! `src/shape.rs`):
//!
//! - The match and face caches are private to each `FontSystem`, so each
//!   window's engine pays its own scan per declared style.
//! - The match cache clears all of itself at 256 entries.
//! - The shape-plan cache keeps 6 plans, first in, first out, keyed by
//!   face, script and features, not weight. KUI's copy of cosmic-text
//!   (`vendor/cosmic-text/KUI-PATCH.md`) lets an engine keep
//!   [`SHAPE_PLAN_CACHE_LIMIT`] instead. Each face and shaping a
//!   declaration uses takes two plans, one for words of letters and one
//!   for words of only figures and punctuation; past the limit, the
//!   earliest are rebuilt on their next miss
//!   ([`PrewarmReport::shape_plans`]).
//! - Undeclared styles and fallback scripts still pay on their first frame;
//!   the engine counts the scans of undeclared styles and warns once.
//!
//! Prewarm is start-up code and reads the clock, which the engine's own
//! files may not (`engine_api_gate`), so its timing lives here.

use std::time::{Duration, Instant};

use kui_types::icon::{IconId, IconWeight, IconWeights};
use rustc_hash::FxHashSet;

use crate::color_glyph::ColorClass;
use crate::engine::{StyleId, TextEngine};
use crate::family::FontFamily;
use crate::glyph_key::GlyphKey;
use crate::icons::icon_em_px;
use crate::library::FontLibrary;
use crate::raster::FaceKey;
use crate::style::{FontStyle, FontWeight, TextShaping, TextStyle};

/// The shape plans one engine keeps, first in, first out (F-321).
///
/// cosmic-text keeps 6 (`NUM_SHAPE_PLANS`,
/// `vendor/cosmic-text/src/shape.rs:84`), which four faces with letters
/// and figures each overflow, so each frame that shaped in all four
/// rebuilt plans, at about 22,000 instructions a plan. The scenes measured
/// need 6 to 8; each fallback face (emoji, CJK, symbols) and right-to-left
/// text add one or two more, so 16 would leave room for only a few
/// fallbacks.
///
/// The cache holds only the plans built. Memory: a kept plan holds about
/// 0.9-1.3 KB, its slot in the list included (888 B in the bundled faces,
/// 1,256 B in SF and Menlo; `tests/shape_plan_memory.rs`), so 64 cost
/// about 55-80 KiB per engine.
///
/// Lookups: a shaping miss scans the plans held from the earliest, first
/// in, first out, so the declared styles' plans, built first by the
/// prewarm, are found early until the cache fills and drops them. Each
/// plan ahead costs a lookup about 50 instructions in another face and 285
/// in the same face. With the cache full and the bundled four-style
/// frame's 8 plans behind 56 others in the same faces, the frame costs 9 %
/// more (371,341 instructions against 341,514; `scene_frame_costs`), where
/// rebuilding at 6 plans costs it 51 % more (514,812).
pub const SHAPE_PLAN_CACHE_LIMIT: usize = 64;

/// The text prewarm shapes per declared style to build its shape plans:
/// a Latin word, and a word of a numeric style's whole alphabet (figures
/// and the price punctuation), so the glyph prewarm sees every glyph a
/// numeric style's features put in place of a cmap glyph.
pub(crate) const PREWARM_SAMPLE: &str = "Ag 0123456789.,-+%:()";

/// The printable ASCII characters, U+0020 to U+007E, in order: with the
/// ellipsis, the characters whose glyphs [`TextEngine::prewarm_glyphs`]
/// gives in each declared style.
pub const PRINTABLE_ASCII: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@\
                                   ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`\
                                   abcdefghijklmnopqrstuvwxyz{|}~";

/// The characters [`TextEngine::prewarm_glyphs`] takes each declared
/// style's glyphs of: [`PRINTABLE_ASCII`], then the ellipsis.
const TEMPLATE_CHARS: [&str; 2] = [PRINTABLE_ASCII, "\u{2026}"];

/// How many characters [`TEMPLATE_CHARS`] holds.
const TEMPLATE_LEN: usize = 96;

/// What one declared style's template keys share: its face (by index,
/// under the table's tag, and by id), the weight, the size in device
/// pixels and the raster flags a shape in the style gives its glyphs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TemplateKey {
    pub(crate) tag: u32,
    pub(crate) face: u16,
    pub(crate) id: fontdb::ID,
    pub(crate) weight: fontdb::Weight,
    pub(crate) size_bits: u32,
    pub(crate) flags: cosmic_text::CacheKeyFlags,
}

impl TemplateKey {
    /// The key of `glyph` in x subpixel bin `bin` (y bin 0, as a shaped
    /// glyph's is).
    fn key(&self, glyph: u16, bin: u32) -> GlyphKey {
        let x_bin = match bin {
            0 => cosmic_text::SubpixelBin::Zero,
            1 => cosmic_text::SubpixelBin::One,
            2 => cosmic_text::SubpixelBin::Two,
            _ => cosmic_text::SubpixelBin::Three,
        };
        let key = cosmic_text::CacheKey {
            font_id: self.id,
            glyph_id: glyph,
            font_size_bits: self.size_bits,
            x_bin,
            y_bin: cosmic_text::SubpixelBin::Zero,
            font_weight: self.weight,
            flags: self.flags,
        };
        GlyphKey::of(self.tag, self.face, &key)
    }
}

/// Every character of [`TEMPLATE_CHARS`], in order.
fn template_chars() -> impl Iterator<Item = char> {
    TEMPLATE_CHARS.into_iter().flat_map(str::chars)
}

/// Fill `out` with a face's glyph of each template character
/// ([`TEMPLATE_CHARS`]), as `glyph_of` (its cmap) gives it: each glyph
/// once, in order, and none for a character the face lacks (glyph 0).
pub(crate) fn template_glyphs_of(glyph_of: impl Fn(char) -> u16, out: &mut Vec<u16>) {
    out.clear();
    for glyph in template_chars().map(glyph_of) {
        if glyph != 0 && !out.contains(&glyph) {
            out.push(glyph);
        }
    }
}

/// The shape plans [`PREWARM_SAMPLE`] builds per face and shaping: one for
/// the Latin word, one for the word with no script of its own (harfrust
/// keys it `UNKNOWN`, `harfrust-0.5.2/src/hb/buffer.rs`).
const PLANS_PER_FACE: usize = 2;

/// A font style an app declares at start-up: the fields that pick a face
/// and a shape plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontSpec {
    /// The family; `None` is the default family (sans-serif).
    pub family: Option<FontFamily>,
    /// The weight.
    pub weight: FontWeight,
    /// Normal or italic.
    pub style: FontStyle,
    /// The shaping, which picks the plan's features.
    pub shaping: TextShaping,
}

impl FontSpec {
    /// The declaration an app that declares nothing gets: the default
    /// family at normal and at bold weight.
    pub const DEFAULT_DECLARATION: [Self; 2] = [
        Self::new(None, FontWeight::Normal),
        Self::new(None, FontWeight::Bold),
    ];

    /// `family` at `weight`, upright, with advanced shaping.
    #[must_use]
    pub const fn new(family: Option<FontFamily>, weight: FontWeight) -> Self {
        Self {
            family,
            weight,
            style: FontStyle::Normal,
            shaping: TextShaping::Advanced,
        }
    }

    /// The spec `style` is drawn with.
    #[must_use]
    pub const fn of(style: &TextStyle) -> Self {
        Self {
            family: style.shape.family,
            weight: style.shape.weight,
            style: style.shape.style,
            shaping: style.shape.shaping,
        }
    }

    /// This spec as a text style, every other field the default.
    #[must_use]
    pub fn text_style(&self) -> TextStyle {
        let mut style = TextStyle::default();
        style.shape.family = self.family;
        style.shape.weight = self.weight;
        style.shape.style = self.style;
        style.shape.shaping = self.shaping;
        style
    }
}

/// What prewarming one declared style cost, by part, on the engine's
/// thread. Each part is one clock read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StylePrewarm {
    /// The style.
    pub spec: FontSpec,
    /// The face its first word resolves to, if any, at the weight it
    /// draws ([`Self::drawn_weight`]).
    pub face: Option<FaceKey>,
    /// Whether the engine scanned the font database for it: `false` when
    /// an earlier prewarm or shape had.
    pub scanned: bool,
    /// Whether the engine met the face here first. The engine indexes a
    /// face once, at any weight (a glyph key carries its weight), so
    /// another weight of a face it has met is not first seen, though
    /// cosmic-text still builds that weight's font ([`Self::face_build`]).
    pub face_first_seen: bool,
    /// The font-match scan (`FontSystem::get_font_matches`).
    pub scan: Duration,
    /// Resolving and building the face (`Font::new` and its shaper data).
    pub face_build: Duration,
    /// Shaping a short Latin sample once: the shape plan, and the shape.
    pub plan: Duration,
}

impl StylePrewarm {
    /// The weight its face draws, beside the asked one in
    /// [`Self::spec`]: a static face's own weight, whatever was asked, or a
    /// variable face's asked weight clamped to its `wght` axis, rounded
    /// outward to a whole weight (past a fractional axis end it can read up
    /// to 1 beyond the axis). `None` when no face was resolved. A style whose face draws another weight
    /// than it asked for (a bold style in a family with a regular face
    /// alone) shows it here:
    ///
    /// ```
    /// fn draws_lighter(style: &kui_text::StylePrewarm) -> bool {
    ///     style
    ///         .drawn_weight()
    ///         .is_some_and(|drawn| drawn < style.spec.weight.to_numeric())
    /// }
    /// ```
    #[must_use]
    pub fn drawn_weight(&self) -> Option<u16> {
        self.face.map(|face| face.weight.0)
    }

    /// The three parts together.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.scan + self.face_build + self.plan
    }
}

/// What a [`TextEngine::prewarm`](crate::TextEngine::prewarm) cost, one
/// entry per declared style in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrewarmReport {
    /// One per declared style.
    pub styles: Vec<StylePrewarm>,
}

impl PrewarmReport {
    /// Every style's parts together.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.styles.iter().map(StylePrewarm::total).sum()
    }

    /// The scans together.
    #[must_use]
    pub fn scan(&self) -> Duration {
        self.styles.iter().map(|style| style.scan).sum()
    }

    /// The face builds together.
    #[must_use]
    pub fn face_build(&self) -> Duration {
        self.styles.iter().map(|style| style.face_build).sum()
    }

    /// The plan shapes together.
    #[must_use]
    pub fn plan(&self) -> Duration {
        self.styles.iter().map(|style| style.plan).sum()
    }

    /// The shape plans these styles keep in cosmic-text's plan cache: two
    /// per distinct face and shaping, among the styles shaped with plans
    /// (basic shaping uses none). cosmic-text shapes word by word and keys
    /// a plan by face, script and features, not weight
    /// (`vendor/cosmic-text/src/shape.rs`). A word of letters is Latin; a
    /// word of only figures and punctuation (`187.42`, `+1.3%`) has no
    /// script and takes a second plan. Weights of one face share its plans
    /// unless the face's feature variations change with weight, so for a
    /// variable face this is a floor. Past [`SHAPE_PLAN_CACHE_LIMIT`], the
    /// earliest plans are gone again before the first frame.
    ///
    /// This is a count from the declaration, not from cosmic-text: KUI's
    /// copy of cosmic-text counts the plans a font system builds, which
    /// kui-text's own tests read to see that a declared style builds none
    /// inside a frame.
    #[must_use]
    pub fn shape_plans(&self) -> usize {
        let mut faces: Vec<(fontdb::ID, bool)> = self
            .styles
            .iter()
            .filter(|style| style.spec.shaping != TextShaping::Basic)
            .filter_map(|style| {
                style
                    .face
                    .map(|face| (face.id, style.spec.shaping == TextShaping::Numeric))
            })
            .collect();
        faces.sort_unstable();
        faces.dedup();
        faces.len() * PLANS_PER_FACE
    }

    /// Whether these styles need more shape plans than an engine keeps:
    /// the case [`TextEngine::prewarm`] warns about.
    pub(crate) fn past_plan_cache(&self) -> bool {
        self.shape_plans() > SHAPE_PLAN_CACHE_LIMIT
    }
}

/// The text styles an app declares, in order: what every window's engine
/// registers before anything else ([`TextEngine::prepared`]), so the id
/// [`Self::declare`] returns names one style in every window.
///
/// It also lists the icons whose rasters a window makes before its first
/// frame ([`Self::prewarm_icon`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeclaredStyles {
    styles: Vec<TextStyle>,
    icons: Vec<PrewarmIcon>,
}

/// An icon to raster before the first frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PrewarmIcon {
    id: IconId,
    weights: IconWeights,
    /// Its em in logical points.
    points: f32,
}

impl DeclaredStyles {
    /// No style declared.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            styles: Vec::new(),
            icons: Vec::new(),
        }
    }

    /// Raster icon `id`, `points` logical points to the em, before each
    /// window's first frame, at the window's scale and in the weight of
    /// `weights` its size there takes ([`TextEngine::prewarm_glyphs`]), so
    /// the first paint of it waits on no raster. It declares no style, and
    /// an icon the window's library lacks is left out.
    pub fn prewarm_icon(&mut self, id: IconId, weights: impl Into<IconWeights>, points: f32) {
        self.icons.push(PrewarmIcon {
            id,
            weights: weights.into(),
            points,
        });
    }

    /// Declare `style` and return its id: an equal style's id when one was
    /// declared before, as [`TextEngine::style`] answers, else the next.
    ///
    /// # Panics
    ///
    /// Past 65,536 distinct styles.
    pub fn declare(&mut self, style: &TextStyle) -> StyleId {
        if let Some(index) = self.styles.iter().position(|known| known == style) {
            // Every index `declare` pushed fits a `u16`.
            return StyleId::at(index as u16);
        }
        // Checked before the push, so a caught panic leaves the styles as
        // they were.
        let Ok(index) = u16::try_from(self.styles.len()) else {
            panic!("DeclaredStyles: more than {} styles", u16::MAX as usize + 1);
        };
        self.styles.push(*style);
        StyleId::at(index)
    }

    /// The declared styles, the style of id `i` at index `i`.
    #[must_use]
    pub fn styles(&self) -> &[TextStyle] {
        &self.styles
    }

    /// The declared styles' ids, in order.
    pub fn ids(&self) -> impl ExactSizeIterator<Item = StyleId> + use<> {
        // `declare` holds each index to a `u16`; the count may be 2^16.
        (0..self.styles.len()).map(|index| StyleId::at(index as u16))
    }

    /// The font specs the declared styles are drawn with, each once, in
    /// declaration order: what [`TextEngine::prepared`] prewarms. With no
    /// style declared, [`FontSpec::DEFAULT_DECLARATION`].
    #[must_use]
    pub fn specs(&self) -> Vec<FontSpec> {
        if self.styles.is_empty() {
            return FontSpec::DEFAULT_DECLARATION.to_vec();
        }
        let mut specs: Vec<FontSpec> = Vec::with_capacity(self.styles.len());
        for spec in self.styles.iter().map(FontSpec::of) {
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
        specs
    }
}

impl TextEngine {
    /// An engine over `library` with `declared`'s styles registered in
    /// order and their specs prewarmed ([`DeclaredStyles::specs`],
    /// [`Self::prewarm`]), the decoration geometry of each that draws one
    /// worked out ([`Self::decoration_geometry`]), and what the prewarm
    /// cost (the report leaves the geometry's work out).
    ///
    /// The engine belongs to the thread that prepares it until
    /// [`Self::release`] hands it on. So the thread that builds a window
    /// prepares its engine, may use it until the window moves to its UI
    /// thread, and releases it then; the UI thread owns it from its first
    /// frame. Prepared on a thread that is not marked as a frame path, the
    /// prewarm's scans count as worker scans, as [`Self::prewarm`]'s
    /// contract wants.
    #[must_use]
    pub fn prepared(library: &FontLibrary, declared: &DeclaredStyles) -> (Self, PrewarmReport) {
        let mut engine = Self::new(library);
        for (index, style) in declared.styles.iter().enumerate() {
            let id = engine.style(style);
            debug_assert_eq!(
                id.index(),
                index,
                "a new engine numbers declared styles in order"
            );
        }
        let report = engine.prewarm(&declared.specs());
        engine.declared = declared.styles.len() as u32;
        engine.prewarm_icons = (declared.icons.iter())
            .filter_map(|icon| {
                // Each weight, or the nearest the set has where it lacks
                // it, as an icon is drawn (kui-widgets' `paint_icon`).
                let in_weight = |weight| {
                    library.unsized_icon(icon.id, weight).or_else(|| {
                        (IconWeight::NEAREST.iter())
                            .find_map(|&nearest| library.unsized_icon(icon.id, nearest))
                    })
                };
                let held = [icon.weights.regular, icon.weights.small].map(in_weight);
                held.iter()
                    .any(Option::is_some)
                    .then_some((held, icon.points))
            })
            .collect();
        engine.prewarm_decorations();
        (engine, report)
    }

    /// Append to `out` the glyph keys of the printable ASCII characters
    /// ([`PRINTABLE_ASCII`]) and the ellipsis character (U+2026, which
    /// label text often holds; a cut label's three periods are ASCII) in
    /// each style [`Self::prepared`] declared, at `scale`,
    /// in each of the four x subpixel bins, each key once (with those
    /// `out` holds already): what a glyph cache rasters before the first
    /// frame. Then the keys of the icons [`DeclaredStyles::prewarm_icon`]
    /// named, at the same scale ([`icon_em_px`]). An engine with no
    /// declared style appends no character's key, nor does a `scale` that
    /// gives a style (or an icon) no positive finite size.
    ///
    /// The keys come from a template, not a shape: each character's glyph
    /// in the face the style's prewarm resolved (its cmap glyph; a
    /// character the face lacks is left out), and the glyphs the
    /// prewarm's sample shape drew in that face (so a numeric style's
    /// `tnum` glyphs, the sample holding its whole alphabet), at the size,
    /// weight and raster flags a shape in the style gives its glyphs. So a
    /// face's ligatures or contextual forms (a code font's `<=`) replace
    /// nothing, and the keys do not depend on where a shape's pen fell; a
    /// ligature, a contextual or weight-dependent substitution (`calt`, a
    /// variable face's `rvrn`) or a fallback face's glyph takes its first
    /// use. Two styles of one face, weight, size and flags give their keys
    /// once.
    ///
    /// Start-up work, not frame work: 96 cmap lookups a face and no shape.
    /// The keys `out` held before are hashed once, and `out` grows.
    ///
    /// # Panics
    ///
    /// Only if a declared id were missing from the style table, which
    /// [`Self::prepared`] rules out. A debug build also stops at a use
    /// from a thread that does not own the engine.
    pub fn prewarm_glyphs(&mut self, scale: f32, out: &mut Vec<GlyphKey>) {
        self.check_owner();
        if self.declared == 0 && self.prewarm_icons.is_empty() {
            return;
        }
        let mut held: FxHashSet<GlyphKey> = out.iter().copied().collect();
        // Each template once, with the specs of the styles that share it.
        let mut templates: Vec<(TemplateKey, Vec<FontSpec>)> = Vec::new();
        for id in self.declared_ids() {
            let style = *self
                .text_style(id)
                .expect("`prepared` registered every declared style");
            let Some(template) = self.template_key(&style, scale) else {
                continue;
            };
            let spec = FontSpec::of(&style);
            match templates.iter_mut().find(|(known, _)| *known == template) {
                Some((_, specs)) if !specs.contains(&spec) => specs.push(spec),
                Some(_) => {}
                None => templates.push((template, vec![spec])),
            }
        }
        let mut glyphs: Vec<u16> = Vec::with_capacity(TEMPLATE_LEN);
        for (template, specs) in &templates {
            // A bitmap colour face's glyphs sit on whole pixels: bin 0.
            let bins = match self.template_glyphs(template, specs, &mut glyphs) {
                ColorClass::Bitmap => 1,
                ColorClass::None | ColorClass::Outline => kui_types::SUBPIXEL_BINS,
            };
            for &glyph in &glyphs {
                for bin in 0..bins {
                    let key = template.key(glyph, bin);
                    if held.is_empty() || !held.contains(&key) {
                        out.push(key);
                    }
                }
            }
        }
        // No character is drawn from an icon's face, so no key above is
        // one of these. Two sizes can round to one.
        for &([regular, small], points) in &self.prewarm_icons {
            let px = icon_em_px(points, scale);
            let icon = if px < IconWeights::SMALL_EM {
                small
            } else {
                regular
            };
            let Some(icon) = icon.filter(|_| px > 0) else {
                continue;
            };
            let (key, _) = icon.at(px);
            if held.insert(key) {
                out.push(key);
            }
        }
    }
}

impl TextEngine {
    /// Pay every cold font cost of `specs` now: for each style, the
    /// font-match scan, the face build and the shape plan, each timed with
    /// one clock read. A declared style's first shape in a frame then pays
    /// none of them. Prewarming a style again costs only its sample shape.
    /// Warns once when `specs` need more shape plans than an engine keeps
    /// ([`PrewarmReport::shape_plans`], [`SHAPE_PLAN_CACHE_LIMIT`]). The
    /// declaration is the caller's: an empty `specs` warms nothing, so the
    /// host passes [`FontSpec::DEFAULT_DECLARATION`] when the app declares
    /// nothing.
    ///
    /// The contract the host's start-up follows: each window's engine is
    /// prewarmed before its first frame and **on a thread not marked as the
    /// UI thread** (`kui_types::FramePath::mark_current_thread`): the
    /// thread that builds the window, through [`Self::prepared`], or the UI
    /// thread before it marks itself. The scans paid here are then counted
    /// as worker scans
    /// ([`FontMatchScans`](crate::FontMatchScans)), so the UI-thread count
    /// (ADR-047 rule 5) holds only scans made inside frames: those of styles
    /// no declaration named ([`Self::undeclared_scans`]). A prewarm on a
    /// thread already marked, such as a window's whose thread was marked
    /// first, counts its scans as UI-thread scans.
    pub fn prewarm(&mut self, specs: &[FontSpec]) -> PrewarmReport {
        let mut report = PrewarmReport {
            styles: Vec::with_capacity(specs.len()),
        };
        for spec in specs {
            let mut laps = [None; 4];
            let mut next = laps.iter_mut();
            let (face, scanned, face_first_seen) = self.prewarm_style(spec, || {
                if let Some(lap) = next.next() {
                    *lap = Some(Instant::now());
                }
            });
            let [
                Some(started),
                Some(scanned_at),
                Some(built_at),
                Some(planned_at),
            ] = laps
            else {
                unreachable!("prewarm_style laps four times");
            };
            report.styles.push(StylePrewarm {
                spec: *spec,
                face,
                scanned,
                face_first_seen,
                scan: scanned_at - started,
                face_build: built_at - scanned_at,
                plan: planned_at - built_at,
            });
        }
        self.mark_prewarmed();
        if report.past_plan_cache() {
            tracing::warn!(
                plans = report.shape_plans(),
                limit = SHAPE_PLAN_CACHE_LIMIT,
                "declared styles need more shape plans than an engine keeps; the earliest \
                 are rebuilt on their first frame"
            );
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{Color, FramePath};

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::{FontLibrary, FontMatchScans, TextEngine};

    fn library() -> FontLibrary {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build()
    }

    /// The default declaration, and IBM Plex Sans italic for figures and
    /// upright with basic shaping: four match keys.
    fn declared() -> Vec<FontSpec> {
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let mut specs = FontSpec::DEFAULT_DECLARATION.to_vec();
        specs.push(FontSpec {
            style: FontStyle::Italic,
            shaping: TextShaping::Numeric,
            ..FontSpec::new(plex, FontWeight::Normal)
        });
        specs.push(FontSpec {
            shaping: TextShaping::Basic,
            ..FontSpec::new(plex, FontWeight::Normal)
        });
        specs
    }

    /// One frame's text in every declared style, at two sizes and widths.
    fn frame(engine: &mut TextEngine) {
        for spec in declared() {
            for (size, width) in [(13.0, None), (21.0, Some(80))] {
                let style = spec.text_style().font_size(size);
                let _ = engine.shape_style("TEMP 187.42 +1.3%", &style, width, 2.0);
            }
        }
    }

    #[test]
    fn the_default_declaration_is_the_default_family_at_normal_and_bold() {
        let [normal, bold] = FontSpec::DEFAULT_DECLARATION;
        assert_eq!(normal, FontSpec::of(&TextStyle::default()));
        assert_eq!(bold, FontSpec::of(&TextStyle::default().bold()));
        assert_eq!(FontSpec::of(&bold.text_style()), bold);
    }

    #[test]
    fn a_declared_style_scans_zero_times_inside_a_frame() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let before = FontMatchScans::this_thread();
        let report = engine.prewarm(&declared());
        let prewarm = FontMatchScans::this_thread().since(before);
        assert_eq!(
            prewarm.worker, 4,
            "one scan per match key, before the frame"
        );
        assert_eq!(
            report.styles.iter().filter(|style| style.scanned).count(),
            4
        );
        let faces = engine.held_faces().len();
        assert_eq!(
            faces, 3,
            "Tuffy (one face at both weights), Plex upright and italic"
        );

        let ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        frame(&mut engine);
        assert_eq!(
            FontMatchScans::this_thread().since(before),
            FontMatchScans::ZERO,
            "no scan inside the frame"
        );
        assert_eq!(
            engine.held_faces().len(),
            faces,
            "no face resolved inside the frame"
        );
        assert_eq!(engine.undeclared_scans(), 0);
        // An undeclared style still scans in its frame, and is counted.
        let _ = engine.shape_style("x", &TextStyle::default().italic(), None, 1.0);
        let _ = engine.shape_style(
            "x",
            &TextStyle::default().weight(FontWeight::Light),
            None,
            1.0,
        );
        assert_eq!(engine.undeclared_scans(), 2);
        drop(ui);

        // Control: without prewarm, the same frame scans each key on the
        // UI thread.
        let mut cold = TextEngine::new(&library);
        let _ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        frame(&mut cold);
        assert_eq!(FontMatchScans::this_thread().since(before).ui_thread, 4);
        assert_eq!(cold.undeclared_scans(), 0, "only counted after a prewarm");
    }

    #[test]
    fn prewarm_reports_each_part() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&declared());
        assert_eq!(report.styles.len(), 4);
        for (index, style) in report.styles.iter().enumerate() {
            assert!(style.scanned, "{style:?}");
            // Tuffy bold is the face Tuffy regular opened.
            assert_eq!(style.face_first_seen, index != 1, "{style:?}");
            assert!(style.face.is_some(), "{style:?}");
            assert!(style.scan > Duration::ZERO, "{style:?}");
            assert!(style.face_build > Duration::ZERO, "{style:?}");
            assert!(style.plan > Duration::ZERO, "{style:?}");
        }
        assert_eq!(
            report.total(),
            report.scan() + report.face_build() + report.plan()
        );
        let tuffy = report.styles[0].face.expect("a face");
        let name = &library.db.face(tuffy.id).expect("a face").post_script_name;
        assert!(name.contains("Tuffy"), "the default family: {name}");
        // Tuffy's one face draws 500, at bold too (F-712): bold and regular
        // Tuffy prewarm one face key.
        assert_eq!(report.styles[1].drawn_weight(), Some(500));
        assert_eq!(report.styles[1].face, report.styles[0].face);
        assert_eq!(
            report.shape_plans(),
            4,
            "Tuffy's two weights share two plans, Plex italic takes two, basic \
             shaping none"
        );
        // Again: every cold part is paid.
        let again = engine.prewarm(&declared());
        for style in &again.styles {
            assert!(!style.scanned && !style.face_first_seen, "{style:?}");
        }
        assert_eq!(
            again
                .styles
                .iter()
                .map(|style| style.face)
                .collect::<Vec<_>>(),
            report
                .styles
                .iter()
                .map(|style| style.face)
                .collect::<Vec<_>>()
        );
    }

    /// The host's case: the default declaration against the curated host
    /// fonts, where the default family may be missing and resolve through
    /// the fallback list (to a variable `.SF NS` on the owner's Mac).
    /// Labels at other sizes and scales then scan nothing and resolve no
    /// new face.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_default_declaration_covers_labels_in_host_fonts() {
        let library = FontLibrary::builder().build();
        assert_eq!(
            library.build_info().system_fonts,
            crate::SystemFonts::Curated
        );
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&FontSpec::DEFAULT_DECLARATION);
        assert!(
            report
                .styles
                .iter()
                .all(|style| style.scanned && style.face.is_some()),
            "{report:?}"
        );
        let faces = engine.held_faces().len();
        let _ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        let shapes = engine.shape_invocations();
        for style in [TextStyle::default(), TextStyle::default().bold()] {
            for size in [11.0, 13.0, 17.0, 24.0] {
                for (scale, width) in [(1.0, None), (2.0, Some(180))] {
                    let _ = engine.shape_style(
                        "TEMP 187.42 +1.3%",
                        &style.font_size(size),
                        width,
                        scale,
                    );
                }
            }
        }
        assert_eq!(
            engine.shape_invocations() - shapes,
            16,
            "every label shaped"
        );
        assert_eq!(
            FontMatchScans::this_thread().since(before),
            FontMatchScans::ZERO,
            "no scan inside the frame"
        );
        assert_eq!(
            engine.held_faces().len(),
            faces,
            "no face resolved inside the frame"
        );
        assert_eq!(engine.undeclared_scans(), 0);
    }

    #[test]
    fn shape_plans_count_faces_not_weights() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let weights = [
            FontWeight::Thin,
            FontWeight::ExtraLight,
            FontWeight::Light,
            FontWeight::Normal,
            FontWeight::Medium,
            FontWeight::SemiBold,
            FontWeight::Bold,
        ];
        let specs: Vec<_> = weights
            .iter()
            .map(|weight| FontSpec::new(None, *weight))
            .collect();
        let report = engine.prewarm(&specs);
        assert!(
            report
                .styles
                .iter()
                .all(|style| style.face.map(|face| face.id)
                    == report.styles[0].face.map(|face| face.id)),
            "one Tuffy face at seven weights"
        );
        assert_eq!(report.shape_plans(), 2, "letters and figures, every weight");
        assert!(!report.past_plan_cache());

        // Three faces, each with advanced and numeric shaping: 12 plans,
        // past cosmic-text's 6 and within an engine's limit.
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let three: Vec<_> = [
            FontSpec::new(None, FontWeight::Normal),
            FontSpec::new(plex, FontWeight::Normal),
            FontSpec {
                style: FontStyle::Italic,
                ..FontSpec::new(plex, FontWeight::Normal)
            },
        ]
        .into_iter()
        .flat_map(|spec| {
            [
                spec,
                FontSpec {
                    shaping: TextShaping::Numeric,
                    ..spec
                },
            ]
        })
        .collect();
        // Advanced shaping alone: 6 plans.
        let advanced: Vec<_> = three
            .iter()
            .filter(|spec| spec.shaping == TextShaping::Advanced)
            .copied()
            .collect();
        let report = engine.prewarm(&advanced);
        assert_eq!(report.shape_plans(), 6);
        assert!(!report.past_plan_cache());
        let report = engine.prewarm(&three);
        assert_eq!(report.shape_plans(), 12);
        assert!(!report.past_plan_cache());
        let shapes = engine.shape_invocations();
        assert_eq!(shapes, 16, "one sample shape per declared style");
    }

    /// The decision `prewarm` warns on, at its bound: declared styles
    /// needing exactly an engine's plans are not past its cache, one face
    /// more is. The warning itself is not observed (no test subscriber).
    #[test]
    fn past_plan_cache_starts_past_the_limit() {
        let faces = SHAPE_PLAN_CACHE_LIMIT / PLANS_PER_FACE + 1;
        let mut db = fontdb::Database::new();
        for _ in 0..faces {
            db.load_font_data(TUFFY.to_vec());
        }
        let ids: Vec<_> = db.faces().map(|face| face.id).collect();
        assert_eq!(ids.len(), faces, "one id per load");
        let report = |count: usize| PrewarmReport {
            styles: ids[..count]
                .iter()
                .map(|&id| StylePrewarm {
                    spec: FontSpec::new(None, FontWeight::Normal),
                    face: Some(FaceKey {
                        id,
                        weight: db.face(id).expect("a face").weight,
                    }),
                    scanned: false,
                    face_first_seen: false,
                    scan: Duration::ZERO,
                    face_build: Duration::ZERO,
                    plan: Duration::ZERO,
                })
                .collect(),
        };
        let at = report(faces - 1);
        assert_eq!(at.shape_plans(), SHAPE_PLAN_CACHE_LIMIT);
        assert!(!at.past_plan_cache(), "exactly the limit");
        let past = report(faces);
        assert_eq!(past.shape_plans(), SHAPE_PLAN_CACHE_LIMIT + PLANS_PER_FACE);
        assert!(past.past_plan_cache(), "one face more");
    }

    /// The styles of [`prepared_engines_agree_on_declared_ids`]: Tuffy at
    /// 13 and 21 px (one spec), Tuffy bold, and Plex numeric.
    fn four_styles() -> [TextStyle; 4] {
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        [
            TextStyle::default().font_size(13.0),
            TextStyle::default().font_size(21.0),
            TextStyle::default().bold(),
            FontSpec {
                shaping: TextShaping::Numeric,
                ..FontSpec::new(plex, FontWeight::Normal)
            }
            .text_style(),
        ]
    }

    #[test]
    fn declared_styles_number_each_distinct_style_once() {
        let [small, large, bold, numeric] = four_styles();
        let mut declared = DeclaredStyles::new();
        let ids = [small, large, small, bold, numeric, bold].map(|style| declared.declare(&style));
        assert_eq!(ids.map(StyleId::index), [0, 1, 0, 2, 3, 2]);
        assert_eq!(
            declared.ids().map(StyleId::index).collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(declared.styles(), &[small, large, bold, numeric]);
        assert_eq!(
            declared.specs(),
            [small, bold, numeric].map(|style| FontSpec::of(&style)),
            "the two sizes share a spec"
        );
        assert_eq!(
            DeclaredStyles::new().specs(),
            FontSpec::DEFAULT_DECLARATION,
            "nothing declared prewarms the default declaration"
        );
    }

    #[test]
    fn prepared_engines_agree_on_declared_ids() {
        let library = library();
        let mut declared = DeclaredStyles::new();
        let ids = four_styles().map(|style| declared.declare(&style));
        assert_eq!(FramePath::current(), None, "a test thread is a worker");
        let before = FontMatchScans::this_thread();
        let (mut first, report) = TextEngine::prepared(&library, &declared);
        let scans = FontMatchScans::this_thread().since(before);
        assert_eq!(scans.worker, 3, "one scan per spec, on this thread");
        assert_eq!(scans.ui_thread, 0);
        assert_eq!(
            report
                .styles
                .iter()
                .map(|style| style.spec)
                .collect::<Vec<_>>(),
            declared.specs()
        );
        let (mut second, _) = TextEngine::prepared(&library, &declared);
        for (id, style) in ids.iter().zip(four_styles()) {
            assert_eq!(first.text_style(*id), Some(&style));
            assert_eq!(second.text_style(*id), Some(&style));
        }
        // Registering a declared style again gives its declared id; a new
        // style takes the next one.
        assert_eq!(first.style(&four_styles()[2]), ids[2]);
        assert_eq!(
            first.style(&TextStyle::default().italic()).index(),
            declared.styles().len()
        );

        // Every declared style shapes inside a frame with no scan.
        let _ui = FramePath::Ui.enter();
        let before = FontMatchScans::this_thread();
        for id in ids {
            let _ = second.shape("TEMP 187.42 +1.3%", id, None, 2.0);
        }
        assert_eq!(
            FontMatchScans::this_thread().since(before),
            FontMatchScans::ZERO
        );
        assert_eq!(second.undeclared_scans(), 0);
    }

    /// The thread that prepares an engine owns it until it releases it;
    /// the next thread to use it then owns it, and from then on that
    /// thread alone.
    #[cfg(debug_assertions)]
    #[test]
    fn a_released_engine_belongs_to_the_next_thread_that_uses_it() {
        let library = library();
        let mut declared = DeclaredStyles::new();
        let id = declared.declare(&TextStyle::default());
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        engine.prewarm_glyphs(2.0, &mut Vec::new());
        assert!(engine.owned(), "the preparing thread owns it");
        let (mut engine, kept) = std::thread::spawn(move || {
            let mut engine = engine;
            let kept = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = engine.shape("too soon", id, None, 2.0);
            }))
            .is_err();
            (engine, kept)
        })
        .join()
        .expect("the thread hands the engine back");
        assert!(kept, "unreleased, it stays the preparing thread's");
        engine.release();
        let mut engine = std::thread::spawn(move || {
            let mut engine = engine;
            let _ = engine.shape("first frame", id, None, 2.0);
            engine.prewarm_glyphs(1.5, &mut Vec::new());
            engine
        })
        .join()
        .expect("the thread that uses a released engine owns it");
        let back = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = engine.shape("again here", id, None, 2.0);
        }));
        assert!(back.is_err(), "the preparing thread no longer owns it");
    }

    /// The glyph prewarm gives each declared style's template once: its
    /// face's glyph of each template character in each of the four x bins,
    /// at y bin 0, under the library's tag. A second call, or a style that
    /// differs only in colour, adds none; another scale gives other keys.
    #[test]
    fn the_glyph_prewarm_keys_each_glyph_once() {
        let library = library();
        let mut declared = DeclaredStyles::new();
        for style in four_styles() {
            declared.declare(&style);
        }
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let mut keys = Vec::new();
        engine.prewarm_glyphs(2.0, &mut keys);
        let distinct: FxHashSet<GlyphKey> = keys.iter().copied().collect();
        assert_eq!(distinct.len(), keys.len(), "each key once");
        assert_eq!(PRINTABLE_ASCII.chars().count(), 95);
        assert_eq!(template_chars().count(), TEMPLATE_LEN);
        // Tuffy at 13 and 21 px and bold, and Plex: four templates, and
        // both faces map every template character to a glyph of its own.
        let mut templates: Vec<TemplateKey> = Vec::new();
        let mut glyphs = Vec::new();
        for style in four_styles() {
            let template = engine.template_key(&style, 2.0).expect("a face");
            assert!(!templates.contains(&template), "{template:?}");
            templates.push(template);
            let class = engine.template_glyphs(&template, &[FontSpec::of(&style)], &mut glyphs);
            assert_eq!(class, ColorClass::None);
            assert_eq!(glyphs.len(), TEMPLATE_LEN, "{template:?}");
            for &glyph in &glyphs {
                for bin in 0..kui_types::SUBPIXEL_BINS {
                    assert!(distinct.contains(&template.key(glyph, bin)));
                }
            }
        }
        assert_eq!(keys.len(), 4 * TEMPLATE_LEN * 4, "nothing else");
        for key in &keys {
            assert_eq!(key.library_tag(), library.library_tag());
            assert_eq!((key.y_bin(), key.variant()), (0, 0), "{key:?}");
        }
        let held = keys.len();
        engine.prewarm_glyphs(2.0, &mut keys);
        assert_eq!(keys.len(), held, "a second call adds nothing");
        engine.prewarm_glyphs(1.0, &mut keys);
        assert_eq!(keys.len(), 2 * held, "another scale, other keys");
        // A fifth style that differs only in colour is its own style with
        // the first one's template: it adds no key.
        let red = declared.declare(&four_styles()[0].color(Color::RED));
        assert_eq!(red.index(), 4);
        let (mut five, _) = TextEngine::prepared(&library, &declared);
        let mut shared = Vec::new();
        five.prewarm_glyphs(2.0, &mut shared);
        assert_eq!(shared, keys[..held], "the same keys, in the same order");
        let (mut bare, _) = TextEngine::prepared(&library, &DeclaredStyles::new());
        let mut none = Vec::new();
        bare.prewarm_glyphs(2.0, &mut none);
        assert!(none.is_empty(), "no style, no key");
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            engine.prewarm_glyphs(scale, &mut none);
            assert!(none.is_empty(), "no size, no key: {scale}");
        }
    }

    /// For faces with no ligature over the template characters, every key
    /// a shape of them gives is a template key, wherever its pen fell:
    /// synthesized italic, bold, figures in a numeric style and a letter
    /// spacing that moves the bins included.
    #[test]
    fn a_shape_s_keys_are_its_style_s_template_keys() {
        let library = library();
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let styles = [
            TextStyle::default().font_size(13.0),
            TextStyle::default().font_size(13.0).italic(),
            TextStyle::default()
                .font_size(12.0)
                .font_family("IBM Plex Sans")
                .italic(),
            TextStyle::default().font_size(17.5).bold(),
            FontSpec {
                shaping: TextShaping::Numeric,
                ..FontSpec::new(plex, FontWeight::Normal)
            }
            .text_style()
            .font_size(11.0),
            TextStyle::default()
                .font_size(15.0)
                .font_family("IBM Plex Sans")
                .letter_spacing(0.37),
        ];
        let mut declared = DeclaredStyles::new();
        let ids = styles.map(|style| declared.declare(&style));
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let text: String = template_chars().collect();
        let (mut shaped_keys, mut binned) = (0, [0; 4]);
        for scale in [1.0, 1.5, 2.0] {
            let mut keys = Vec::new();
            engine.prewarm_glyphs(scale, &mut keys);
            let template: FxHashSet<GlyphKey> = keys.into_iter().collect();
            for (index, id) in ids.iter().enumerate() {
                // The numeric style draws prices; the others, every
                // template character.
                let sample = if index == 4 {
                    "187.42 +1.3% -0.05"
                } else {
                    text.as_str()
                };
                let shaped = engine.shape(sample, *id, None, scale).expect("declared");
                for run in shaped.displayed_runs() {
                    for (key, _) in run.located() {
                        assert!(template.contains(&key), "{key:?} at {scale}");
                        // Plex has a real italic: nothing synthesized.
                        assert!(
                            index != 2
                                || !key
                                    .flags()
                                    .contains(cosmic_text::CacheKeyFlags::FAKE_ITALIC),
                            "{key:?} at {scale}"
                        );
                        shaped_keys += 1;
                        binned[key.x_bin() as usize] += 1;
                    }
                }
            }
        }
        assert_eq!(
            shaped_keys,
            3 * (5 * TEMPLATE_LEN + 18),
            "anchor: a glyph a character"
        );
        assert!(
            binned.iter().all(|&n| n > 50),
            "anchor: every bin, {binned:?}"
        );
    }

    /// The sample holds a numeric style's whole alphabet, so the glyph
    /// prewarm sees every glyph its features put in a cmap glyph's place.
    #[test]
    fn the_sample_holds_the_numeric_alphabet() {
        for byte in crate::numeric::ALPHABET {
            assert!(PREWARM_SAMPLE.contains(char::from(byte)), "{byte}");
        }
    }

    /// A character the face lacks gives no glyph, and two characters of
    /// one glyph give it once.
    #[test]
    fn a_template_leaves_out_the_characters_a_face_lacks() {
        let mut glyphs = vec![7];
        let quote = u16::from(b'"');
        template_glyphs_of(
            |c| match c {
                '~' => 0,
                '\'' => quote,
                c => c as u16,
            },
            &mut glyphs,
        );
        assert_eq!(glyphs.len(), TEMPLATE_LEN - 2);
        assert!(!glyphs.contains(&0) && !glyphs.contains(&7));
        assert_eq!(glyphs.iter().filter(|&&glyph| glyph == quote).count(), 1);
        assert_eq!((glyphs[0], glyphs.last()), (u16::from(b' '), Some(&0x2026)));
    }

    /// At the limit, `declare` panics before it adds the style, so the
    /// styles stay as they were and every one keeps its id.
    #[test]
    fn declaring_past_the_limit_leaves_the_styles_as_they_were() {
        let limit = u16::MAX as usize + 1;
        let mut declared = DeclaredStyles {
            styles: vec![TextStyle::default(); limit],
            icons: Vec::new(),
        };
        assert_eq!(declared.ids().len(), limit);
        assert_eq!(declared.ids().last().map(StyleId::index), Some(limit - 1));
        let past = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            declared.declare(&TextStyle::default().bold())
        }));
        assert!(past.is_err(), "past the limit");
        assert_eq!(declared.styles().len(), limit, "nothing added");
        assert_eq!(declared.declare(&TextStyle::default()).index(), 0);
    }

    /// An engine with no declared style still checks its owner in the
    /// glyph prewarm (debug builds).
    #[cfg(debug_assertions)]
    #[test]
    fn the_glyph_prewarm_checks_the_owner_with_no_declared_style() {
        let library = library();
        let (mut bare, _) = TextEngine::prepared(&library, &DeclaredStyles::new());
        bare.prewarm_glyphs(2.0, &mut Vec::new());
        let used = std::thread::spawn(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                bare.prewarm_glyphs(2.0, &mut Vec::new());
            }))
            .is_err()
        })
        .join()
        .expect("the thread returns");
        assert!(used, "a second thread's use stops");
    }
}
