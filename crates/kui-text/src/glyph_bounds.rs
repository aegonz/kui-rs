//! Each glyph key's raster box, measured once when a shape first uses the
//! key, and a shape's ink box made from them ([`crate::ShapedText::ink`]).
//!
//! A face's own bounding box (`head`) is no bound on what its glyphs
//! raster to: hinting moves the parts of composite glyphs past it (IBM
//! Plex Sans `Ǻ` at 9 px, by about 3 px), and some faces' boxes are wrong
//! outright (Helvetica Bold's `Ǻ` passes its `head` box by 0.2 em). So the
//! box is measured per key, from the outline the rasterizer draws.

use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::raster::{FaceKey, GlyphRasterizer, RasterFont};
use crate::{GlyphKey, ShapedText};

/// The glyph keys an engine's [`GlyphBounds`] holds before it starts
/// again: at about 48 bytes a key, under half a megabyte.
pub(crate) const GLYPH_BOUNDS_CAPACITY: usize = 8_192;

/// An engine's raster boxes by glyph key ([`GlyphRasterizer::ink_box`]).
///
/// It lives as long as its engine: an engine is rebuilt when its font
/// library changes, so a key never outlives the face it names. It holds at
/// most its capacity of keys: the miss that would pass it clears the map
/// first, and later shapes measure their keys again. A shape keeps the ink
/// box it was given, so a clear changes no shape already made.
pub(crate) struct GlyphBounds {
    rasterizer: GlyphRasterizer,
    boxes: FxHashMap<GlyphKey, Option<[i32; 4]>>,
    capacity: usize,
    /// Keys measured: one per miss.
    pub(crate) measured: u64,
    /// Times the map was full and started again.
    pub(crate) clears: u64,
}

impl GlyphBounds {
    /// An empty map of [`GLYPH_BOUNDS_CAPACITY`] keys at most.
    pub(crate) fn new() -> Self {
        Self::with_capacity(GLYPH_BOUNDS_CAPACITY)
    }

    /// An empty map of `capacity` keys at most. It allocates as it fills.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            rasterizer: GlyphRasterizer::new(),
            boxes: FxHashMap::with_hasher(FxBuildHasher),
            capacity: capacity.max(1),
            measured: 0,
            clears: 0,
        }
    }

    /// The ink box of `shaped`'s displayed glyphs ([`ShapedText::ink`]),
    /// measuring each key the map does not hold against its face in
    /// `faces` (sorted by key, as the engine keeps them). A glyph whose
    /// face is not there draws nothing: a raster thread finds no face for
    /// it either.
    ///
    /// Keys the map holds cost one hash lookup each and no allocation.
    pub(crate) fn ink_of(
        &mut self,
        shaped: &ShapedText,
        faces: &[(FaceKey, RasterFont)],
    ) -> Option<[i32; 4]> {
        let mut ink: Option<[i32; 4]> = None;
        for run in shaped.displayed_runs() {
            for (key, [x, y]) in run.located() {
                let held = match self.boxes.get(&key) {
                    Some(held) => *held,
                    None => self.measure(key, faces),
                };
                let Some([left, top, right, bottom]) = held else {
                    continue;
                };
                let glyph = [x + left, y + top, x + right, y + bottom];
                ink = Some(ink.map_or(glyph, |held| union(held, glyph)));
            }
        }
        ink
    }

    /// Measure `key` and keep its box, clearing the map first when it is
    /// full.
    #[cold]
    fn measure(&mut self, key: GlyphKey, faces: &[(FaceKey, RasterFont)]) -> Option<[i32; 4]> {
        let measured = faces
            .binary_search_by_key(&key.face(), |(face, _)| *face)
            .ok()
            .and_then(|at| self.rasterizer.ink_box(&faces[at].1, key));
        if self.boxes.len() >= self.capacity {
            self.boxes.clear();
            self.clears += 1;
        }
        self.boxes.insert(key, measured);
        self.measured += 1;
        measured
    }

    /// The keys held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.boxes.len()
    }
}

