//! The owned text engine: shaping with no lock.
//!
//! A [`TextEngine`] owns its font system, its style table and its shape
//! cache. It is `Send` and not `Sync`, and every method that changes it
//! takes `&mut self`, so it is never shared and needs no lock: a cache hit
//! takes none, allocates nothing and touches no atomic. Engines are built
//! from one [`FontLibrary`], so face ids agree between them, and a raster
//! thread rasterizes from the faces an engine hands over
//! ([`TextEngine::raster_fonts`]) with no engine at all.
//!
//! Shaping itself is the old core's: a miss builds the same `TextBuffer`
//! (ellipsis search, separator guard, letter spacing) and the same
//! `ShapedText`, and the cache shares a shape across widths by the same
//! rules as `ShapedTextCache`.
//!
//! Before its first frame, an engine prewarms the styles the app declares
//! ([`TextEngine::prewarm`]): their scans, faces and shape plans are paid
//! then, so their first shape in a frame pays none.

use std::cell::Cell;
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::sync::Arc;

use cosmic_text::FontSystem as CosmicFontSystem;
use cosmic_text::fallback::FontFallbackIter;
use lru::LruCache;

use crate::family::FontFamily;
use crate::glyph_bounds::GlyphBounds;
use crate::library::{FamilyStatus, FontLibrary, family_status};
use crate::match_ledger::FontMatchLedger;
use crate::numeric::table::NumericTables;
use crate::numeric::{NumericFace, NumericKey};
use crate::prewarm::{FontSpec, PREWARM_SAMPLE};
use crate::raster::{FaceKey, RasterFont, RasterFonts};
use crate::separators::guard_paragraph_separators;
use crate::shaped_text_cache::{KeyHashBuilder, WidthKey};
use crate::style::{TextShaping, TextStyle};
use crate::system::{caret_x_in_line, push_caret_stops, text_style_to_attrs};
use crate::{PositionedGlyph, ShapedText, TextBuffer, TextCounters, TextKey};

/// Entries a shape cache holds, until the cache is bounded by bytes.
const SHAPE_CACHE_CAPACITY: usize = 10_000;

/// A style registered with one engine ([`TextEngine::style`]): a dense
/// index into that engine's style table, meaningless to any other engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StyleId(u16);

impl StyleId {
    /// The index into the engine's style table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A registered style, whether its family is installed, and the key of
/// its numeric table when a prewarm declared it.
#[derive(Debug)]
struct ResolvedStyle {
    style: TextStyle,
    status: FamilyStatus,
    numeric: Option<NumericKey>,
}

/// One family this engine has resolved.
#[derive(Debug)]
struct FamilyState {
    family: FontFamily,
    status: FamilyStatus,
    /// For a missing family, the face cosmic-text shaped it in, named
    /// once the first shape that drew a glyph reported it.
    fallback: Option<String>,
    /// Warnings logged: at most one per engine.
    reports: u32,
}

struct CacheEntry {
    /// The shaped string: the key holds only its hash, so every hit
    /// compares it. An `Arc` so a laid-out alias shares it.
    content: Arc<str>,
    shaped: Arc<ShapedText>,
}

/// The engine's shaped-text cache: `ShapedTextCache`'s keys and width
/// rules with no lock and no atomic, since only its engine reaches it. A
/// key is hashed once, when it is made, and the map takes that hash as it
/// is ([`KeyHashBuilder`]), so a hit's two lookups (find the slot, then
/// mark it used) hash nothing.
struct ShapeCache {
    map: LruCache<TextKey, CacheEntry, KeyHashBuilder>,
}

impl ShapeCache {
    fn new(capacity: NonZeroUsize) -> Self {
        Self {
            map: LruCache::with_hasher(capacity, KeyHashBuilder::default()),
        }
    }

    /// Where the shape for `key` is held, if it is: first the `Unbounded`
    /// entry, when it is exactly the shape `key`'s width would produce
    /// ([`ShapedText::fits`]), then `key` itself.
    fn find(&self, key: TextKey, content: &str, style: &TextStyle) -> Option<TextKey> {
        let width = key.width();
        if width != WidthKey::Unbounded {
            let unbounded = key.with_width(WidthKey::Unbounded);
            let shared = self.map.peek(&unbounded).is_some_and(|entry| {
                &*entry.content == content && entry.shaped.fits(style, width.shaping_width())
            });
            if shared {
                return Some(unbounded);
            }
        }
        self.map
            .peek(&key)
            .is_some_and(|entry| &*entry.content == content)
            .then_some(key)
    }

    /// The shape under `slot`, marked most recently used.
    fn get(&mut self, slot: TextKey) -> Option<&Arc<ShapedText>> {
        self.map.get(&slot).map(|entry| &entry.shaped)
    }

