//! Each glyph key's raster box, measured once when a shape first uses the
//! key, and a shape's ink box made from them ([`crate::ShapedText::ink`]).
//!
//! A face's own bounding box (`head`) is no bound on what its glyphs
//! raster to: hinting moves the parts of composite glyphs past it (IBM
//! Plex Sans `Ǻ` at 9 px, by about 3 px), and some faces' boxes are wrong
//! outright (Helvetica Bold's `Ǻ` passes its `head` box by 0.2 em). So the
//! box is measured per key, from the outline the rasterizer draws.
//!
//! What it costs, on the thread that shapes, measured in release
//! (`tests::what_a_miss_costs`, on a busy machine): a held key, a hash
//! lookup (about 20 ns a glyph) and no allocation; a new outline key,
//! about 1.2 µs while its face and size are among the 8 swash keeps
//! hinting set up for, and 8 to 20 µs with about one allocation when they
//! are not (a shape's keys share a face and size, so a shape miss pays
//! that about once); a new colour glyph, which is drawn to be measured,
//! 13 to 23 µs at 13 to 24 px and 0.27 to 0.39 ms at 80 to 160 px. A shape
//! hit measures nothing.
//!
//! Hinted and unhinted keys are two keys, each measured from the outline
//! it rasters to. The engine's shapes are unhinted from 1.5x or past
//! 24 px (F-305): their outlines set no hinting up, so the slow case above
//! is a hinted key's, below 1.5x up to 24 device px.
//!
//! An underline's cuts ([`GlyphBounds::underline_cuts`]) take each
//! glyph's x-extent within the underline's rows from its outline, scaled
//! again: 1 to 2 µs a glyph that reaches them
//! (`tests::what_the_cut_pass_costs`). Scaled on every cut pass, that was
//! 141 µs, 31 % of the first paint's text work, for 100 underlined labels
//! (their shape misses and their cuts): past the 10 % that asks for a map
//! of extents by glyph key and rows. With the map a held extent is a hash
//! lookup (60 to 110 ns a reaching glyph, the box lookups included), and
//! the same first paint cuts in about 45 µs, about 5 % (on a busy
//! machine, whose shape misses read 315 to 1,000 µs).

use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::decoration::{end_run, into_pieces, merge_run};
use crate::raster::{GlyphRasterizer, RasterFont};
use crate::{GlyphKey, ShapedText};

/// The glyph keys an engine's [`GlyphBounds`] holds before it starts
/// again: the full load of 8,192 buckets of 37 bytes, about 303 KB,
/// allocated with the engine.
pub(crate) const GLYPH_BOUNDS_CAPACITY: usize = 7_168;

/// The (glyph key, rows) extents an engine's [`GlyphBounds`] holds before
/// it starts them again: the full load of 2,048 buckets of 37 bytes,
/// about 76 KB, allocated whole at the engine's first cut pass, so an
/// engine that never underlines pays nothing. Only glyphs whose box
/// reaches an underline's rows are held: a face's descenders, at each
/// size, subpixel bin and underline in use.
pub(crate) const BAND_EXTENTS_CAPACITY: usize = 1_792;

/// A glyph key and the rows `[lo, hi]` up from its baseline, their bits:
/// the key of a held extent ([`GlyphRasterizer::band_extent`]).
type BandKey = (GlyphKey, u32, u32);

/// An engine's raster boxes by glyph key ([`GlyphRasterizer::ink_box`]).
///
/// It lives as long as its engine, which keeps one font library that never
/// changes, so a key never outlives the face it names. It holds at
/// most its capacity of keys: the miss that would pass it clears the map
/// first, and later shapes measure their keys again. A shape keeps the ink
/// box it was given, so a clear changes no shape already made.
///
/// It holds the extents of glyphs within an underline's rows the same
/// way, in a map of its own ([`BAND_EXTENTS_CAPACITY`]).
pub(crate) struct GlyphBounds {
    rasterizer: GlyphRasterizer,
    boxes: FxHashMap<GlyphKey, Option<[i32; 4]>>,
    capacity: usize,
    /// Keys measured: one per miss.
    pub(crate) measured: u64,
    /// Times the map was full and started again.
    pub(crate) clears: u64,
    bands: FxHashMap<BandKey, Option<[f32; 2]>>,
    band_capacity: usize,
    /// Extents scaled from an outline: one per miss.
    pub(crate) bands_measured: u64,
    /// Times the extents' map was full and started again.
    pub(crate) band_clears: u64,
    /// Outlines scaled ahead of their measure ([`Self::warm_outlines`]):
    /// one per glyph scaled.
    pub(crate) outlines_warmed: u64,
    /// The cut list being built, kept for the next one: a cut list is
    /// boxed from it at its exact length, one allocation.
    cuts: Vec<[f32; 2]>,
}

impl GlyphBounds {
    /// An empty map of [`GLYPH_BOUNDS_CAPACITY`] keys at most.
    pub(crate) fn new() -> Self {
        Self::with_capacities(GLYPH_BOUNDS_CAPACITY, BAND_EXTENTS_CAPACITY)
    }