/// The smallest box holding `a` and `b`.
fn union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use cosmic_text::CacheKeyFlags;

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::raster::RasterImage;
    use crate::{FontLibrary, FontWeight, TextEngine, TextOverflow, TextStyle};

    /// Counts this thread's allocations, so a lookup can be held to none.
    struct Counting;

    thread_local! {
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    }

    fn note_allocation() {
        // `try_with`: the allocator also runs while thread-locals are torn
        // down.
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
    }

    // SAFETY: every call forwards to `System` unchanged; the counter only
    // reads a const-initialized thread-local, which never allocates.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note_allocation();
            // SAFETY: the caller's contract is passed through.
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            note_allocation();
            // SAFETY: the caller's contract is passed through.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note_allocation();
            // SAFETY: the caller's contract is passed through.
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: the caller's contract is passed through.
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    fn allocations() -> u64 {
        ALLOCATIONS.with(Cell::get)
    }

    /// Composites, accents, descenders, bars and braces, and the ASCII
    /// range.
    fn inky() -> Vec<String> {
        vec![
            "ÅÉÎõü gjpqy |}{ Ǻ".to_owned(),
            "AAPL 123.45 Wg@&%".to_owned(),
            (0x21u8..0x7f).map(char::from).collect(),
        ]
    }

    /// Tuffy (the default, with no italic face), IBM Plex Sans and its
    /// italic.
    fn three_faces() -> FontLibrary {
        bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build()
    }

    /// The box `key` rasters into, read from the drawn image.
    fn drawn(
        rasterizer: &mut GlyphRasterizer,
        image: &mut RasterImage,
        font: &RasterFont,
        key: GlyphKey,
    ) -> Option<[i32; 4]> {
        if !rasterizer.rasterize_key(font, key, image) {
            return None;
        }
        let ([x, y], [w, h]) = (image.offset(), image.size().map(|v| v as i32));
        (w > 0 && h > 0).then_some([x, y, x + w, y + h])
    }

    #[derive(Default)]
    struct Seen {
        keys: usize,
        inked: usize,
        unhinted: usize,
        slanted: usize,
        binned: usize,
        color: usize,
    }

    /// Every key of `texts` shaped in `styles` at `sizes` and `scales`,
    /// hinted and not: the measured box is the drawn box.
    fn check(
        engine: &mut TextEngine,
        styles: &[TextStyle],
        sizes: &[f32],
        scales: &[f32],
        texts: &[String],
        seen: &mut Seen,
    ) {
        let (mut measure, mut draw) = (GlyphRasterizer::new(), GlyphRasterizer::new());
        let mut image = RasterImage::new();
        let mut done = rustc_hash::FxHashSet::default();
        for &scale in scales {
            for &size in sizes {
                for style in styles {
                    let style = style.font_size(size);
                    for text in texts {
                        let shaped = engine.shape_style(text, &style, None, scale).clone();
                        let fonts = engine.raster_fonts();
                        for run in shaped.glyph_runs() {
                            for (key, _) in run.located() {
                                let mut unhinted = key.cache_key();
                                unhinted.flags |= CacheKeyFlags::DISABLE_HINTING;
                                for key in [key, GlyphKey::new(unhinted)] {
                                    if !done.insert(key) {
                                        continue;
                                    }
                                    let font = fonts.for_key(key).expect("a resolved face");
                                    let theirs = drawn(&mut draw, &mut image, font, key);
                                    let ours = measure.ink_box(font, key);
                                    assert_eq!(ours, theirs, "{key:?} at {size} px x {scale}");
                                    let flags = key.cache_key().flags;
                                    seen.keys += 1;
                                    seen.inked += usize::from(ours.is_some());
                                    seen.unhinted +=
                                        usize::from(flags.contains(CacheKeyFlags::DISABLE_HINTING));
                                    seen.slanted +=
                                        usize::from(flags.contains(CacheKeyFlags::FAKE_ITALIC));
                                    seen.binned +=
                                        usize::from(key.cache_key().x_bin.as_float() != 0.0);
                                    seen.color += usize::from(ours.is_some() && image.is_color());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    const SIZES: [f32; 14] = [
        8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 21.0, 24.0, 28.0, 40.0, 80.0,
    ];

    #[test]
    fn a_key_s_box_is_the_box_it_rasters_into() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let styles = [
            base,
            base.italic(),
            base.weight(FontWeight::Bold),
            base.font_family("IBM Plex Sans"),
            base.font_family("IBM Plex Sans").italic(),
            base.font_family("IBM Plex Sans").letter_spacing(0.27),
        ];
        let mut seen = Seen::default();
        check(
            &mut engine,
            &styles,
            &SIZES,
            &[1.0, 2.0],
            &inky(),
            &mut seen,
        );
        assert!(seen.keys > 10_000, "anchor: {} keys", seen.keys);
        assert!(seen.inked * 10 > seen.keys * 9, "anchor: most keys ink");
        assert!(seen.unhinted * 2 == seen.keys, "half the keys unhinted");
        assert!(
            seen.slanted > 1_000,
            "anchor: synthesized italic ({})",
            seen.slanted
        );
        assert!(
            seen.binned * 2 > seen.keys,
            "anchor: most keys between pixels"
        );
    }

    #[test]
    fn hinting_moves_a_composite_and_its_box_follows() {
        // IBM Plex Sans `Ǻ` at 9 px: hinting moves the ring and accent up,
        // past the face's `head` box (2.9 px measured), so the box comes
        // from the hinted outline, not from the face.
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(9.0);
        let shaped = engine.shape_style("Ǻ", &style, None, 1.0).clone();
        let fonts = engine.raster_fonts();
        let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
        let mut unhinted = key.cache_key();
        unhinted.flags |= CacheKeyFlags::DISABLE_HINTING;
        let font = fonts.for_key(key).expect("a resolved face");
        let mut measure = GlyphRasterizer::new();
        let hinted = measure.ink_box(font, key).expect("ink");
        let plain = measure.ink_box(font, GlyphKey::new(unhinted)).expect("ink");
        assert!(
            hinted[1] <= plain[1] - 2,
            "hinted top {} against unhinted {}",
            hinted[1],
            plain[1]
        );
    }

    /// System faces: Helvetica Bold (whose `head` box its `Ǻ` passes by
    /// 0.2 em, 16 px at 80 px), the system UI face, Menlo, and Apple Color
    /// Emoji (bitmaps: the box is drawn).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_key_s_box_is_the_box_it_rasters_into_in_system_faces() {
        let library = FontLibrary::builder()
            .system_fonts(crate::SystemFonts::Curated)
            .app_family("Helvetica")
            .app_family("Menlo")
            .app_family("Apple Color Emoji")
            .build();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let styles = [
            base.font_family("Helvetica"),
            base.font_family("Helvetica").weight(FontWeight::Bold),
            base.font_family("Menlo"),
            base.font_family("Apple Color Emoji"),
        ];
        for style in &styles {
            let family = style.shape.family.expect("a family");
            assert!(
                engine.missing_families().all(|missing| missing != family),
                "{family:?} is installed"
            );
        }
        let mut texts = inky();
        texts.push("📈😀🔔".to_owned());
        let mut seen = Seen::default();
        check(
            &mut engine,
            &styles,
            &[9.0, 13.0, 24.0, 80.0],
            &[1.0, 2.0],
            &texts,
            &mut seen,
        );
        assert!(seen.keys > 2_000, "anchor: {} keys", seen.keys);
        assert!(seen.color > 0, "anchor: colour glyphs ({})", seen.color);
        assert!(seen.color * 10 < seen.inked, "most glyphs are coverage");

        // Helvetica Bold's `Ǻ` at 80 px rises far above its `A`.
        let bold = base
            .font_family("Helvetica")
            .weight(FontWeight::Bold)
            .font_size(80.0);
        let shaped = engine.shape_style("AǺ", &bold, None, 1.0).clone();
        let fonts = engine.raster_fonts();
        let mut measure = GlyphRasterizer::new();
        let boxes: Vec<_> = shaped.glyph_runs()[0]
            .located()
            .map(|(key, _)| measure.ink_box(fonts.for_key(key).expect("a face"), key))
            .collect();
        let [Some(a), Some(ring)] = boxes[..] else {
            panic!("two inked glyphs: {boxes:?}");
        };
        assert!(
            ring[1] < a[1] - 16,
            "Ǻ's top {} against A's {}",
            ring[1],
            a[1]
        );
    }

    /// The union of the boxes the glyphs of `runs` are drawn into, and
    /// every inked pixel, both from drawing them.
    fn drawn_ink(
        fonts: &crate::RasterFonts,
        runs: &[crate::GlyphRun],
    ) -> (Option<[i32; 4]>, Vec<[i32; 2]>) {
        let mut draw = GlyphRasterizer::new();
        let mut image = RasterImage::new();
        let (mut ink, mut pixels) = (None, Vec::new());
        for run in runs {
            for (key, [x, y]) in run.located() {
                let font = fonts.for_key(key).expect("a resolved face");
                let Some([l, t, r, b]) = drawn(&mut draw, &mut image, font, key) else {
                    continue;
                };
                let glyph = [x + l, y + t, x + r, y + b];
                ink = Some(ink.map_or(glyph, |held| union(held, glyph)));
                let (step, width) = (if image.is_color() { 4 } else { 1 }, r - l);
                for (at, _) in image
                    .pixels()
                    .chunks(step)
                    .enumerate()
                    .filter(|(_, pixel)| pixel[step - 1] > 0)
                {
                    let at = at as i32;
                    pixels.push([x + l + at % width, y + t + at / width]);
                }
            }
        }
        (ink, pixels)
    }

    fn inside(ink: [i32; 4], [x, y]: [i32; 2]) -> bool {
        (ink[0]..ink[2]).contains(&x) && (ink[1]..ink[3]).contains(&y)
    }

    #[test]
    fn a_shape_s_ink_holds_every_pixel_its_displayed_glyphs_draw() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let mut checked = 0;
        for scale in [1.0, 1.5, 2.0] {
            for size in [9.0, 13.0, 24.0] {
                for style in [
                    base,
                    base.italic(),
                    base.font_family("IBM Plex Sans").letter_spacing(0.5),
                ] {
                    let style = style.font_size(size);
                    for text in inky() {
                        for width in [None, Some(60.0)] {
                            let shaped = engine.shape_style(&text, &style, width, scale).clone();
                            let fonts = engine.raster_fonts();
                            let (ink, pixels) = drawn_ink(&fonts, shaped.displayed_runs());
                            assert_eq!(shaped.ink(), ink, "{text:?} at {size} px x {scale}");
                            let ink = ink.expect("inked text");
                            assert!(pixels.iter().all(|&pixel| inside(ink, pixel)));
                            assert!(!pixels.is_empty());
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(checked, 162);

        // Only the displayed lines count.
        let capped = base
            .font_size(16.0)
            .max_lines(2)
            .overflow(TextOverflow::Clip);
        let shaped = engine
            .shape_style(
                "one two three four five six seven eight",
                &capped,
                Some(40.0),
                1.0,
            )
            .clone();
        assert!(
            shaped.glyph_runs().len() > 2,
            "anchor: it wraps past two lines"
        );
        let fonts = engine.raster_fonts();
        let ink = shaped.ink().expect("ink");
        let (_, hidden) = drawn_ink(&fonts, &shaped.glyph_runs()[2..]);
        assert!(hidden.iter().all(|&pixel| !inside(ink, pixel)));
        assert!(!hidden.is_empty(), "anchor: the hidden lines ink");

        for blank in ["", "   "] {
            let shaped = engine.shape_style(blank, &base, None, 1.0);
            assert_eq!(shaped.ink(), None, "{blank:?}");
        }
    }

    #[test]
    fn a_held_key_is_not_measured_again_and_allocates_nothing() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default().font_size(13.0);
        let shaped = engine
            .shape_style("AAPL 123.45 Wg@&% ÅÉÎõü", &style, None, 1.0)
            .clone();
        let fonts = engine.raster_fonts();
        let mut bounds = GlyphBounds::new();
        let first = bounds.ink_of(&shaped, &fonts.0);
        let measured = bounds.measured;
        assert!(measured >= 15, "anchor: {measured} keys measured");
        let before = allocations();
        let again = bounds.ink_of(&shaped, &fonts.0);
        assert_eq!(allocations() - before, 0, "a held key allocates nothing");
        assert_eq!(bounds.measured, measured, "nor is it measured again");
        assert_eq!(again, first);
        assert_eq!(first, shaped.ink(), "what the engine gave the shape");
    }

    #[test]
    fn a_full_map_starts_again_and_keeps_the_ink_right() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default().font_size(13.0);
        let fonts = engine.raster_fonts();
        let mut small = GlyphBounds::with_capacity(5);
        for text in ["abcdefghij", "klmnopqrst", "abcdefghij"] {
            let shaped = engine.shape_style(text, &style, None, 1.0).clone();
            let fonts = engine.raster_fonts();
            assert_eq!(small.ink_of(&shaped, &fonts.0), shaped.ink(), "{text}");
            assert!(small.len() <= 5, "{} keys held", small.len());
        }
        assert!(small.clears >= 5, "anchor: {} clears", small.clears);
        assert_eq!(small.measured, 30, "the third text is measured again");
        drop(fonts);
    }

    /// What a miss costs: measuring a key, against drawing it, and what
    /// a held key costs. Timed, so ignored by default; run in release:
    /// `cargo test --release -p kui-text --lib what_a_miss_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_a_miss_costs() {
        use std::time::Instant;
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let mut keys = Vec::new();
        let mut made = Vec::new();
        for size in [9.0, 13.0, 24.0, 80.0] {
            for style in [
                TextStyle::default(),
                TextStyle::default().font_family("IBM Plex Sans"),
            ] {
                let shaped = engine
                    .shape_style(&inky()[2], &style.font_size(size), None, 1.0)
                    .clone();
                keys.extend(shaped.glyph_runs()[0].located().map(|(key, _)| key));
                made.push(shaped);
            }
        }
        let fonts = engine.raster_fonts();
        let per_key = |time: std::time::Duration| time.as_nanos() as f64 / keys.len() as f64;
        let median = |mut runs: Vec<f64>| {
            runs.sort_by(f64::total_cmp);
            runs[runs.len() / 2]
        };
        let (mut measured, mut drawn, mut held) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..9 {
            let mut measure = GlyphRasterizer::new();
            let start = Instant::now();
            for &key in &keys {
                std::hint::black_box(measure.ink_box(fonts.for_key(key).unwrap(), key));
            }
            measured.push(per_key(start.elapsed()));
            let mut draw = GlyphRasterizer::new();
            let mut image = RasterImage::new();
            let start = Instant::now();
            for &key in &keys {
                std::hint::black_box(draw.rasterize_key(
                    fonts.for_key(key).unwrap(),
                    key,
                    &mut image,
                ));
            }
            drawn.push(per_key(start.elapsed()));
            let mut bounds = GlyphBounds::new();
            for shaped in &made {
                bounds.ink_of(shaped, &fonts.0);
            }
            let start = Instant::now();
            for shaped in &made {
                std::hint::black_box(bounds.ink_of(shaped, &fonts.0));
            }
            held.push(per_key(start.elapsed()));
        }
        eprintln!(
            "{} keys (9, 13, 24, 80 px; Tuffy, Plex; ASCII): measure {:.0} ns a key, draw {:.0} ns a key, held {:.1} ns a glyph",
            keys.len(),
            median(measured),
            median(drawn),
            median(held)
        );
    }
}