    /// Store `shaped`, made for `key`'s request in `style` (the shaping
    /// style), as `ShapedTextCache::insert` does: under `Unbounded` when it
    /// is the unbounded shape, else under `key` and its laid-out alias.
    /// Returns the slot it went under.
    fn insert(
        &mut self,
        key: TextKey,
        content: &str,
        style: &TextStyle,
        shaped: Arc<ShapedText>,
    ) -> TextKey {
        let (target, alias) = match key.width().shaping_width() {
            Some(width) if shaped.equals_unbounded_shape(style, Some(width)) => {
                (key.with_width(WidthKey::Unbounded), None)
            }
            Some(width) => {
                let alias = shaped
                    .laid_out_alias(style, width)
                    .map(|laid_out| key.with_width(WidthKey::for_request(style, Some(laid_out))))
                    .filter(|alias| *alias != key);
                (key, alias)
            }
            None => (key, None),
        };
        let content: Arc<str> = Arc::from(content);
        if let Some(alias) = alias {
            self.map.put(
                alias,
                CacheEntry {
                    content: Arc::clone(&content),
                    shaped: Arc::clone(&shaped),
                },
            );
        }
        // Last, so it is the most recent entry and outlives the alias.
        self.map.put(target, CacheEntry { content, shaped });
        target
    }
}

/// In debug builds, the thread that first used the engine; every later
/// use from another thread asserts.
#[derive(Debug, Default)]
struct DebugOwner {
    #[cfg(debug_assertions)]
    thread: Option<std::thread::ThreadId>,
}

impl DebugOwner {
    #[inline]
    fn check(&mut self) {
        #[cfg(debug_assertions)]
        {
            thread_local! {
                static THIS_THREAD: std::thread::ThreadId = std::thread::current().id();
            }
            let current = THIS_THREAD.with(|id| *id);
            let owner = *self.thread.get_or_insert(current);
            assert!(
                owner == current,
                "TextEngine used from a second thread: an engine belongs to the thread that \
                 first used it"
            );
        }
    }
}

/// An owned text engine: fonts, styles and shapes for one thread, with no
/// lock.
///
/// Built from a [`FontLibrary`] ([`Self::new`]). `Send`, so it can be built
/// on one thread and handed to the thread that uses it, but not `Sync`:
/// the first thread that uses it owns it, which debug builds assert.
pub struct TextEngine {
    fonts: CosmicFontSystem,
    styles: Vec<ResolvedStyle>,
    families: Vec<FamilyState>,
    cache: ShapeCache,
    /// The styles `fonts` has matched: how font-match scans are counted.
    ledger: FontMatchLedger,
    /// Plain counts: only this engine's thread writes them.
    counters: TextCounters,
    /// The faces shapes have used, sorted by key.
    faces: Vec<(FaceKey, RasterFont)>,
    /// The last snapshot of `faces` handed out, and whether a face has
    /// been resolved since.
    published: RasterFonts,
    faces_changed: bool,
    library_generation: u64,
    /// Whether [`Self::prewarm`] has run: from then on, a scan inside a
    /// shape is an undeclared style's.
    prewarmed: bool,
    undeclared_scans: u32,
    /// The numeric tables of the styles prewarm declared, as they land.
    numeric: NumericTables,
    /// Each glyph key's raster box, for the ink box of a shape.
    bounds: GlyphBounds,
    owner: DebugOwner,
    /// Not `Sync`: shared references would let two threads in.
    not_sync: PhantomData<Cell<()>>,
}

impl TextEngine {
    /// An engine over a clone of `library`'s fonts, whose face ids are the
    /// library's.
    #[must_use]
    pub fn new(library: &FontLibrary) -> Self {
        Self {
            fonts: library.font_system(),
            styles: Vec::new(),
            families: Vec::new(),
            cache: ShapeCache::new(
                NonZeroUsize::new(SHAPE_CACHE_CAPACITY).expect("a nonzero capacity"),
            ),
            ledger: FontMatchLedger::default(),
            counters: TextCounters::default(),
            faces: Vec::new(),
            published: RasterFonts::default(),
            faces_changed: false,
            library_generation: library.generation(),
            prewarmed: false,
            undeclared_scans: 0,
            numeric: NumericTables::new(library.numeric_store()),
            bounds: GlyphBounds::new(),
            owner: DebugOwner::default(),
            not_sync: PhantomData,
        }
    }