    /// An empty map of `capacity` keys at most, allocated whole now so
    /// that no miss pays for its growth.
    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::with_capacities(capacity, BAND_EXTENTS_CAPACITY)
    }

    /// Empty maps of `capacity` keys and `band_capacity` extents at most,
    /// so that no miss pays for their growth: the keys' allocated whole
    /// now, the extents' at the first cut pass, a shape's or a numeric
    /// figure's, or at prewarm for a declared underlined numeric style
    /// ([`Self::hold_band_extents`]).
    pub(crate) fn with_capacities(capacity: usize, band_capacity: usize) -> Self {
        let (capacity, band_capacity) = (capacity.max(1), band_capacity.max(1));
        Self {
            rasterizer: GlyphRasterizer::new(),
            boxes: FxHashMap::with_capacity_and_hasher(capacity, FxBuildHasher),
            capacity,
            measured: 0,
            clears: 0,
            bands: FxHashMap::with_hasher(FxBuildHasher),
            band_capacity,
            bands_measured: 0,
            band_clears: 0,
            outlines_warmed: 0,
            cuts: Vec::new(),
        }
    }

    /// The ink box of `shaped`'s displayed glyphs ([`ShapedText::ink`]),
    /// measuring each key the map does not hold against its face in
    /// `faces` (sorted by face index, as the engine keeps them). A glyph
    /// whose face is not there draws nothing: a raster thread finds no face
    /// for it either.
    ///
    /// Keys the map holds cost one hash lookup each and no allocation.
    pub(crate) fn ink_of(
        &mut self,
        shaped: &ShapedText,
        faces: &[(u16, RasterFont)],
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
                let glyph = [
                    x.saturating_add(left),
                    y.saturating_add(top),
                    x.saturating_add(right),
                    y.saturating_add(bottom),
                ];
                ink = Some(ink.map_or(glyph, |held| union(held, glyph)));
            }
        }
        ink
    }

    /// The underline's cuts for `shaped`: per displayed run, each glyph
    /// whose box, grown by a pixel up and down,
    /// reaches the rows `band` (from the run's baseline row, down,
    /// `[top, bottom)`) cuts the x-extent of its unhinted outline within
    /// them ([`GlyphRasterizer::band_extent`]), widened by `pad` on each
    /// side. The pixel keeps a glyph whose hinted box stops short of the
    /// band but whose outline reaches it. A glyph's box is measured as
    /// [`Self::ink_of`] measures it, and its extent within the rows is
    /// held by its key and rows the same way, scaled from its outline on a
    /// miss. Only the boxed list allocates, once, at its length, past the
    /// first pass, which allocates the extents' map whole. The engine keeps
    /// [`Self::underline_pieces`]; the cuts themselves are what tests read.
    #[cfg(test)]
    pub(crate) fn underline_cuts(
        &mut self,
        shaped: &ShapedText,
        band: [f32; 2],
        pad: f32,
        faces: &[(u16, RasterFont)],
    ) -> Box<[[f32; 2]]> {
        self.cut_list::<false>(shaped, band, pad, faces)
    }

    /// [`Self::underline_cuts`] turned into what the underline draws, as
    /// the engine keeps it ([`crate::UnderlinePieces`]): each displayed
    /// run's extent less its cuts, made in the same list (one allocation,
    /// the boxed list).
    pub(crate) fn underline_pieces(
        &mut self,
        shaped: &ShapedText,
        band: [f32; 2],
        pad: f32,
        faces: &[(u16, RasterFont)],
    ) -> Box<[[f32; 2]]> {
        self.cut_list::<true>(shaped, band, pad, faces)
    }

    /// The cut pass: with `PIECES`, each run's cuts turned into its pieces.
    fn cut_list<const PIECES: bool>(
        &mut self,
        shaped: &ShapedText,
        band: [f32; 2],
        pad: f32,
        faces: &[(u16, RasterFont)],
    ) -> Box<[[f32; 2]]> {
        self.hold_band_extents();
        let mut list = std::mem::take(&mut self.cuts);
        list.clear();
        for run in shaped.displayed_runs() {
            let start = list.len();
            let baseline = run.baseline() as f32;
            let rows = [baseline + band[0], baseline + band[1]];
            for (key, [x, y]) in run.located() {
                if let Some([x0, x1]) = self.cut_extent(key, y, rows, faces) {
                    let x = x as f32;
                    list.push([x + x0 - pad, x + x1 + pad]);
                }
            }
            merge_run(&mut list, start);
            if PIECES {
                into_pieces(&mut list, start, run.extent());
            }
            end_run(&mut list);
        }
        let cuts = Box::from(list.as_slice());
        self.cuts = list;
        cuts
    }

    /// Allocate the extents' map whole, on the first cut pass, or at
    /// prewarm for a declared underlined numeric style
    /// (`TextEngine::prewarm_decorations`): an engine that never
    /// underlines pays nothing for it.
    pub(crate) fn hold_band_extents(&mut self) {
        if self.bands.capacity() == 0 {
            self.bands.reserve(self.band_capacity);
        }
    }

    /// The extent one glyph cuts from an underline's `rows` (`[top,
    /// bottom)`, device rows down from the text's top), from its pen
    /// position and before the pad ([`Self::underline_pieces`]): the glyph
    /// `key`, its baseline on device row `y`, cuts the x-extent of its
    /// outline within the rows when its box, grown by a pixel up and down,
    /// reaches them. Held boxes and extents cost a hash lookup each; a miss
    /// measures and keeps.
    #[inline]
    pub(crate) fn cut_extent(
        &mut self,
        key: GlyphKey,
        y: i32,
        [top, bottom]: [f32; 2],
        faces: &[(u16, RasterFont)],
    ) -> Option<[f32; 2]> {
        let held = match self.boxes.get(&key) {
            Some(held) => *held,
            None => self.measure(key, faces),
        };
        let [_, ink_top, _, ink_bottom] = held?;
        if (y + ink_bottom + 1) as f32 <= top || (y + ink_top - 1) as f32 >= bottom {
            return None;
        }
        // The rows in the outline's frame: up from the glyph's own
        // baseline row.
        let y = y as f32;
        let band = (key, (y - bottom).to_bits(), (y - top).to_bits());
        match self.bands.get(&band) {
            Some(held) => *held,
            None => self.measure_band(band, faces),
        }
    }

    /// Measure `key` and keep its box, clearing the map first when it is
    /// full.
    #[cold]
    fn measure(&mut self, key: GlyphKey, faces: &[(u16, RasterFont)]) -> Option<[i32; 4]> {
        let measured = faces
            .binary_search_by_key(&key.face_index(), |(face, _)| *face)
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

    /// Scale the extent `band` names from its glyph's outline and keep it,
    /// clearing the extents first when they are full. A glyph whose face
    /// is not in `faces` has none.
    #[cold]
    fn measure_band(&mut self, band: BandKey, faces: &[(u16, RasterFont)]) -> Option<[f32; 2]> {
        let (key, lo, hi) = band;
        let measured = faces
            .binary_search_by_key(&key.face_index(), |(face, _)| *face)
            .ok()
            .and_then(|at| {
                (self.rasterizer).band_extent(
                    &faces[at].1,
                    key,
                    f32::from_bits(lo),
                    f32::from_bits(hi),
                )
            });
        if self.bands.len() >= self.band_capacity {
            self.bands.clear();
            self.band_clears += 1;
        }
        self.bands.insert(band, measured);
        self.bands_measured += 1;
        measured
    }

    /// Scale the outline of each glyph `keys` name, glyphs of the face
    /// `face` at one size and weight, once, unhinted, through one scaler,
    /// and keep nothing: the rasterizer's outline buffers grow to the
    /// largest now, not at a later miss, a box's or an extent's
    /// ([`GlyphRasterizer::warm_outlines`]). A face not in `faces` scales
    /// nothing.
    pub(crate) fn warm_outlines(
        &mut self,
        face: u16,
        keys: impl IntoIterator<Item = GlyphKey>,
        faces: &[(u16, RasterFont)],
    ) {
        if let Ok(at) = faces.binary_search_by_key(&face, |(held, _)| *held) {
            let keys = keys.into_iter().inspect(|key| {
                debug_assert_eq!(key.face_index(), face, "a key of the face named");
            });
            let scaled = self.rasterizer.warm_outlines(&faces[at].1, keys);
            self.outlines_warmed += u64::from(scaled);
        }
    }

    /// The keys held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.boxes.len()
    }

    /// The band extents' room.
    #[cfg(test)]
    pub(crate) fn bands_room(&self) -> usize {
        self.bands.capacity()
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
pub(crate) mod tests {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use cosmic_text::CacheKeyFlags;

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::raster::RasterImage;
    use crate::{FontLibrary, FontWeight, TextEngine, TextOverflow, TextStyle};

    /// The faces an engine holds, found by key as the engine finds them.
    struct Fonts(Vec<(u16, RasterFont)>);

    impl Fonts {
        fn of(engine: &TextEngine) -> Self {
            Self(engine.held_faces().to_vec())
        }

        fn for_key(&self, key: GlyphKey) -> Option<&RasterFont> {
            self.0
                .binary_search_by_key(&key.face_index(), |(face, _)| *face)
                .ok()
                .map(|at| &self.0[at].1)
        }
    }

    /// Counts this thread's allocations, so a lookup can be held to none,
    /// and the bytes it holds and their peak, so a colour glyph's decode
    /// can be held to a bound (F-772's corpus, `raster/color_corpus.rs`).
    /// It is here rather than in `tests/alloc.rs` because [`GlyphBounds`]
    /// is crate-private. Bytes are counted where they are allocated and
    /// freed, so a thread's held bytes can go below what it started with
    /// when it frees another's. A `realloc` counts only the change in
    /// size: one that moves holds both blocks for a moment, which the peak
    /// misses by at most the old block.
    struct Counting;

    thread_local! {
        static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
        static HELD: Cell<i64> = const { Cell::new(0) };
        static PEAK: Cell<i64> = const { Cell::new(0) };
    }

    /// A change of `bytes` in what this thread holds, and an allocation
    /// when `counted`.
    fn note(bytes: i64, counted: bool) {
        // `try_with`: the allocator also runs while thread-locals are torn
        // down.
        if counted {
            let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        }
        let _ = HELD.try_with(|held| {
            let now = held.get() + bytes;
            held.set(now);
            let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
        });
    }

    // SAFETY: every call forwards to `System` unchanged; the counters only
    // read const-initialized thread-locals, which never allocate.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note(layout.size() as i64, true);
            // SAFETY: the caller's contract is passed through.
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            note(layout.size() as i64, true);
            // SAFETY: the caller's contract is passed through.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note(new_size as i64 - layout.size() as i64, true);
            // SAFETY: the caller's contract is passed through.
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            note(-(layout.size() as i64), false);
            // SAFETY: the caller's contract is passed through.
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    /// The allocations this thread has made.
    pub(crate) fn allocations() -> u64 {
        ALLOCATIONS.with(Cell::get)
    }

    /// Start a peak: the bytes this thread holds now, which the peak
    /// starts from.
    pub(crate) fn arm_peak() -> i64 {
        let held = HELD.with(Cell::get);
        PEAK.with(|peak| peak.set(held));
        held
    }

    /// The most bytes this thread has held above `base` since
    /// [`arm_peak`] gave it.
    pub(crate) fn peak_since(base: i64) -> u64 {
        PEAK.with(Cell::get).saturating_sub(base).max(0) as u64
    }

    /// Composites, accents, descenders, bars and braces, and the ASCII
    /// range.
    fn inky() -> Vec<String> {
        vec![
            "ÅÉÎõü gjpqy |}{ Ǻ".to_owned(),
            "TEMP 123.45 Wg@&%".to_owned(),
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
        if rasterizer.rasterize_key(font, key, image) != Ok(true) {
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
        pixel: usize,
        slanted: usize,
        binned: usize,
        color: usize,
        variable: usize,
    }

    /// Every key of `texts` shaped in `styles` at `sizes` and `scales`,
    /// hinted, unhinted and as a pixel font: the measured box is the drawn
    /// box. The shape picks hinting by its scale and size (F-305: unhinted
    /// from 1.5x or past 24 px), so each form is made from the key with
    /// the flag cleared, and every size is measured both ways.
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
                        for run in shaped.glyph_runs() {
                            for (given, _) in run.located() {
                                let flags =
                                    given.flags().difference(CacheKeyFlags::DISABLE_HINTING);
                                let key = given.with_flags(flags);
                                let unhinted =
                                    key.with_flags(flags | CacheKeyFlags::DISABLE_HINTING);
                                let pixel = key.with_flags(flags | CacheKeyFlags::PIXEL_FONT);
                                for key in [key, unhinted, pixel] {
                                    if !done.insert(key) {
                                        continue;
                                    }
                                    let font = engine.font_of(key).expect("a resolved face");
                                    let theirs = drawn(&mut draw, &mut image, font, key);
                                    let ours = measure.ink_box(font, key);
                                    assert_eq!(ours, theirs, "{key:?} at {size} px x {scale}");
                                    let flags = key.flags();
                                    seen.keys += 1;
                                    seen.inked += usize::from(ours.is_some());
                                    seen.unhinted +=
                                        usize::from(flags.contains(CacheKeyFlags::DISABLE_HINTING));
                                    seen.pixel +=
                                        usize::from(flags.contains(CacheKeyFlags::PIXEL_FONT));
                                    seen.slanted +=
                                        usize::from(flags.contains(CacheKeyFlags::FAKE_ITALIC));
                                    seen.binned += usize::from(key.x_bin() != 0);
                                    seen.color += usize::from(ours.is_some() && image.is_color());
                                    seen.variable +=
                                        usize::from(font.as_swash().variations().next().is_some());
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
        assert!(
            seen.unhinted * 3 == seen.keys,
            "a third of the keys unhinted"
        );
        assert!(seen.pixel * 3 == seen.keys, "a third drawn as a pixel font");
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
        let (key, _) = shaped.glyph_runs()[0].located().next().expect("a glyph");
        let unhinted = key.with_flags(key.flags() | CacheKeyFlags::DISABLE_HINTING);
        let font = engine.font_of(key).expect("a resolved face");
        let mut measure = GlyphRasterizer::new();
        let hinted = measure.ink_box(font, key).expect("ink");
        let plain = measure.ink_box(font, unhinted).expect("ink");
        assert!(
            hinted[1] <= plain[1] - 2,
            "hinted top {} against unhinted {}",
            hinted[1],
            plain[1]
        );
    }

    /// One device size at two scales is two shapes with two ink boxes
    /// (F-305): `Ǻ` at 9 px at 1x is hinted, at 4.5 px at 2x (9 device px
    /// too) it is not, and each shape's box is the one its own glyphs
    /// draw. A shape shared across the two would carry the wrong box.
    #[test]
    fn one_device_size_at_two_scales_keeps_two_ink_boxes() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let plex = TextStyle::default().font_family("IBM Plex Sans");
        let hinted = engine
            .shape_style("Ǻ", &plex.font_size(9.0), None, 1.0)
            .clone();
        let unhinted = engine
            .shape_style("Ǻ", &plex.font_size(4.5), None, 2.0)
            .clone();
        let fonts = Fonts::of(&engine);
        for (shaped, case) in [(&hinted, "9 px at 1x"), (&unhinted, "4.5 px at 2x")] {
            let (ink, pixels) = drawn_ink(&fonts, shaped.displayed_runs());
            assert_eq!(shaped.ink(), ink, "{case}");
            assert!(!pixels.is_empty(), "anchor: {case} draws");
        }
        let (hinted, unhinted) = (hinted.ink().expect("ink"), unhinted.ink().expect("ink"));
        assert!(
            hinted[1] <= unhinted[1] - 2,
            "hinted top {} against unhinted {}",
            hinted[1],
            unhinted[1]
        );
    }

    /// System faces: Helvetica Bold (whose `head` box its `Ǻ` passes by
    /// 0.2 em, 16 px at 80 px), the system UI face (variable, instanced
    /// bold), Menlo, and Apple Color Emoji (bitmaps: the box is drawn).
    /// No face here has colour outlines (`COLR`), so that half of
    /// [`GlyphRasterizer::ink_box`]'s colour test has no case.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_key_s_box_is_the_box_it_rasters_into_in_system_faces() {
        let library = FontLibrary::builder()
            .system_fonts(crate::SystemFonts::Curated)
            .app_family("Helvetica")
            .app_family("System Font")
            .app_family("Menlo")
            .app_family("Apple Color Emoji")
            .build();
        let mut engine = TextEngine::new(&library);
        let base = TextStyle::default();
        let styles = [
            base.font_family("Helvetica"),
            base.font_family("Helvetica").weight(FontWeight::Bold),
            base.font_family("System Font").weight(FontWeight::Bold),
            base.font_family("Menlo"),
            base.font_family("Apple Color Emoji"),
        ];
        for style in &styles {
            let id = engine.style(style);
            assert_eq!(
                engine.family_status(id),
                Some(crate::FamilyStatus::Installed),
                "{:?}",
                style.shape.family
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
        assert!(
            seen.variable > 0,
            "anchor: a variable face ({})",
            seen.variable
        );

        // Helvetica Bold's `Ǻ` at 80 px rises far above its `A`.
        let bold = base
            .font_family("Helvetica")
            .weight(FontWeight::Bold)
            .font_size(80.0);
        let shaped = engine.shape_style("AǺ", &bold, None, 1.0).clone();
        let fonts = Fonts::of(&engine);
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
    fn drawn_ink(fonts: &Fonts, runs: &[crate::GlyphRun]) -> (Option<[i32; 4]>, Vec<[i32; 2]>) {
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
                        for width in [None, Some(60.0_f32)] {
                            let width = width.map(|width| (width * scale) as u32);
                            let shaped = engine.shape_style(&text, &style, width, scale).clone();
                            let fonts = Fonts::of(&engine);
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
            .overflow(TextOverflow::Visible);
        let shaped = engine
            .shape_style(
                "one two three four five six seven eight",
                &capped,
                Some(40),
                1.0,
            )
            .clone();
        assert!(
            shaped.glyph_runs().len() > 2,
            "anchor: it wraps past two lines"
        );
        let fonts = Fonts::of(&engine);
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
            .shape_style("TEMP 123.45 Wg@&% ÅÉÎõü", &style, None, 1.0)
            .clone();
        let fonts = Fonts::of(&engine);
        // The control: the counter sees this thread's allocations, and the
        // map is allocated whole at once.
        let before = allocations();
        let mut bounds = GlyphBounds::new();
        assert!(allocations() > before, "the counter counts");
        assert!(bounds.boxes.capacity() >= GLYPH_BOUNDS_CAPACITY);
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

    /// A full map starts again, and the ink stays right. Once the
    /// rasterizer is warm for a face and size, the misses and clears of
    /// the third text allocate nothing.
    #[test]
    fn a_full_map_starts_again_and_keeps_the_ink_right() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default().font_size(13.0);
        let texts = ["abcdefghij", "klmnopqrst", "abcdefghij"];
        let shapes: Vec<std::sync::Arc<ShapedText>> = texts
            .iter()
            .map(|text| engine.shape_style(text, &style, None, 1.0).clone())
            .collect();
        let fonts = Fonts::of(&engine);
        let mut small = GlyphBounds::with_capacity(5);
        for (k, shaped) in shapes.iter().enumerate() {
            let (before, measured) = (allocations(), small.measured);
            assert_eq!(small.ink_of(shaped, &fonts.0), shaped.ink(), "{}", texts[k]);
            assert_eq!(
                small.measured - measured,
                10,
                "{}: every key is a miss",
                texts[k]
            );
            if k == 2 {
                assert_eq!(allocations() - before, 0, "a warm miss allocates nothing");
            }
            assert!(small.len() <= 5, "{} keys held", small.len());
        }
        assert!(small.clears >= 5, "anchor: {} clears", small.clears);
    }

    /// The median of `runs`.
    fn median(mut runs: Vec<f64>) -> f64 {
        runs.sort_by(f64::total_cmp);
        runs[runs.len() / 2]
    }

    /// Nanoseconds a key to measure `keys` in order, the median of nine
    /// passes, each with a fresh rasterizer.
    fn measure_ns(keys: &[GlyphKey], fonts: &Fonts) -> f64 {
        use std::time::Instant;
        median(
            (0..9)
                .map(|_| {
                    let mut measure = GlyphRasterizer::new();
                    let start = Instant::now();
                    for &key in keys {
                        std::hint::black_box(measure.ink_box(fonts.for_key(key).unwrap(), key));
                    }
                    start.elapsed().as_nanos() as f64 / keys.len() as f64
                })
                .collect(),
        )
    }

    /// What a miss costs: measuring a key (grouped by face and size, and
    /// taking each next key from another of 24 faces and sizes, past the
    /// 8 swash keeps hinting set up for), drawing it, a held key, and on
    /// macOS a colour glyph. Timed, so ignored by default; run in release:
    /// `cargo test --release -p kui-text --lib what_a_miss_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_a_miss_costs() {
        use std::time::Instant;
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let mut groups: Vec<Vec<GlyphKey>> = Vec::new();
        let mut made = Vec::new();
        for size in [
            9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 21.0, 24.0, 40.0, 80.0,
        ] {
            for style in [
                TextStyle::default(),
                TextStyle::default().font_family("IBM Plex Sans"),
            ] {
                let shaped = engine
                    .shape_style(&inky()[2], &style.font_size(size), None, 1.0)
                    .clone();
                groups.push(
                    shaped.glyph_runs()[0]
                        .located()
                        .map(|(key, _)| key)
                        .collect(),
                );
                made.push(shaped);
            }
        }
        let fonts = Fonts::of(&engine);
        let grouped: Vec<GlyphKey> = groups.concat();
        let longest = groups.iter().map(Vec::len).max().unwrap();
        let interleaved: Vec<GlyphKey> = (0..longest)
            .flat_map(|at| {
                groups
                    .iter()
                    .filter_map(move |group| group.get(at).copied())
            })
            .collect();
        let before = allocations();
        let mut warm = GlyphRasterizer::new();
        for &key in &interleaved {
            warm.ink_box(fonts.for_key(key).unwrap(), key);
        }
        let interleaved_allocations = allocations() - before;
        let drawn = median(
            (0..9)
                .map(|_| {
                    let mut draw = GlyphRasterizer::new();
                    let mut image = RasterImage::new();
                    let start = Instant::now();
                    for &key in &grouped {
                        let font = fonts.for_key(key).unwrap();
                        let _ = std::hint::black_box(draw.rasterize_key(font, key, &mut image));
                    }
                    start.elapsed().as_nanos() as f64 / grouped.len() as f64
                })
                .collect(),
        );
        let held = median(
            (0..9)
                .map(|_| {
                    let mut bounds = GlyphBounds::new();
                    for shaped in &made {
                        bounds.ink_of(shaped, &fonts.0);
                    }
                    let start = Instant::now();
                    for shaped in &made {
                        std::hint::black_box(bounds.ink_of(shaped, &fonts.0));
                    }
                    start.elapsed().as_nanos() as f64 / grouped.len() as f64
                })
                .collect(),
        );
        eprintln!(
            "{} keys (Tuffy and Plex at 12 sizes, ASCII): measure {:.0} ns a key grouped, \
             {:.0} ns interleaved ({interleaved_allocations} allocations); draw {:.0} ns; \
             held {:.1} ns a glyph",
            grouped.len(),
            measure_ns(&grouped, &fonts),
            measure_ns(&interleaved, &fonts),
            drawn,
            held
        );
        #[cfg(target_os = "macos")]
        {
            let library = FontLibrary::builder()
                .system_fonts(crate::SystemFonts::Curated)
                .app_family("Apple Color Emoji")
                .build();
            let mut engine = TextEngine::new(&library);
            for (size, scale) in [
                (13.0, 1.0),
                (13.0, 2.0),
                (24.0, 1.0),
                (80.0, 1.0),
                (80.0, 2.0),
            ] {
                let style = TextStyle::default()
                    .font_family("Apple Color Emoji")
                    .font_size(size);
                let shaped = engine
                    .shape_style("📈😀🔔🚀💹", &style, None, scale)
                    .clone();
                let keys: Vec<_> = shaped.glyph_runs()[0]
                    .located()
                    .map(|(key, _)| key)
                    .collect();
                let fonts = Fonts::of(&engine);
                eprintln!(
                    "colour glyphs at {size} px x {scale}: {:.0} ns a key",
                    measure_ns(&keys, &fonts)
                );
            }
        }
    }

    /// The extents' map's bucket: 36 bytes and a control byte, as
    /// [`BAND_EXTENTS_CAPACITY`]'s size says.
    #[test]
    fn a_held_extent_is_a_box_s_size() {
        assert_eq!(size_of::<(BandKey, Option<[f32; 2]>)>(), 36);
        assert_eq!(size_of::<(GlyphKey, Option<[i32; 4]>)>(), 36);
    }

    /// A glyph's extent within an underline's rows is scaled from its
    /// outline once: cutting the shape again finds every extent held and
    /// makes the same cuts in one allocation (the boxed list, built in the
    /// kept scratch list). The extents' map is empty until the first cut,
    /// which allocates it whole, and it keeps its buckets.
    #[test]
    fn a_held_extent_is_not_scaled_again() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(13.0)
            .underline();
        for scale in [1.0, 2.0] {
            let (band, pad) = underline_band(&mut engine, &style, scale);
            let shaped = engine
                .shape_style("gjpqy, gjpqy", &style, None, scale)
                .clone();
            let fonts = Fonts::of(&engine);
            let mut bounds = GlyphBounds::new();
            assert_eq!(bounds.bands.capacity(), 0, "no extents before a cut");
            let first = bounds.underline_cuts(&shaped, band, pad, &fonts.0);
            let buckets = bounds.bands.capacity();
            assert!(buckets >= BAND_EXTENTS_CAPACITY, "whole: {buckets}");
            let measured = bounds.bands_measured;
            assert!(measured >= 5, "anchor: {measured} extents scaled");
            assert!(!first.is_empty(), "anchor: the descenders cut");
            let before = allocations();
            let again = bounds.underline_cuts(&shaped, band, pad, &fonts.0);
            assert_eq!(allocations() - before, 1, "the boxed list only: x {scale}");
            assert_eq!(bounds.bands_measured, measured, "held: x {scale}");
            assert_eq!(again, first);
            assert_eq!(bounds.bands.capacity(), buckets, "no growth");
            assert_eq!(bounds.band_clears, 0);
        }
    }

    /// A full extents' map starts again, and the cuts stay right.
    #[test]
    fn a_full_extents_map_starts_again_and_keeps_the_cuts_right() {
        let library = three_faces();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(13.0)
            .underline();
        let (band, pad) = underline_band(&mut engine, &style, 1.0);
        let texts = ["gjpqy", "Ag gy fjord quay 1,234.56", "gjpqy"];
        let shapes: Vec<std::sync::Arc<ShapedText>> = texts
            .iter()
            .map(|text| engine.shape_style(text, &style, None, 1.0).clone())
            .collect();
        let fonts = Fonts::of(&engine);
        let mut small = GlyphBounds::with_capacities(GLYPH_BOUNDS_CAPACITY, 2);
        for (k, shaped) in shapes.iter().enumerate() {
            let mut full = GlyphBounds::new();
            assert_eq!(
                small.underline_cuts(shaped, band, pad, &fonts.0),
                full.underline_cuts(shaped, band, pad, &fonts.0),
                "{}",
                texts[k]
            );
            assert!(small.bands.len() <= 2);
        }
        assert!(
            small.band_clears >= 3,
            "anchor: {} clears",
            small.band_clears
        );
    }

    /// The rows `[top, bottom)` and pad of `style`'s underline at `scale`,
    /// as the engine cuts it.
    fn underline_band(engine: &mut TextEngine, style: &TextStyle, scale: f32) -> ([f32; 2], f32) {
        let id = engine.style(style);
        let stroke = engine.decoration_geometry(id).expect("a style").underline;
        (stroke.band(scale), stroke.thickness * scale)
    }

    /// The glyphs of `shaped` whose outline reaches its underline's rows
    /// `band`.
    fn reaching(shaped: &ShapedText, band: [f32; 2], fonts: &Fonts) -> usize {
        let mut rasterizer = GlyphRasterizer::new();
        let mut count = 0;
        for run in shaped.displayed_runs() {
            let baseline = run.baseline() as f32;
            let (top, bottom) = (baseline + band[0], baseline + band[1]);
            for (key, [_, y]) in run.located() {
                let font = fonts.for_key(key).unwrap();
                let y = y as f32;
                count += usize::from(
                    rasterizer
                        .band_extent(font, key, y - bottom, y - top)
                        .is_some(),
                );
            }
        }
        count
    }

    /// Nanoseconds a pass of `shaped`'s underline cuts, the median of nine
    /// passes: cold, each with a fresh map holding the shape's boxes (as a
    /// shape miss leaves them) and so a fresh rasterizer, whose outlines
    /// are set up for no face or size; or warm, on one map that has cut
    /// the shape before.
    fn cut_ns(shaped: &ShapedText, band: [f32; 2], pad: f32, fonts: &Fonts, cold: bool) -> f64 {
        use std::time::Instant;
        let mut warm = GlyphBounds::new();
        std::hint::black_box(warm.underline_cuts(shaped, band, pad, &fonts.0));
        median(
            (0..9)
                .map(|_| {
                    let mut fresh = GlyphBounds::new();
                    let bounds = if cold {
                        fresh.ink_of(shaped, &fonts.0);
                        &mut fresh
                    } else {
                        &mut warm
                    };
                    let start = Instant::now();
                    std::hint::black_box(bounds.underline_cuts(shaped, band, pad, &fonts.0));
                    start.elapsed().as_nanos() as f64
                })
                .collect(),
        )
    }

    /// What the underline's cut pass costs a first paint: per glyph that
    /// reaches the band, cold (a face and size no outline was set up for)
    /// and warm; C1's 25-character reference row; and the first paint of
    /// `core/layout_text_decorated_1k`'s 100 underlined names (IBM Plex Sans
    /// 13 at 1x, each "Display" and its number) against their shape misses.
    /// The pre-registered bar: a cut pass of 10 % or more of that first
    /// paint's text work (the shape misses and the cuts) asks for a (glyph
    /// key, band) interval map. Timed, so ignored by default; run in
    /// release:
    /// `cargo test --release -p kui-text --lib what_the_cut_pass_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_the_cut_pass_costs() {
        use std::time::Instant;
        let library = three_faces();
        let plex = |size: f32| {
            TextStyle::default()
                .font_family("IBM Plex Sans")
                .font_size(size)
                .underline()
        };
        for (text, size, scale) in [
            ("gjpqy gjpqy gjpqy gjpqy", 13.0, 1.0),
            ("gjpqy gjpqy gjpqy gjpqy", 13.0, 2.0),
            ("Ag gy fjord quay 1,234.56", 13.0, 1.0),
            ("Ag gy fjord quay 1,234.56", 13.0, 2.0),
            ("Ag gy fjord quay 1,234.56", 32.0, 2.0),
        ] {
            let mut engine = TextEngine::new(&library);
            let style = plex(size);
            let (band, pad) = underline_band(&mut engine, &style, scale);
            let shaped = engine.shape_style(text, &style, None, scale).clone();
            let fonts = Fonts::of(&engine);
            let reach = reaching(&shaped, band, &fonts);
            assert!(reach > 0, "anchor: {text:?} reaches the band");
            let (cold, warm) = (
                cut_ns(&shaped, band, pad, &fonts, true),
                cut_ns(&shaped, band, pad, &fonts, false),
            );
            eprintln!(
                "{text:?} at {size} px x {scale}: {reach} glyphs reach the band; a pass {:.1} µs \
                 cold ({:.0} ns a reaching glyph), {:.1} µs warm ({:.0} ns)",
                cold / 1_000.0,
                cold / reach as f64,
                warm / 1_000.0,
                warm / reach as f64,
            );
        }
        let names: Vec<String> = (0..1_000)
            .filter(|index| index % 10 == 3)
            .map(|index| format!("Display {index}"))
            .collect();
        let mut passes: Vec<(f64, f64, u64)> = (0..9)
            .map(|_| {
                let mut engine = TextEngine::new(&library);
                let id = engine.style(&plex(13.0));
                let start = Instant::now();
                let handles: Vec<_> = (names.iter())
                    .map(|name| {
                        engine
                            .shape_with_handle(name, id, None, 1.0, None)
                            .unwrap()
                            .0
                    })
                    .collect();
                let shaped = start.elapsed().as_nanos() as f64;
                let start = Instant::now();
                for (name, &handle) in names.iter().zip(&handles) {
                    std::hint::black_box(engine.decorated(name, id, None, 1.0, Some(handle)));
                }
                let cut = start.elapsed().as_nanos() as f64;
                (shaped, cut, engine.cut_passes())
            })
            .collect();
        assert!(
            passes.iter().all(|pass| pass.2 == names.len() as u64),
            "one pass a name"
        );
        passes.sort_by(|a, b| (a.1 / (a.0 + a.1)).total_cmp(&(b.1 / (b.0 + b.1))));
        let (shaped, cut, _) = passes[passes.len() / 2];
        eprintln!(
            "the decorated row's 100 underlined names, first paint: shape misses {:.0} µs, cut \
             passes {:.0} µs: the cuts are {:.1} % of the text work (the interval map's bar is \
             10 %)",
            shaped / 1_000.0,
            cut / 1_000.0,
            cut / (shaped + cut) * 100.0
        );
    }

    /// What a first paint's glyph misses cost (F-860): the shape miss's
    /// box pass ([`GlyphBounds::ink_of`]) and the underline's cut pass over
    /// a text, on a rasterizer that has measured this face and size before
    /// (its scale context holds the face and its hinting, as an engine's
    /// does once it has drawn them). Each row: its misses, the scalers a
    /// pass sets up, and the median of 1001 passes. A row forgets, before
    /// each pass, either every key and extent the maps hold (a first
    /// paint) or one key's box and extents among held ones (a text that
    /// gains one new glyph). IBM Plex Sans, underlined: C1's 25-character
    /// reference row at 1x and 2x, one of `core/layout_text_decorated_1k`'s
    /// names, and the reference row 40 times over (1,039 glyphs, few
    /// distinct keys), as a first paint and with one new key. Timed, so
    /// ignored by default; run in release:
    /// `cargo test --release -p kui-text --lib what_a_first_paint_s_misses_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_a_first_paint_s_misses_cost() {
        use std::time::Instant;
        let library = three_faces();
        let long = ["Ag gy fjord quay 1,234.56"; 40].join(" ");
        for (text, size, scale, all) in [
            ("Ag gy fjord quay 1,234.56", 13.0, 1.0, true),
            ("Ag gy fjord quay 1,234.56", 13.0, 2.0, true),
            ("Display 503", 13.0, 1.0, true),
            (long.as_str(), 13.0, 1.0, true),
            (long.as_str(), 13.0, 1.0, false),
        ] {
            let mut engine = TextEngine::new(&library);
            let style = TextStyle::default()
                .font_family("IBM Plex Sans")
                .font_size(size)
                .underline();
            let (band, pad) = underline_band(&mut engine, &style, scale);
            let shaped = engine.shape_style(text, &style, None, scale).clone();
            let fonts = Fonts::of(&engine);
            let mut bounds = GlyphBounds::new();
            let pass = |bounds: &mut GlyphBounds| {
                std::hint::black_box(bounds.ink_of(std::hint::black_box(&shaped), &fonts.0));
                std::hint::black_box(bounds.underline_cuts(&shaped, band, pad, &fonts.0));
            };
            pass(&mut bounds);
            // The one new key: a glyph past the middle that cuts the
            // underline, so both passes miss it.
            let keys: Vec<GlyphKey> = (shaped.displayed_runs().iter())
                .flat_map(|run| run.located().map(|(key, _)| key))
                .collect();
            let new = (keys[keys.len() / 2..].iter().copied())
                .find(|key| bounds.bands.keys().any(|band| band.0 == *key))
                .expect("a glyph that cuts the underline");
            let forget = |bounds: &mut GlyphBounds| {
                if all {
                    bounds.boxes.clear();
                    bounds.bands.clear();
                } else {
                    bounds.boxes.remove(&new);
                    bounds.bands.retain(|band, _| band.0 != new);
                }
            };
            forget(&mut bounds);
            let (boxes, extents) = (bounds.measured, bounds.bands_measured);
            let before = crate::raster::scalers_built();
            pass(&mut bounds);
            let scalers = crate::raster::scalers_built() - before;
            let misses = (bounds.measured - boxes, bounds.bands_measured - extents);
            let ns = median(
                (0..1001)
                    .map(|_| {
                        forget(&mut bounds);
                        let start = Instant::now();
                        pass(&mut bounds);
                        start.elapsed().as_nanos() as f64
                    })
                    .collect(),
            );
            let row = if all {
                "first paint"
            } else {
                "first paint, one new key"
            };
            let shown: String = text.chars().take(25).collect();
            eprintln!(
                "{row} {shown:?} ({} glyphs) at {size} px x {scale}: {} box misses, {} extent \
                 misses, {scalers} scalers a pass; a pass {ns:.0} ns",
                keys.len(),
                misses.0,
                misses.1
            );
        }
    }
}