    /// Register `style` and return its id: the same id for an equal style.
    /// A scan of the registered styles, meant for setup and for the theme,
    /// not per tick. Resolves the style's family on first sight.
    ///
    /// # Panics
    ///
    /// Past 65,536 distinct styles.
    pub fn style(&mut self, style: &TextStyle) -> StyleId {
        self.owner.check();
        if let Some(index) = self.styles.iter().position(|known| known.style == *style) {
            return StyleId(index as u16);
        }
        let status = style
            .shape
            .family
            .map_or(FamilyStatus::Installed, |family| {
                let index = self.family_index(family);
                self.families[index].status
            });
        let Ok(id) = u16::try_from(self.styles.len()) else {
            panic!("TextEngine: more than {} styles", u16::MAX as usize + 1);
        };
        self.styles.push(ResolvedStyle {
            style: *style,
            status,
            numeric: self.numeric.key_for(style),
        });
        StyleId(id)
    }

    /// The style registered as `id`.
    #[must_use]
    pub fn text_style(&self, id: StyleId) -> &TextStyle {
        &self.styles[id.index()].style
    }

    /// Whether the family of the style registered as `id` is installed.
    #[must_use]
    pub fn family_status(&self, id: StyleId) -> FamilyStatus {
        self.styles[id.index()].status
    }

    /// The numeric table of the style registered as `id`, once its face's
    /// table has landed ([`Self::drain_numeric`]): for a numeric style
    /// ([`TextShaping::Numeric`]) with no letter spacing whose spec a
    /// prewarm declared. `None` until then and for every other style: take
    /// [`Self::shape`].
    ///
    /// [`NumericFace::place`] lays an accepted string out as
    /// [`Self::shape`] lays it out with no width (`max_width` `None`), at
    /// the style's size times the scale. Reading the table allocates
    /// nothing and shapes nothing.
    #[inline]
    #[must_use]
    pub fn numeric(&self, id: StyleId) -> Option<&NumericFace> {
        self.styles[id.index()]
            .numeric
            .and_then(|key| self.numeric.get(key))
    }

    /// Take the numeric tables proved since the last call. Call it at frame
    /// start: when nothing landed it is one load of the store's count and a
    /// compare. Returns whether a table landed.
    #[inline]
    pub fn drain_numeric(&mut self) -> bool {
        self.owner.check();
        self.numeric.pending() && self.numeric.drain()
    }

    /// The shape of `text` in the style registered as `id`, at `max_width`
    /// logical pixels, shaped at `scale`; see [`Self::shape_style`].
    pub fn shape(
        &mut self,
        text: &str,
        id: StyleId,
        max_width: Option<f32>,
        scale: f32,
    ) -> &Arc<ShapedText> {
        let style = self.styles[id.index()].style;
        self.shape_style(text, &style, max_width, scale)
    }

    /// The shape of `text` in `style` at `max_width` logical pixels, shaped
    /// at `scale` (font size, letter spacing and width multiplied by it).
    ///
    /// A hit hashes the text once, takes no lock, allocates nothing and
    /// shapes nothing. A miss shapes once and keeps the shape under the
    /// same keys and width lanes as the old core's cache.
    pub fn shape_style(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> &Arc<ShapedText> {
        self.owner.check();
        let key = TextKey::scaled(text, style, max_width, scale);
        let slot = match self.cache.find(key, text, style) {
            Some(slot) => slot,
            None => self.shape_miss(key, text, style, max_width, scale),
        };
        self.cache
            .get(slot)
            .expect("the slot was just found or filled")
    }

    #[cold]
    fn shape_miss(
        &mut self,
        key: TextKey,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> TextKey {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        let max_width = max_width.map(|width| width * scale);
        if self.ledger.observe(&scaled) && self.prewarmed {
            self.undeclared_scans += 1;
            if self.undeclared_scans == 1 {
                tracing::warn!(
                    family = scaled.shape.family.map_or("(default)", FontFamily::name),
                    weight = scaled.shape.weight.to_numeric(),
                    "a style no prewarm declared scanned the font database inside a shape; \
                     declare it (FontSpec) so its first frame does not pay the scan"
                );
            }
        }
        let buffer = TextBuffer::new(&mut self.fonts, text, &scaled, max_width);
        self.counters.shape_invocations += 1;
        let mut shaped = ShapedText::from_buffer(&buffer);
        self.note_faces(&shaped);
        shaped.ink = self.bounds.ink_of(&shaped, &self.faces);
        if let Some(family) = scaled.shape.family {
            self.note_family(family, &shaped);
        }
        self.cache.insert(key, text, &scaled, Arc::new(shaped))
    }

    /// Prewarm one declared style ([`Self::prewarm`], in `prewarm.rs`,
    /// which reads the clock: this file reads none). `lap` is called before
    /// the scan and after each part (scan, face, plan). Returns the face,
    /// whether the engine scanned, and whether the face was new to it.
    pub(crate) fn prewarm_style(
        &mut self,
        spec: &FontSpec,
        mut lap: impl FnMut(),
    ) -> (Option<FaceKey>, bool, bool) {
        self.owner.check();
        let style = spec.text_style();
        let attrs = text_style_to_attrs(&style);
        lap();
        let scanned = self.ledger.observe(&style);
        let matches = self.fonts.get_font_matches(&attrs);
        lap();
        // The face a shape's first word takes, found as cosmic finds it:
        // the family's face, else its fallback lists. Latin text has no
        // script fallback.
        let face = FontFallbackIter::new(
            &mut self.fonts,
            &matches,
            &[&attrs.family],
            &[],
            PREWARM_SAMPLE,
            attrs.weight,
        )
        .next()
        .map(|font| FaceKey {
            id: font.id(),
            weight: attrs.weight,
        });
        // A numeric style's face is proved off this thread; its styles
        // take the table once it lands.
        if spec.shaping == TextShaping::Numeric
            && let Some(face) = face
        {
            self.numeric.declare(&self.fonts, *spec, face);
            for resolved in &mut self.styles {
                resolved.numeric = self.numeric.key_for(&resolved.style);
            }
        }
        lap();
        let buffer = TextBuffer::new(&mut self.fonts, PREWARM_SAMPLE, &style, None);
        lap();
        self.counters.shape_invocations += 1;
        let face_new = face.is_some_and(|face| {
            self.faces
                .binary_search_by_key(&face, |(key, _)| *key)
                .is_err()
        });
        let shaped = ShapedText::from_buffer(&buffer);
        self.note_faces(&shaped);
        if let Some(family) = spec.family {
            self.note_family(family, &shaped);
        }
        (face, scanned, face_new)
    }

    /// From now on, a scan inside a shape is an undeclared style's.
    pub(crate) fn mark_prewarmed(&mut self) {
        self.prewarmed = true;
    }

    /// Caret x offsets of `text` at each grapheme boundary, start and end
    /// included, read from `shaped` (`text`'s shape): no shaping. They
    /// follow the painted glyphs of the first line, letter spacing
    /// included. For a shape cut short with an ellipsis, the stops past the
    /// cut are the ellipsis's. Allocates only for text holding a paragraph
    /// separator.
    pub fn caret_stops(&self, shaped: &ShapedText, text: &str, out: &mut Vec<f32>) {
        out.clear();
        let guarded = guard_paragraph_separators(text, true);
        let line = shaped.glyph_runs.first();
        push_caret_stops(text, out, |byte_index| {
            line.map_or(0.0, |run| {
                caret_x_in_line(
                    run.glyphs.iter().map(PositionedGlyph::layout),
                    &guarded,
                    byte_index,
                )
            })
        });
    }

    /// The faces this engine has shaped with, for a raster thread: one
    /// snapshot, republished only after a shape used a new face.
    pub fn raster_fonts(&mut self) -> RasterFonts {
        self.owner.check();
        if self.faces_changed {
            self.published = RasterFonts(self.faces.iter().cloned().collect());
            self.faces_changed = false;
        }
        self.published.clone()
    }

    /// The families this engine's styles and shapes named that no face
    /// carries, in the order first seen.
    pub fn missing_families(&self) -> impl Iterator<Item = FontFamily> + '_ {
        self.families
            .iter()
            .filter(|state| state.status == FamilyStatus::Missing)
            .map(|state| state.family)
    }

    /// The face cosmic-text shaped a missing `family` in, once a shape in
    /// it drew a glyph.
    #[must_use]
    pub fn fallback_face(&self, family: FontFamily) -> Option<&str> {
        self.families
            .iter()
            .find(|state| state.family == family)
            .and_then(|state| state.fallback.as_deref())
    }

    /// Shapes made (one per miss; an ellipsis search is one) and text
    /// locks taken, which is none: no lock exists.
    #[must_use]
    pub const fn counters(&self) -> TextCounters {
        self.counters
    }

    /// Font-match scans shapes made after [`Self::prewarm`]: styles no
    /// declaration named, each of which paid a scan inside a shape. The
    /// first is warned about. cosmic-text's match cache clears itself at
    /// 256 keys, and the next miss of a declared style then scans again:
    /// it is counted here and warned as undeclared too, so the count is of
    /// in-frame scans, not strictly of undeclared styles.
    #[must_use]
    pub const fn undeclared_scans(&self) -> u32 {
        self.undeclared_scans
    }

    /// The library generation this engine was built at
    /// ([`FontLibrary::generation`]): older than the library's after a font
    /// load, and the engine is then rebuilt.
    #[must_use]
    pub const fn library_generation(&self) -> u64 {
        self.library_generation
    }

    /// Record the faces `shaped` drew with that the engine had not seen.
    fn note_faces(&mut self, shaped: &ShapedText) {
        let mut last = None;
        for glyph in shaped.glyph_runs.iter().flat_map(|run| &run.glyphs) {
            let glyph = glyph.layout();
            let face = FaceKey {
                id: glyph.font_id,
                weight: glyph.font_weight,
            };
            if last == Some(face) {
                continue;
            }
            last = Some(face);
            if let Err(at) = self.faces.binary_search_by_key(&face, |(key, _)| *key)
                && let Some(font) = self.fonts.get_font(face.id, face.weight)
            {
                self.faces.insert(at, (face, RasterFont(font)));
                self.faces_changed = true;
            }
        }
    }

    /// Report a missing `family` once per engine, naming the face its first
    /// glyph was drawn in.
    fn note_family(&mut self, family: FontFamily, shaped: &ShapedText) {
        let index = self.family_index(family);
        let state = &mut self.families[index];
        if state.status == FamilyStatus::Installed || state.fallback.is_some() {
            return;
        }
        let Some(glyph) = shaped.glyph_runs.iter().flat_map(|run| &run.glyphs).next() else {
            return;
        };
        let face = self.fonts.db().face(glyph.layout().font_id).map_or_else(
            || String::from("an unknown face"),
            |face| {
                face.families
                    .first()
                    .map_or_else(|| face.post_script_name.clone(), |(name, _)| name.clone())
            },
        );
        tracing::warn!(
            family = family.name(),
            fallback = face.as_str(),
            "font family not installed; its text is shaped in a fallback face"
        );
        state.fallback = Some(face);
        state.reports += 1;
    }

    /// `family`'s slot, resolved against the font database on first sight.
    fn family_index(&mut self, family: FontFamily) -> usize {
        if let Some(index) = self
            .families
            .iter()
            .position(|state| state.family == family)
        {
            return index;
        }
        self.families.push(FamilyState {
            family,
            status: family_status(self.fonts.db(), family),
            fallback: None,
            reports: 0,
        });
        self.families.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TextMeasurer;
    use crate::buffer_cache::PhysicalPositionedGlyph;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled, tuffy};
    use crate::style::TextOverflow;
    use kui_types::Color;

    fn shapes(engine: &TextEngine) -> u64 {
        engine.counters().shape_invocations
    }

    /// A fresh shape of `text` in `style` at `width`, bypassing every cache.
    fn fresh(
        library: &FontLibrary,
        text: &str,
        style: &TextStyle,
        width: Option<f32>,
    ) -> ShapedText {
        let mut fonts = library.font_system();
        ShapedText::from_buffer(&TextBuffer::new(&mut fonts, text, style, width))
    }

    fn physical_glyphs(shaped: &ShapedText) -> Vec<PhysicalPositionedGlyph> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| {
                run.glyphs
                    .iter()
                    .map(|glyph| glyph.physical((0.0, run.line_y)))
            })
            .collect()
    }

    fn assert_same_layout(served: &ShapedText, fresh: &ShapedText, what: &str) {
        assert_eq!(served.size, fresh.size, "{what}: size");
        assert_eq!(served.first_baseline, fresh.first_baseline, "{what}");
        assert_eq!(served.last_baseline, fresh.last_baseline, "{what}");
        assert_eq!(
            physical_glyphs(served),
            physical_glyphs(fresh),
            "{what}: glyphs"
        );
    }

    #[test]
    fn the_engine_is_send_and_not_sync() {
        fn send<T: Send>() {}
        send::<TextEngine>();
        // Ambiguous, so this does not compile, once `TextEngine: Sync`.
        trait AmbiguousIfSync<A> {
            fn some_item() {}
        }
        impl<T: ?Sized> AmbiguousIfSync<()> for T {}
        impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}
        <TextEngine as AmbiguousIfSync<_>>::some_item();
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_second_thread_trips_the_owner_check() {
        let library = tuffy();
        // Built here and first used on another thread: that thread owns it.
        let mut engine = TextEngine::new(&library);
        let mut engine = std::thread::spawn(move || {
            let _ = engine.shape_style("first", &TextStyle::default(), None, 1.0);
            engine
        })
        .join()
        .expect("the first user may be any thread");
        let second = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = engine.shape_style("second", &TextStyle::default(), None, 1.0);
        }));
        let payload = second.expect_err("a second thread asserts");
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or_default();
        assert!(message.contains("second thread"), "{message}");
    }

    #[test]
    fn an_owned_engine_shapes_with_no_lock() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = engine.style(&TextStyle::default());
        let before = TextCounters::this_thread();
        for round in 0..2 {
            for index in 0..500 {
                let text = format!("PX {:.2}", index as f64 * 0.37);
                let _ = engine.shape(&text, style, Some(200.0), 1.0);
            }
            assert_eq!(
                shapes(&engine),
                500,
                "round {round}: the second is all hits"
            );
        }
        let work = TextCounters::this_thread().since(before);
        assert_eq!(work.text_lock_acquisitions, 0, "1,000 shapes and hits");
        assert_eq!(work.shape_invocations, 500, "the thread counter is live");
        assert_eq!(engine.counters().text_lock_acquisitions, 0);
        // Control: the old core's measurer takes the counted lock here.
        let measurer =
            TextMeasurer::from_system(crate::TextSystem::with_bundled_fonts([TUFFY], "Tuffy"));
        let before = TextCounters::this_thread();
        let _ = measurer.measure("a legacy miss", &TextStyle::default(), None);
        assert_eq!(
            TextCounters::this_thread()
                .since(before)
                .text_lock_acquisitions,
            1
        );
    }

    #[test]
    fn a_served_shape_equals_a_fresh_shape_at_the_requested_width() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let text = "AAPL 187.42 and a tail that wraps";
        for style in [
            TextStyle::default(),
            TextStyle::default().letter_spacing(0.75),
            TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            TextStyle::default().single_line(),
            TextStyle::default().numeric(),
        ] {
            let natural = engine.shape_style(text, &style, None, 1.0).size.width;
            for width in [
                natural,
                natural + 37.0,
                natural - 1.0,
                natural / 2.0,
                0.0,
                natural,
            ] {
                for scale in [1.0, 2.0] {
                    let served = Arc::clone(engine.shape_style(text, &style, Some(width), scale));
                    let mut scaled = style;
                    scaled.font_size *= scale;
                    scaled.shape.letter_spacing *= scale;
                    let reference = fresh(&library, text, &scaled, Some(width * scale));
                    assert_same_layout(&served, &reference, &format!("{style:?} {width} x{scale}"));
                }
            }
        }
    }

    #[test]
    fn a_label_that_fits_is_one_entry_for_every_width() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let first = Arc::clone(engine.shape_style("label 7", &style, Some(400.0), 1.0));
        for step in 0..100 {
            let served = engine.shape_style("label 7", &style, Some(401.0 + step as f32), 1.0);
            assert!(Arc::ptr_eq(served, &first));
        }
        assert_eq!(shapes(&engine), 1);
        assert_eq!(engine.cache.map.len(), 1);
        // A hit compares the text, not only its hash.
        let other = engine.shape_style("label 8", &style, Some(400.0), 1.0);
        assert!(!Arc::ptr_eq(other, &first));
        assert_eq!(shapes(&engine), 2);
    }

    #[test]
    fn style_ids_name_one_style_each() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let id = engine.style(&base);
        assert_eq!(engine.style(&base), id, "an equal style is the same id");
        let red = engine.style(&base.color(Color::RED));
        assert_ne!(red, id, "a paint field is part of the style");
        assert_eq!(engine.text_style(red).color, Color::RED);
        assert_eq!((id.index(), red.index()), (0, 1), "dense");
        let by_id = Arc::clone(engine.shape("AAPL", id, None, 1.0));
        assert!(Arc::ptr_eq(
            engine.shape_style("AAPL", &base, None, 1.0),
            &by_id
        ));
        assert!(
            Arc::ptr_eq(engine.shape("AAPL", red, None, 1.0), &by_id),
            "colour does not change a shape"
        );
        assert_eq!(shapes(&engine), 1);
    }

    #[test]
    fn engines_from_one_library_agree_on_face_ids() {
        let faces = |first: &'static [u8], second: &'static [u8]| {
            let library = bundled()
                .font_data(first)
                .font_data(second)
                .font_data(PLEX_ITALIC)
                .default_family("Tuffy")
                .build();
            let ids = |engine: &mut TextEngine| -> Vec<fontdb::ID> {
                [
                    TextStyle::default(),
                    TextStyle::default().font_family("IBM Plex Sans"),
                ]
                .iter()
                .flat_map(|style| {
                    let shaped = engine.shape_style("AAPL 123.45", style, None, 1.0);
                    physical_glyphs(shaped)
                        .into_iter()
                        .map(|glyph| glyph.cache_key.font_id)
                })
                .collect()
            };
            let one = ids(&mut TextEngine::new(&library));
            let two = ids(&mut TextEngine::new(&library));
            (library, one, two)
        };
        let (library, one, two) = faces(TUFFY, PLEX);
        assert_eq!(one, two, "two engines, one library");
        let names: Vec<_> = one
            .iter()
            .map(|id| {
                library
                    .db
                    .face(*id)
                    .expect("a library face")
                    .post_script_name
                    .clone()
            })
            .collect();
        assert!(names.iter().any(|name| name.contains("Tuffy")), "{names:?}");
        assert!(
            names.iter().any(|name| name.contains("IBMPlex")),
            "{names:?}"
        );
        // Control: a library that loaded the faces in another order gives
        // them other ids, so equal ids are not a given.
        let (_, swapped, _) = faces(PLEX, TUFFY);
        assert_ne!(one, swapped);
    }

    #[test]
    fn a_missing_family_is_reported_once() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let jetbrains = TextStyle::default().font_family("JetBrains Mono");
        let id = engine.style(&jetbrains);
        assert_eq!(engine.family_status(id), FamilyStatus::Missing);
        let installed = engine.style(&TextStyle::default().font_family("Tuffy"));
        assert_eq!(engine.family_status(installed), FamilyStatus::Installed);
        let missing: Vec<_> = engine.missing_families().collect();
        assert_eq!(
            missing,
            [FontFamily::intern("JetBrains Mono")],
            "listed before any shape"
        );
        assert_eq!(
            engine.fallback_face(missing[0]),
            None,
            "named by the first shape"
        );

        let _ = engine.shape("", id, None, 1.0);
        for index in 0..10 {
            let text = format!("AAPL {index}.45");
            let served = Arc::clone(engine.shape(&text, id, None, 1.0));
            let reference = fresh(&library, &text, &TextStyle::default(), None);
            assert_same_layout(&served, &reference, "the shape is the fallback's");
        }
        let _ = engine.shape("AAPL 1", installed, None, 1.0);
        let state = &engine.families[0];
        assert_eq!(state.reports, 1, "one report per engine");
        assert_eq!(engine.fallback_face(missing[0]), Some("Tuffy"));
        assert_eq!(engine.missing_families().count(), 1);
    }

    #[test]
    fn caret_stops_need_no_shape() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let mut stops = Vec::new();
        for (text, style) in [
            ("e\u{301}b caret", TextStyle::default()),
            ("ab\u{2029}cd", TextStyle::default().max_lines(1)),
            ("ab\u{2029}cd", TextStyle::default()),
            ("", TextStyle::default()),
        ] {
            let shaped = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            let before = (shapes(&engine), TextCounters::this_thread());
            engine.caret_stops(&shaped, text, &mut stops);
            assert_eq!(shapes(&engine), before.0, "{text:?}");
            assert_eq!(
                TextCounters::this_thread().since(before.1),
                TextCounters::default()
            );
            let legacy = TextBuffer::new(&mut fonts, text, &style, None).caret_offsets(text);
            assert_eq!(stops, legacy, "{text:?}: the old core's stops");
        }
        // Tracked text: a stop sits at the end of the glyph before it, so
        // stop `i` moves by the `i - 1` gaps before that glyph.
        let text = "caret 12";
        let plain = Arc::clone(engine.shape_style(text, &TextStyle::default(), None, 1.0));
        let mut untracked = Vec::new();
        engine.caret_stops(&plain, text, &mut untracked);
        let tracked = TextStyle::default().letter_spacing(0.75);
        let tracked = Arc::clone(engine.shape_style(text, &tracked, None, 1.0));
        engine.caret_stops(&tracked, text, &mut stops);
        assert_eq!((stops.len(), untracked.len()), (9, 9));
        for (index, (ours, plain)) in stops.iter().zip(&untracked).enumerate() {
            let expected = plain + 0.75 * index.saturating_sub(1) as f32;
            assert!(
                (ours - expected).abs() < 1e-3,
                "stop {index}: {ours} against {expected}"
            );
        }
        // The measured width is the end stop rounded up to a whole pixel.
        assert_eq!(tracked.width(), stops[8].ceil());
        assert!(
            stops[8] > untracked[8] + 5.0,
            "anchor: tracking moved the end"
        );
        // A shape of other text: its first cluster (`é`, two bytes) ends
        // inside the caller's `é`, so the stop takes the cluster's edge.
        let other = Arc::clone(engine.shape_style("\u{e9}a", &TextStyle::default(), None, 1.0));
        engine.caret_stops(&other, "a\u{e9}b", &mut stops);
        assert_eq!(stops.len(), 4);
        assert_eq!(stops[1], stops[0], "byte 1 takes the first cluster's edge");
        assert!(stops[2] > stops[1]);
        // Control: the old core's measurer shapes on every caret query.
        let measurer =
            TextMeasurer::from_system(crate::TextSystem::with_bundled_fonts([TUFFY], "Tuffy"));
        let before = TextCounters::this_thread();
        let _ = measurer.caret_offsets("caret", &TextStyle::default(), None);
        let _ = measurer.caret_offsets("caret", &TextStyle::default(), None);
        assert_eq!(
            TextCounters::this_thread().since(before).shape_invocations,
            2
        );
    }

    #[test]
    fn raster_fonts_republish_only_for_a_new_face() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&library);
        assert!(engine.raster_fonts().is_empty());
        let _ = engine.shape_style("AAPL", &TextStyle::default(), None, 1.0);
        let first = engine.raster_fonts();
        assert_eq!(first.len(), 1);
        let _ = engine.shape_style("AAPL", &TextStyle::default(), None, 1.0);
        let _ = engine.shape_style("MSFT", &TextStyle::default(), None, 1.0);
        assert!(engine.raster_fonts().same_snapshot(&first), "no new face");
        let plex = TextStyle::default().font_family("IBM Plex Sans");
        let shaped = Arc::clone(engine.shape_style("MSFT", &plex, None, 1.0));
        let second = engine.raster_fonts();
        assert!(!second.same_snapshot(&first));
        assert_eq!(second.len(), 2);
        for glyph in physical_glyphs(&shaped) {
            let font = second
                .for_glyph(&glyph.cache_key)
                .expect("a handed-over face");
            assert!(font.as_swash().charmap().map('M') != 0);
        }
    }

    /// The cache hit path: a hit here looks the key up twice (a `peek` to
    /// find the slot, a `get` to mark it used) where the old cache looks it
    /// up once, under its lock. This times both hit paths, per width lane,
    /// on one thread. Timed, so ignored by default; run it on a quiet
    /// machine with the bench profile:
    /// `cargo test --profile bench -p kui-text --lib -- --ignored --nocapture the_hit_path`.
    /// With `KUI_TEXT_HIT_RATIO_MAX` set (say `1.0`), it fails when a
    /// lane's engine/old ratio is over that bound; unset, it only prints.
    #[test]
    #[ignore = "timed: run on a quiet machine with the bench profile"]
    fn the_hit_path_against_the_old_cache() {
        use crate::shaped_text_cache::shape_cached;
        use std::hint::black_box;
        use std::time::Instant;
        const ROUNDS: usize = 400;
        const REPEATS: usize = 7;
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let system = std::sync::Mutex::new(crate::TextSystem::with_bundled_fonts([TUFFY], "Tuffy"));
        let old = crate::ShapedTextCache::new();
        let style = TextStyle::default();
        let bound: Option<f64> = std::env::var("KUI_TEXT_HIT_RATIO_MAX")
            .ok()
            .map(|max| max.parse().expect("KUI_TEXT_HIT_RATIO_MAX is a number"));
        let texts: Vec<String> = (0..256)
            .map(|index| format!("PX {:.2}", 100.0 + index as f64 * 0.37))
            .collect();
        // Unbounded; a width the text fits (shares the unbounded entry); a
        // width it wraps at (its own entry, after a miss on the unbounded).
        for (lane, width) in [
            ("unbounded", None),
            ("fits", Some(1_000.0)),
            ("wraps", Some(30.0)),
        ] {
            for text in &texts {
                let _ = engine.shape_style(text, &style, width, 1.0);
                let _ = shape_cached(&system, &old, text, &style, width, 1.0);
            }
            let shapes = (
                engine.counters().shape_invocations,
                TextCounters::this_thread(),
            );
            let ns = |hit: &mut dyn FnMut(&str) -> f32| {
                let mut best = f64::MAX;
                for _ in 0..REPEATS {
                    let started = Instant::now();
                    for _ in 0..ROUNDS {
                        for text in &texts {
                            black_box(hit(black_box(text)));
                        }
                    }
                    let per_hit =
                        started.elapsed().as_nanos() as f64 / (ROUNDS * texts.len()) as f64;
                    best = best.min(per_hit);
                }
                best
            };
            let new = ns(&mut |text| engine.shape_style(text, &style, width, 1.0).width());
            let legacy =
                ns(&mut |text| shape_cached(&system, &old, text, &style, width, 1.0).width());
            assert_eq!(
                engine.counters().shape_invocations,
                shapes.0,
                "{lane}: all hits"
            );
            assert_eq!(
                TextCounters::this_thread()
                    .since(shapes.1)
                    .shape_invocations,
                0
            );
            let ratio = new / legacy;
            println!(
                "hit {lane:>9}: engine {new:6.1} ns, old cache {legacy:6.1} ns, engine/old {ratio:.2}"
            );
            if let Some(max) = bound {
                assert!(ratio <= max, "{lane}: engine/old {ratio:.2} is over {max}");
            }
        }
    }
}
