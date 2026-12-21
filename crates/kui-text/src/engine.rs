//! The owned text engine: shaping with no lock.
//!
//! A [`TextEngine`] owns its font system, its style table and its shape
//! cache. It is `Send` and not `Sync`, and every method that changes it
//! takes `&mut self`, so it is never shared and needs no lock: a cache hit
//! takes none, allocates nothing and touches no atomic. Engines are built
//! from one [`FontLibrary`], so face ids agree between them, and their
//! shapes name each glyph's face by its index in the library's face table
//! ([`crate::GlyphKey`]): a raster thread rasterizes the keys with the
//! library's [`crate::RasterFaces`], with no engine at all.
//!
//! A miss builds a `TextBuffer` (ellipsis search, separator guard, letter
//! spacing) and keeps the `ShapedText` made from it. Widths come in whole
//! device pixels ([`TextEngine::shape`]), keyed in one lane
//! ([`WidthKey::Px`]), and a fitting
//! shape is shared across widths under `Unbounded` ([`ShapedText::fits`]).
//! There is no laid-out alias: a caller paints at the width it measured
//! at, so it asks for the same key twice.
//!
//! Before its first frame, an engine prewarms the styles the app declares
//! ([`TextEngine::prewarm`]): their scans, faces and shape plans are paid
//! then, so their first shape in a frame pays none.

use std::cell::Cell;
use std::marker::PhantomData;
use std::num::NonZeroU16;
use std::sync::Arc;

use cosmic_text::fallback::FontFallbackIter;
use cosmic_text::{Buffer, CacheKeyFlags, FontSystem as CosmicFontSystem};

use crate::color_glyph::ColorClass;
use crate::decoration::{DecorationGeometry, DecorationMetrics, UnderlinePieces, merge_cuts};
use crate::face_table::FaceTable;
use crate::family::FontFamily;
use crate::glyph_bounds::GlyphBounds;
use crate::glyph_key::NO_FACE;
use crate::library::{FamilyStatus, FontLibrary, family_status};
use crate::line_face::LineFace;
use crate::match_ledger::FontMatchLedger;
use crate::numeric::table::NumericTables;
use crate::numeric::{
    ALPHABET_LEN, CODES_LEN, GlyphPlace, MarkStatus, NUMERIC_CODES, NumericFace, NumericKey,
    alphabet_index,
};
use crate::prewarm::{FontSpec, PREWARM_SAMPLE, TemplateKey, template_glyphs_of};
use crate::raster::{DrawnWeight, FaceKey, RasterFont};
use crate::shape_cache::{CutsFor, ShapeCache, ShapeHandle, Slot};
use crate::style::{TextDecoration, TextOverflow, TextShaping, TextStyle};
use crate::text_buffer::{
    EllipsisContext, EllipsisMetrics, EllipsisScratch, PLACEHOLDER_METRICS, text_style_to_attrs,
};
use crate::text_key::{EllipsisStyleKey, StyleKeyPrefix, WidthKey, bounds_width};
use crate::{ShapedText, TextBuffer, TextKey};

/// Entries a shape cache holds, until the cache is bounded by bytes.
pub(crate) const SHAPE_CACHE_CAPACITY: NonZeroU16 =
    NonZeroU16::new(10_000).expect("a nonzero capacity");

/// Lines a scratch buffer may hold and still be kept for the next shape
/// ([`TextEngine::keep_scratch`]): a buffer with room for more is dropped,
/// so one large text does not keep its memory for the engine's life.
const SCRATCH_MAX_LINES: usize = 8;

/// Bytes of text a scratch buffer may hold and still be kept, the same
/// way: about 512 glyphs, whose shape and layout a kept buffer holds
/// (roughly 180 bytes a glyph).
const SCRATCH_MAX_TEXT: usize = 512;

/// The numeric styles' underline extents an engine keeps, one per style,
/// size, scale and line ([`NumericCuts`]); the one past them starts the
/// list again. Each is about 1.2 KB ([`NumericCuts`]).
const NUMERIC_CUTS_CAPACITY: usize = 64;

/// The subpixel bins a glyph's x is rastered at ([`GlyphKey::x_bin`]).
const X_BINS: usize = kui_types::SUBPIXEL_BINS as usize;

/// The underline extents one numeric style's figures cut at one size and
/// scale, on one line ([`TextEngine::numeric_underline_cuts`]).
///
/// A figure's glyph is fixed by its character and its x bin: the table
/// gives its glyph, face, weight and offsets, the size and scale its
/// raster size, hinting and band, and the line its row. So each character's
/// extent at each bin is asked of the shaped cut pass once
/// ([`GlyphBounds::cut_extent`]) and kept here, out of reach of the shared
/// maps' clears. The list itself holds [`NUMERIC_CUTS_CAPACITY`] keys and
/// starts again when a new key finds it full, so a window that draws more
/// keys than that measures each again when it comes back.
struct NumericCuts {
    style: StyleId,
    /// The size's, scale's and line's bits.
    held: [u32; 3],
    /// Per code ([`NUMERIC_CODES`]) and x bin.
    extents: [[HeldCut; X_BINS]; CODES_LEN],
}

const _: () = assert!(size_of::<NumericCuts>() <= 1_280, "about 1.2 KB a key");

/// What a numeric figure's glyph cuts from its underline, as
/// [`NumericCuts`] keeps it.
#[derive(Clone, Copy)]
enum HeldCut {
    /// Not asked yet: no figure has drawn the character at that bin.
    Unasked,
    /// It does not reach the band.
    Nothing,
    /// The extent it cuts from its pen position, before the pad.
    Extent([f32; 2]),
}

/// Add `style`'s extents at `held` (its size's, scale's and line's bits)
/// to `list`, empty, and return their index: the list is allocated whole
/// the first time (at prewarm for a declared numeric underlined style,
/// [`TextEngine::prewarm_decorations`]), and starts again when full.
#[cold]
#[inline(never)]
fn new_numeric_cuts(list: &mut Vec<NumericCuts>, style: StyleId, held: [u32; 3]) -> usize {
    if list.capacity() == 0 {
        list.reserve_exact(NUMERIC_CUTS_CAPACITY);
    }
    if list.len() == NUMERIC_CUTS_CAPACITY {
        list.clear();
    }
    list.push(NumericCuts {
        style,
        held,
        extents: [[HeldCut::Unasked; X_BINS]; CODES_LEN],
    });
    list.len() - 1
}

/// Scale, once per table, the outline of each character `key`'s landed
/// table accepted, through `bounds`' rasterizer, which measures underline
/// cuts: its outline buffers grow to the largest of them here, not in a
/// later paint whose figure shows a character no frame showed before.
/// Each is scaled unhinted, at 1024 px, past any figure's size, so one
/// scale a character covers the unhinted extents its figures measure at
/// every size and scale, and all of them through one scaler
/// ([`GlyphRasterizer::warm_outlines`](crate::raster::GlyphRasterizer::warm_outlines)).
/// Nothing is kept, and a table not landed, or scaled before, scales
/// nothing. The table's face is open: a table lands for a style prewarm
/// declared, which shaped its sample in that face.
#[cold]
#[inline(never)]
fn scale_numeric_outlines(
    numeric: &mut NumericTables,
    bounds: &mut GlyphBounds,
    faces: &[(u16, RasterFont)],
    key: NumericKey,
) {
    // Large, so a CFF outline keeps every line it keeps at a smaller size
    // (its points are rounded to 1/64 px before a line that ends where it
    // starts is dropped); a TrueType outline's room is the same at every
    // size.
    const SIZE: f32 = 1024.0;
    let Some(table) = numeric.take_unscaled(key) else {
        return;
    };
    debug_assert!(
        (faces.binary_search_by_key(&table.face_index(), |(held, _)| *held)).is_ok(),
        "a landed numeric table's face is open"
    );
    let mut placed = [GlyphPlace::default()];
    // One face, size and weight: the characters share one scaler.
    let keys = NUMERIC_CODES.into_iter().filter_map(|byte| {
        table.place(&[byte], SIZE, &mut placed)?;
        Some(table.locate(&placed[0], SIZE, 1.0, 0.0).0)
    });
    bounds.warm_outlines(table.face_index(), keys, faces);
}

/// A decorated text's lines ([`TextEngine::decorated`]).
#[derive(Clone, Copy, Debug)]
pub struct Decorated<'a> {
    /// The text's shape.
    pub shaped: &'a ShapedText,
    /// Where its style draws each line, in points.
    pub geometry: DecorationGeometry,
    /// The lines its style draws: never [`TextDecoration::NONE`].
    pub decoration: TextDecoration,
    /// The underline's pieces, for an underlined style: each displayed
    /// run's extent less its ink cuts, kept with the shape. A strike spans
    /// each run's extent ([`ShapedText::extents`]).
    pub underline: Option<UnderlinePieces<'a>>,
}

/// A style registered with one engine ([`TextEngine::style`]): a dense
/// index into that engine's style table.
///
/// It is meaningless to any other engine, except that every engine
/// prepared from one declaration ([`TextEngine::prepared`]) gives each
/// declared style the id
/// [`DeclaredStyles::declare`](crate::DeclaredStyles::declare) returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StyleId(u16);

impl StyleId {
    /// The id at `index` in a style table: the `index`th style a
    /// [`DeclaredStyles`](crate::DeclaredStyles) declared, when no two of
    /// them were equal. An index past an engine's table names no style of
    /// that engine.
    #[must_use]
    pub const fn at(index: u16) -> Self {
        Self(index)
    }

    /// The index into the engine's style table.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// A registered style, its precomputed key prefix and cached ellipsis metrics
/// at the last shaping scale, whether its family is installed, and the key of
/// its numeric table when a prewarm declared it.
#[derive(Debug)]
struct ResolvedStyle {
    style: TextStyle,
    /// Precomputed style key prefix at the last shaping scale (starts at
    /// `1.0`). Updated lazily when `scale.to_bits()` changes.
    key_prefix: StyleKeyPrefix,
    /// Cached `"..."` metrics at `key_prefix.scale_bits()`, populated lazily
    /// on the first ellipsis cut miss at that scale and cleared on scale
    /// changes.
    ellipsis: Option<EllipsisMetrics>,
    /// Its one-line box at the scale whose bits it holds
    /// ([`TextEngine::line_box`]).
    line_box: Option<(u32, LineBox)>,
    numeric: Option<NumericKey>,
    status: FamilyStatus,
    /// Cached result of [`bounds_width`] for `style`: whether bounded widths
    /// key on `WidthKey::Px` rather than collapsing to `WidthKey::Unbounded`.
    bounds_width: bool,
}

impl ResolvedStyle {
    fn new(style: TextStyle, status: FamilyStatus, numeric: Option<NumericKey>) -> Self {
        Self {
            key_prefix: StyleKeyPrefix::for_style(&style, 1.0),
            ellipsis: None,
            line_box: None,
            numeric,
            status,
            bounds_width: bounds_width(&style),
            style,
        }
    }

    #[inline]
    fn ensure_scale(&mut self, scale: f32) {
        if self.key_prefix.scale_bits() != scale.to_bits() {
            self.rescale(scale);
        }
    }

    #[inline]
    fn key_for(&mut self, content: &str, max_width_px: Option<u32>, scale: f32) -> TextKey {
        self.ensure_scale(scale);
        self.key_prefix
            .key(content, max_width_px, self.bounds_width)
    }

    #[cold]
    #[inline(never)]
    fn rescale(&mut self, scale: f32) {
        self.key_prefix = StyleKeyPrefix::for_style(&self.style, scale);
        self.ellipsis = None;
    }
}

/// One line of a style with no text in it, in device pixels at the scale
/// it was asked at ([`TextEngine::line_box`]): what a label that shows
/// nothing reports, so its row keeps its baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineBox {
    /// The line's height, rounded up: a one-line shape's
    /// [`ShapedText::size`] height.
    pub height: f32,
    /// The baseline from the line's top: the
    /// [`ShapedText::first_baseline`] of any text in the style. Its primary
    /// face places it, whatever faces the text's characters are drawn in.
    pub baseline: f32,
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

    /// Whether a thread has used the engine. Only a debug build keeps an
    /// owner, so only a debug test asks.
    #[cfg(all(test, debug_assertions))]
    const fn owned(&self) -> bool {
        self.thread.is_some()
    }
}

/// Three-state status of a registered style's background [`NumericFace`] table
/// ([`TextEngine::numeric_status`]).
#[derive(Clone, Copy, Debug)]
pub enum NumericStatus<'a> {
    /// No background numeric proof is declared for this style (non-numeric,
    /// wrapping, letter-spaced, never prewarmed, unresolved face, or no
    /// numeric worker). Waiters should not track this style.
    Unavailable,
    /// A background proof was declared for this style and its table has not
    /// yet landed in this engine.
    Pending,
    /// The style's proved numeric table has landed in this engine.
    Ready(&'a NumericFace),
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
    /// Shapes made ([`Self::shape_invocations`]): a plain count, which
    /// only this engine's thread writes.
    shape_invocations: u64,
    /// The cosmic-text buffer every shape here is made in
    /// ([`TextBuffer::new_in`]), handed back after each: the next shape
    /// reuses its lines' text, attribute and layout allocations. It holds
    /// the last text shaped, its shape and its layout until the next
    /// shape, and only while that text is label-sized
    /// ([`Self::keep_scratch`]); empty, it holds nothing.
    scratch: Buffer,
    /// Reusable scratch vectors and cut string for ellipsis misses, trimmed
    /// back to [`SCRATCH_MAX_TEXT`] after each miss so one unusually large cut
    /// does not pin memory for the engine's lifetime.
    ellipsis_scratch: EllipsisScratch,
    /// Small inline cache of `"..."` metrics for [`Self::shape_style`] misses
    /// (which have no [`StyleId`] slot), keyed by scaled font size, packed
    /// `ShapeAttrs`, and F-305 hinting bits.
    style_ellipsis: [Option<(EllipsisStyleKey, EllipsisMetrics)>; 4],
    /// Next replacement slot in [`Self::style_ellipsis`].
    style_ellipsis_next: u8,
    /// The library's face table and its tag, which a shape's glyphs name
    /// their faces by.
    table: Arc<FaceTable>,
    tag: u32,
    /// The faces shapes have used, sorted by face index: what ink boxes
    /// are measured with.
    faces: Vec<(u16, RasterFont)>,
    /// Each of [`Self::faces`]' colour class, at the same position: kept
    /// beside it rather than in its tuple, so the ink and cut walks keep
    /// their face slice.
    face_classes: Vec<ColorClass>,
    /// Each declared spec's face, as prewarm resolved it, and the glyphs
    /// its sample shape drew in that face: the ASCII template's face, and
    /// glyphs it adds to the cmap's ([`Self::prewarm_glyphs`]).
    primaries: Vec<(FontSpec, FaceKey, Vec<u16>)>,
    /// What places the lines of each primary face a shape was asked in, by
    /// what a style asks a face with ([`Self::line_face`]).
    line_faces: Vec<(FontSpec, Option<LineFace>)>,
    /// Whether [`Self::prewarm`] has run: from then on, a scan inside a
    /// shape is an undeclared style's.
    prewarmed: bool,
    /// How many styles [`Self::prepared`] registered first: the declared
    /// styles are ids `0..declared`.
    pub(crate) declared: u32,
    /// The icons [`Self::prewarm_glyphs`] gives beside the declared
    /// styles' glyphs: each in its regular and its small weight
    /// ([`kui_types::icon::IconWeights`]), and its em in points.
    pub(crate) prewarm_icons: Vec<([Option<crate::icons::UnsizedIcon>; 2], f32)>,
    undeclared_scans: u32,
    /// Lookups of a style id past the table ([`Self::unknown_styles`]).
    /// A `Cell`: the engine is not `Sync`, and `&self` lookups count too.
    unknown_styles: Cell<u32>,
    /// Numeric styles registered that can wrap, which get no table
    /// ([`Self::wrapping_numeric_styles`]).
    wrapping_numeric_styles: u32,
    /// The numeric tables of the styles prewarm declared, as they land.
    numeric: NumericTables,
    /// Number of [`Self::drain_numeric`] calls that landed at least one new
    /// table in this engine.
    numeric_landed_count: u64,
    /// Monotonic generation bumped whenever [`Self::prewarm`] declares a
    /// numeric style on this engine.
    numeric_declared_gen: u64,
    /// Each glyph key's raster box, for the ink box of a shape.
    bounds: GlyphBounds,
    /// Each style's underline and strikethrough, by style index: a
    /// declared decorated style's from [`Self::prepared`], any other's from
    /// the first call that asked for them ([`Self::decoration_geometry`]).
    geometry: Vec<Option<DecorationGeometry>>,
    /// Geometries worked out on a call, not before: one per style,
    /// whatever its scales.
    pub(crate) geometry_misses: u64,
    /// Underline cut lists made ([`Self::cut_passes`]).
    cut_passes: u64,
    /// The underline extents numeric figures cut, per style, size, scale
    /// and line ([`Self::numeric_underline_cuts`]): at most
    /// [`NUMERIC_CUTS_CAPACITY`], allocated whole at prewarm when a
    /// declared numeric style is underlined, else at the first underlined
    /// figure.
    numeric_cuts: Vec<NumericCuts>,
    owner: DebugOwner,
    /// Not `Sync`: shared references would let two threads in.
    not_sync: PhantomData<Cell<()>>,
}

/// The face prewarm finds for `style` in `fonts`, its primary one: its
/// family's, else the first the fallback lists give.
fn primary_font(fonts: &mut CosmicFontSystem, style: &TextStyle) -> Option<Arc<cosmic_text::Font>> {
    let attrs = text_style_to_attrs(style);
    let matches = fonts.get_font_matches(&attrs);
    let families = [&attrs.family];
    FontFallbackIter::new(
        fonts,
        &matches,
        &families,
        &[],
        PREWARM_SAMPLE,
        attrs.weight,
    )
    .next()
}

impl TextEngine {
    /// An engine over a clone of `library`'s fonts, whose face ids are the
    /// library's.
    #[must_use]
    pub fn new(library: &FontLibrary) -> Self {
        let (table, tag) = library.face_table();
        Self {
            table: Arc::clone(table),
            tag,
            fonts: library.font_system(),
            styles: Vec::new(),
            families: Vec::new(),
            cache: ShapeCache::new(SHAPE_CACHE_CAPACITY),
            ledger: FontMatchLedger::default(),
            shape_invocations: 0,
            scratch: Buffer::new_empty(PLACEHOLDER_METRICS),
            ellipsis_scratch: EllipsisScratch::default(),
            style_ellipsis: [None; 4],
            style_ellipsis_next: 0,
            faces: Vec::new(),
            face_classes: Vec::new(),
            primaries: Vec::new(),
            line_faces: Vec::new(),
            prewarmed: false,
            declared: 0,
            prewarm_icons: Vec::new(),
            undeclared_scans: 0,
            unknown_styles: Cell::new(0),
            wrapping_numeric_styles: 0,
            numeric: NumericTables::new(library.numeric_store(), table, tag),
            numeric_landed_count: 0,
            numeric_declared_gen: 0,
            bounds: GlyphBounds::new(),
            geometry: Vec::new(),
            geometry_misses: 0,
            cut_passes: 0,
            numeric_cuts: Vec::new(),
            owner: DebugOwner::default(),
            not_sync: PhantomData,
        }
    }

    /// Register `style` and return its id: the same id for an equal style.
    /// A scan of the registered styles, meant for setup and for the theme,
    /// not per tick. Resolves the style's family on first sight. A new
    /// underlined numeric style whose table landed before scales the
    /// table's outlines here if no style did ([`Self::drain_numeric`]).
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
        if style.shape.shaping == TextShaping::Numeric && style.shape.max_lines != 1 {
            self.wrapping_numeric_styles += 1;
            if self.wrapping_numeric_styles == 1 {
                tracing::warn!(
                    max_lines = style.shape.max_lines,
                    "a numeric style that can wrap gets no numeric table and is shaped; \
                     declare it single-line (`max_lines(1)`)"
                );
            }
        }
        let numeric = self.numeric.key_for(style);
        self.styles
            .push(ResolvedStyle::new(*style, status, numeric));
        // An underlined style registered after its table landed (a palette
        // or feel switch makes new ids) has no landing to scale it at.
        if style.decoration.underline
            && let Some(key) = numeric
        {
            scale_numeric_outlines(&mut self.numeric, &mut self.bounds, &self.faces, key);
        }
        StyleId(id)
    }

    /// Count a lookup of a style id past the table.
    #[cold]
    fn note_unknown_style(&self) {
        self.unknown_styles
            .set(self.unknown_styles.get().saturating_add(1));
    }

    /// The style registered as `id`, or `None` past the table (counted).
    fn resolved(&self, id: StyleId) -> Option<&ResolvedStyle> {
        let resolved = self.styles.get(id.index());
        if resolved.is_none() {
            self.note_unknown_style();
        }
        resolved
    }

    /// The style registered as `id`; `None` for an id past the table,
    /// which is counted ([`Self::unknown_styles`]).
    #[must_use]
    pub fn text_style(&self, id: StyleId) -> Option<&TextStyle> {
        self.resolved(id).map(|resolved| &resolved.style)
    }

    /// Whether the family of the style registered as `id` is installed;
    /// `None` for an id past the table (counted).
    #[must_use]
    pub fn family_status(&self, id: StyleId) -> Option<FamilyStatus> {
        self.resolved(id).map(|resolved| resolved.status)
    }

    /// The numeric table of the style registered as `id`, once its face's
    /// table has landed ([`Self::drain_numeric`]): for a single-line
    /// (`max_lines(1)`) numeric style ([`TextShaping::Numeric`]) with no
    /// letter spacing whose spec a prewarm declared. `None` until then, for
    /// a numeric style that can wrap (warned and counted when registered,
    /// [`Self::wrapping_numeric_styles`]), for every other style, and for an
    /// id past the table (counted): take [`Self::shape`].
    ///
    /// [`NumericFace::place`] lays an accepted string out as
    /// [`Self::shape`] lays it out with no width (`max_width_px` `None`),
    /// at the style's size times the scale. Reading the table allocates
    /// nothing and shapes nothing.
    #[inline]
    #[must_use]
    pub fn numeric(&self, id: StyleId) -> Option<&NumericFace> {
        self.resolved(id)?
            .numeric
            .and_then(|key| self.numeric.get(key))
    }

    /// Number of styles currently registered in this engine's style table.
    #[inline]
    #[must_use]
    pub const fn styles_len(&self) -> usize {
        self.styles.len()
    }

    /// Borrow the style registered at dense index `index` without counting
    /// out-of-range indices in [`Self::unknown_styles`].
    #[inline]
    #[must_use]
    pub fn style_at(&self, index: usize) -> Option<&TextStyle> {
        self.styles.get(index).map(|resolved| &resolved.style)
    }

    /// Look up `id`'s registered [`TextStyle`] and the three-state status of
    /// its background [`NumericFace`] table (`Unavailable`, `Pending`, or
    /// `Ready`) in one bounds check, with zero atomic loads and zero draining.
    /// Returns `None` for an id past the table (counted in
    /// [`Self::unknown_styles`]).
    #[inline]
    #[must_use]
    pub fn numeric_status(&self, id: StyleId) -> Option<(&TextStyle, NumericStatus<'_>)> {
        let resolved = self.resolved(id)?;
        let status = match resolved.numeric {
            None => NumericStatus::Unavailable,
            Some(key) => match self.numeric.get(key) {
                Some(table) => NumericStatus::Ready(table),
                None => NumericStatus::Pending,
            },
        };
        Some((&resolved.style, status))
    }

    /// Whether the library's numeric worker has published a new table since
    /// this engine last drained, while this engine still has an unlanded
    /// declared numeric key or a mark it asked for undecided
    /// ([`Self::numeric_mark`]). Zero atomic loads once all declared keys
    /// have landed and every mark asked for is decided (or when none was
    /// declared).
    #[inline]
    #[must_use]
    pub fn numeric_pending(&self) -> bool {
        self.numeric.pending()
    }

    /// What `id`'s numeric table knows of `code`
    /// ([`NUMERIC_CODES`](crate::NUMERIC_CODES)): accepted, rejected, or
    /// pending. A mark ([`NUMERIC_MARKS`](crate::NUMERIC_MARKS)) is proved
    /// for a face on its first use: the first engine of the library to ask
    /// for it starts its proof on the numeric worker, and the table that
    /// decides it lands as a new table does ([`Self::drain_numeric`]),
    /// accepted or not. A table not landed yet is pending too. A byte that
    /// is no code is rejected. `None` for a style with no table
    /// ([`NumericStatus::Unavailable`]) or an id past the table.
    ///
    /// Cold: ask only for a figure the table did not place
    /// ([`NumericFace::place`]).
    pub fn numeric_mark(&mut self, id: StyleId, code: u8) -> Option<MarkStatus> {
        self.owner.check();
        let key = self.resolved(id)?.numeric?;
        let Some(index) = alphabet_index(code) else {
            return Some(MarkStatus::Rejected);
        };
        if index < ALPHABET_LEN {
            return Some(
                self.numeric
                    .get(key)
                    .map_or(MarkStatus::Pending, |table| table.mark(code)),
            );
        }
        Some(self.numeric.request_mark(key, index))
    }

    /// Count of [`Self::drain_numeric`] calls that landed at least one new
    /// table in this engine.
    #[inline]
    #[must_use]
    pub const fn numeric_landed_count(&self) -> u64 {
        self.numeric_landed_count
    }

    /// Generation bumped whenever prewarming declares a numeric style on this
    /// engine (so a caller can tell if a style previously seen as
    /// [`NumericStatus::Unavailable`] gained a background proof at run time).
    #[inline]
    #[must_use]
    pub const fn numeric_declared_gen(&self) -> u64 {
        self.numeric_declared_gen
    }

    /// Register (or replace) a callback invoked on the background numeric
    /// proof thread whenever the library publishes a newly proved table, so an
    /// idle window wakes to drain it. Unregistered automatically when this
    /// engine drops.
    ///
    /// It runs right after the table shows, while a frame may be measuring,
    /// so it must not allocate or block: wake the window and return.
    pub fn set_numeric_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.owner.check();
        self.numeric.set_waker(Arc::new(wake));
    }

    /// Take the numeric tables proved since the last call. Call it at frame
    /// start: zero atomic loads once every declared numeric key has landed
    /// and every mark asked for is decided, and one load + compare while a
    /// declared table or a mark is still pending. Returns whether a table
    /// landed.
    ///
    /// The frame start a table lands on also scales its accepted
    /// characters' outlines (25 at most), once per table and again when a
    /// mark's proof replaces it, when an
    /// underlined style draws from it ([`Self::numeric_underline_cuts`]),
    /// all through one scaler: about 4.0 µs for IBM Plex Sans's 19 on a
    /// rasterizer that scaled nothing before (12 allocations, once: its
    /// outline buffers and the face's entry) and 3.5 µs on one that did
    /// (none), against 7.0 and 6.4 µs with a scaler for each character
    /// (`what_a_table_s_outline_warm_up_costs`, release, medians of 8 runs
    /// alternated with the older code, 2026-12-12, beside other builds).
    /// It happens once per declared table, normally in one drain a few
    /// frames after a window opens.
    #[inline]
    pub fn drain_numeric(&mut self) -> bool {
        self.owner.check();
        if self.numeric.pending() && self.numeric.drain() {
            self.numeric_landed_count = self.numeric_landed_count.wrapping_add(1);
            self.warm_numeric_outlines();
            true
        } else {
            false
        }
    }

    /// Scale the outlines of each landed table an underlined numeric style
    /// draws from, once per table ([`scale_numeric_outlines`]): at the
    /// frame start a table lands on, and where a prewarm keys a style to a
    /// table that landed before. An engine that underlines no numeric
    /// style scales nothing.
    #[cold]
    #[inline(never)]
    fn warm_numeric_outlines(&mut self) {
        for resolved in &self.styles {
            if resolved.style.decoration.underline
                && let Some(key) = resolved.numeric
            {
                scale_numeric_outlines(&mut self.numeric, &mut self.bounds, &self.faces, key);
            }
        }
    }

    /// The shape of `text` in the style registered as `id`, at
    /// `max_width_px` device pixels, shaped at `scale`; see
    /// [`Self::shape_style`]. `None` for an id past the table, which is
    /// counted ([`Self::unknown_styles`]) and shapes nothing.
    pub fn shape(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Option<&Arc<ShapedText>> {
        // First, so a second thread asserts in debug builds whether or not
        // the id is in the table.
        self.owner.check();
        if id.index() >= self.styles.len() {
            self.note_unknown_style();
            return None;
        }
        let slot = self.lookup_slot(text, id, max_width_px, scale);
        Some(self.cache.shaped(slot))
    }

    /// Look up or shape `(text, id, max_width_px, scale)` in the cache,
    /// marking hits in the frame clock and leaving fresh inserts stamped as
    /// inserted. Caller must have validated `id.index() < self.styles.len()`.
    #[inline]
    fn lookup_slot(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Slot {
        let resolved = &mut self.styles[id.index()];
        let key = resolved.key_for(text, max_width_px, scale);
        if let Some(slot) = self.cache.find(key, text, &resolved.style) {
            self.cache.touch(slot);
            slot
        } else {
            self.shape_miss_for_id(key, text, id, scale)
        }
    }

    /// The shape of `text` in the style registered as `id`, at `max_width_px`
    /// whole device pixels and `scale`, paired with a retained [`ShapeHandle`].
    ///
    /// When `handle` is `Some(h)` and still names a live cache slot in this
    /// engine whose generation, style, scale/hinting, width fit, and exact
    /// `text` bytes all match, this performs no text hashing and no hash-table
    /// probe (one metadata check plus one byte-slice equality check of `text`),
    /// marks the slot hit in the frame clock, and returns `Some((h, shaped))`.
    /// Whenever `handle` is `None`, stale (evicted), from another engine, or
    /// mismatched on any input, it falls back seamlessly to the normal
    /// lookup/shaping path and returns the refreshed handle.
    ///
    /// Returns `None` for an `id` past the style table (counted in
    /// [`Self::unknown_styles`]) without shaping.
    pub fn shape_with_handle(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
        handle: Option<ShapeHandle>,
    ) -> Option<(ShapeHandle, &Arc<ShapedText>)> {
        self.owner.check();
        let Some(resolved) = self.styles.get_mut(id.index()) else {
            self.note_unknown_style();
            return None;
        };
        resolved.ensure_scale(scale);
        let req_width = WidthKey::for_px_bounded(resolved.bounds_width, max_width_px);
        if let Some(handle) = handle
            && self.cache.matches_handle(
                handle,
                &resolved.key_prefix,
                req_width,
                text,
                &resolved.style,
            )
        {
            return Some((handle, self.cache.get_validated(handle)));
        }
        let key = resolved.key_prefix.key_with_width(text, req_width);
        let slot = if let Some(slot) = self.cache.find(key, text, &resolved.style) {
            self.cache.touch(slot);
            slot
        } else {
            self.shape_miss_for_id(key, text, id, scale)
        };
        Some(self.cache.handle_and_shaped(slot))
    }

    /// Keep the shape `handle` names from being dropped when the cache is
    /// full, until as many [`Self::unpin`]s: for text a widget shapes ahead
    /// of the frames that draw it (a table's column words), so a frame
    /// that draws it after a long while does not shape it again. `handle`
    /// is a live handle of this engine's, as [`Self::shape_with_handle`]
    /// returns it; another engine's, or one whose slot has since taken
    /// another shape, pins nothing (`false`).
    ///
    /// Pins hold at most a sixteenth of the cache's slots (625 of 10,000)
    /// and a slot at most `u16::MAX` counts: past either the pin is
    /// refused (`false`, counted in [`Self::pins_refused`]) and the shape
    /// stays cached as any other. Eviction steps past pinned slots: a
    /// cache with no pin pays one branch an eviction, and lookups and hits
    /// pay nothing either way. The first pin allocates the cache's counts
    /// (20 KB).
    #[cold]
    pub fn pin(&mut self, handle: ShapeHandle) -> bool {
        self.owner.check();
        self.cache
            .slot_of_live_handle(handle, true)
            .is_some_and(|slot| self.cache.pin(slot))
    }

    /// Release one pin taken by [`Self::pin`] with `handle`: the slot it
    /// named, whatever its shape now (a pinned slot keeps its pins when a
    /// shape of the same key replaces it). A handle with no pin left is a
    /// caller's bug: a debug assert, and nothing in release.
    #[cold]
    pub fn unpin(&mut self, handle: ShapeHandle) {
        self.owner.check();
        match self.cache.slot_of_live_handle(handle, false) {
            Some(slot) => self.cache.unpin(slot),
            None => debug_assert!(false, "{handle:?} is not this engine's"),
        }
    }

    /// The distinct cache slots pinned now ([`Self::pin`]).
    #[must_use]
    pub fn pinned(&self) -> usize {
        self.cache.pinned()
    }

    /// Pins refused since the engine was made: past the cap or a full
    /// count ([`Self::pin`]).
    #[must_use]
    pub const fn pins_refused(&self) -> u64 {
        self.cache.pins_refused()
    }

    /// Test-only O(1) lookup by `(engine_tag, slot, generation)` alone,
    /// marking the slot hit in the frame clock on a match and returning `None`
    /// once evicted, overwritten, or issued by another engine.
    ///
    /// Wrong-pixels hazard if exposed broadly: does not check `id`, `text`,
    /// `max_width_px`, or `scale` (a scale change between measure and paint
    /// would still resolve the old scale's live slot). Production callers must
    /// use [`Self::shape_with_handle`], or hand a handle it has just returned
    /// to [`Self::decorated_shape`].
    #[cfg(test)]
    #[inline]
    pub(crate) fn resolve_handle(&mut self, handle: ShapeHandle) -> Option<&Arc<ShapedText>> {
        self.owner.check();
        self.cache.resolve_handle(handle)
    }

    /// The shape of `text` in `style` at `max_width_px` whole device pixels
    /// (`None`: no width), shaped at `scale` (font size and letter spacing
    /// multiplied by it; the width is already in device pixels). A width
    /// past [`MAX_EXACT_PX`](crate::MAX_EXACT_PX) is no
    /// width.
    ///
    /// The width is whole so a measure and a paint that hand it the same
    /// pixels share one key and one shape: logical widths multiplied by a
    /// fractional scale come back an ulp off, and an ellipsis label that
    /// fits would be cut.
    ///
    /// A hit hashes the text once, takes no lock, allocates nothing and
    /// shapes nothing. A miss shapes once.
    pub fn shape_style(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> &Arc<ShapedText> {
        self.owner.check();
        let key = TextKey::scaled_px(text, style, max_width_px, scale);
        if let Some(slot) = self.cache.find(key, text, style) {
            return self.cache.get(slot);
        }
        let slot = self.shape_miss_for_style(key, text, style, scale);
        self.cache.shaped(slot)
    }

    /// One line of the style registered as `id` with no text in it, at
    /// `scale`, in device pixels: its height and baseline, as a one-line
    /// shape in that style lays them out. `None` for an id past the table
    /// (counted).
    ///
    /// Its height comes from a shape of a short sample
    /// (`"Ag 0123456789.,-+%:()"`, the prewarm's) outside the shape cache,
    /// its baseline from the style's primary face. Both are kept on the
    /// style for the last scale asked, so later calls at that scale read
    /// the style table: no hash, no probe, no allocation. Another scale
    /// replaces them (one engine serves one window's scale).
    pub fn line_box(&mut self, id: StyleId, scale: f32) -> Option<LineBox> {
        self.owner.check();
        let resolved = self.resolved(id)?;
        if let Some((bits, line)) = resolved.line_box
            && bits == scale.to_bits()
        {
            return Some(line);
        }
        Some(self.line_box_miss(id, scale))
    }

    #[cold]
    fn line_box_miss(&mut self, id: StyleId, scale: f32) -> LineBox {
        let style = self.styles[id.index()].style;
        let scaled = self.scaled(&style, scale);
        let buffer = TextBuffer::new_in(
            self.take_scratch(),
            &mut self.fonts,
            PREWARM_SAMPLE,
            &scaled,
            None,
            CacheKeyFlags::empty(),
        );
        self.shape_invocations += 1;
        let height = buffer.size().height;
        let baseline = self.line_face(&scaled).map_or_else(
            || buffer.first_baseline().unwrap_or(height),
            |face| {
                let metrics = buffer.buffer().metrics();
                face.baseline(0.0, metrics.font_size, metrics.line_height)
            },
        );
        let line = LineBox { height, baseline };
        self.keep_scratch(buffer.into_buffer());
        self.styles[id.index()].line_box = Some((scale.to_bits(), line));
        line
    }

    /// Where the style registered as `id` draws its underline and
    /// strikethrough, in points ([`DecorationGeometry::from_metrics`]):
    /// from its primary face, the face prewarm finds for it, at its size.
    /// `None` for an id past the table (counted).
    ///
    /// A declared style that draws a decoration has it from
    /// [`Self::prepared`]; any other style works it out on its first call
    /// and keeps it, so later calls read a table. That first call finds
    /// the face as a shape does, which a style no prewarm declared pays as
    /// a font-match scan (counted, as a shape's is) unless a shape in it
    /// came first.
    pub fn decoration_geometry(&mut self, id: StyleId) -> Option<DecorationGeometry> {
        self.owner.check();
        if let Some(Some(geometry)) = self.geometry.get(id.index()) {
            return Some(*geometry);
        }
        let style = self.resolved(id)?.style;
        Some(self.geometry_miss(id, &style))
    }

    /// Work out the geometry of every declared style that draws a
    /// decoration, the table sized to the declared styles
    /// ([`Self::prepared`]): start-up work, so their first decorated paint
    /// reads a table (design note 1.13b §3.2 item 2), the decoration
    /// verb's first use in any declared style, decorated or not, fills a
    /// slot and grows nothing in a frame (32 bytes a declared style), and,
    /// when a numeric style is underlined, the list its figures' underline
    /// extents are kept in ([`Self::numeric_underline_cuts`]) and the
    /// shared band extents they are measured into, so its first underlined
    /// figure allocates neither. Not counted as misses.
    pub(crate) fn prewarm_decorations(&mut self) {
        let declared = self.declared as usize;
        if self.geometry.len() < declared {
            self.geometry.resize(declared, None);
        }
        for index in 0..declared {
            let style = self.styles[index].style;
            if style.decoration == TextDecoration::NONE {
                continue;
            }
            if self.geometry[index].is_none() {
                self.geometry[index] =
                    Some(DecorationGeometry::from_metrics(&self.metrics_of(&style)));
                let numeric = self.styles[index].numeric.is_some();
                if numeric && style.decoration.underline && self.numeric_cuts.capacity() == 0 {
                    self.numeric_cuts.reserve_exact(NUMERIC_CUTS_CAPACITY);
                    self.bounds.hold_band_extents();
                }
            }
        }
    }

    /// The metrics the style registered as `id` takes its
    /// [`DecorationGeometry`] from ([`Self::decoration_geometry`]): its
    /// primary face's tables at its size, with the fallbacks. `None` for an
    /// id past the table (counted). Read again on every call, not kept.
    pub fn decoration_metrics(&mut self, id: StyleId) -> Option<DecorationMetrics> {
        self.owner.check();
        let style = self.resolved(id)?.style;
        Some(self.metrics_of(&style))
    }

    #[cold]
    fn geometry_miss(&mut self, id: StyleId, style: &TextStyle) -> DecorationGeometry {
        let geometry = DecorationGeometry::from_metrics(&self.metrics_of(style));
        self.geometry_misses += 1;
        if self.geometry.len() <= id.index() {
            self.geometry.resize(id.index() + 1, None);
        }
        self.geometry[id.index()] = Some(geometry);
        geometry
    }

    /// `style`'s decoration metrics from the face prewarm finds for it.
    fn metrics_of(&mut self, style: &TextStyle) -> DecorationMetrics {
        self.note_match(style);
        primary_font(&mut self.fonts, style).map_or_else(
            || DecorationMetrics::without_face(style.font_size),
            |font| DecorationMetrics::of_face(font.as_swash(), style.font_size),
        )
    }

    /// What places the lines of `style`: its primary face's ascent and
    /// descent, looked up once for each family, weight and slant asked.
    fn line_face(&mut self, style: &TextStyle) -> Option<LineFace> {
        let ask = FontSpec::of(style);
        if let Some((_, face)) = self.line_faces.iter().find(|(held, _)| *held == ask) {
            return *face;
        }
        let face = primary_font(&mut self.fonts, style).and_then(|font| LineFace::of(&font));
        self.line_faces.push((ask, face));
        face
    }

    /// The decoration lines of `text` in the style registered as `id`, as
    /// [`Self::shape_with_handle`] shapes it (`handle` one it returned, or
    /// `None`): the shape, the style's [`DecorationGeometry`], and for an
    /// underlined style the underline's pieces. `None` for a style with no
    /// decoration, and for an id past the table (counted).
    ///
    /// The pieces are made on the shape's first underlined call
    /// ([`Self::cut_passes`]) and kept in its cache slot until the slot
    /// takes another shape: later calls read them. They are the same for
    /// every style that shares the shape's key and its underline's device
    /// rows, so its decoration is not in the key; a style of another size
    /// at another scale can share the key, and its underline makes them
    /// again.
    pub fn decorated(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
        handle: Option<ShapeHandle>,
    ) -> Option<Decorated<'_>> {
        self.owner.check();
        if self.resolved(id)?.style.decoration == TextDecoration::NONE {
            return None;
        }
        let (handle, _) = self.shape_with_handle(text, id, max_width_px, scale, handle)?;
        self.decorated_shape(handle, id, scale)
    }

    /// [`Self::decorated`] for the shape `handle` names, which
    /// [`Self::shape_with_handle`] has just returned for `id` at `scale`
    /// (the cache unchanged since): no key, no text compare, no lookup. A
    /// handle no longer live (its slot took another shape) gives `None`,
    /// as does a style with no decoration or an id past the table
    /// (counted).
    ///
    /// Wrong-pixels hazard, not a memory one: the handle is checked by its
    /// engine, slot and generation alone, so a live handle to another
    /// text's shape, or one shaped for another style or scale, gives that
    /// shape's glyphs with this style's lines at this scale. Hand it only
    /// the handle the shape call just returned for the same text, `id` and
    /// `scale`.
    ///
    /// The style is read once; the underline's band is worked out for an
    /// underlined style only, and its kept pieces checked once.
    pub fn decorated_shape(
        &mut self,
        handle: ShapeHandle,
        id: StyleId,
        scale: f32,
    ) -> Option<Decorated<'_>> {
        self.owner.check();
        let decoration = self.resolved(id)?.style.decoration;
        if decoration == TextDecoration::NONE {
            return None;
        }
        let slot = self.cache.live_slot(handle)?;
        let geometry = match self.geometry.get(id.index()) {
            Some(Some(geometry)) => *geometry,
            _ => self.geometry_of(id)?,
        };
        if decoration.underline {
            let made = CutsFor {
                band: geometry.underline.band(scale),
                pad: geometry.underline.thickness * scale,
            };
            if !self.cache.has_cuts(slot, made) {
                self.cut_pass(slot, made);
            }
        }
        Some(Decorated {
            shaped: self.cache.shaped(slot),
            geometry,
            decoration,
            underline: decoration
                .underline
                .then(|| UnderlinePieces::new(self.cache.kept_cuts(slot))),
        })
    }

    /// A style's geometry worked out on a call: one registered at run
    /// time, on its first decorated paint.
    #[cold]
    #[inline(never)]
    fn geometry_of(&mut self, id: StyleId) -> Option<DecorationGeometry> {
        let style = self.resolved(id)?.style;
        Some(self.geometry_miss(id, &style))
    }

    /// Make and keep the underline pieces of the shape in `slot` for the
    /// stroke `made`: once a shape and stroke.
    #[cold]
    #[inline(never)]
    fn cut_pass(&mut self, slot: Slot, made: CutsFor) {
        let list =
            self.bounds
                .underline_pieces(self.cache.shaped(slot), made.band, made.pad, &self.faces);
        self.cache.set_cuts(slot, made, list);
        self.cut_passes += 1;
    }

    /// The underline cuts of a numeric figure: the characters `bytes`,
    /// their glyphs `placed` from `id`'s landed numeric table at `size`
    /// device pixels and `scale`, on the line whose baseline is `line_y`
    /// (as [`NumericFace::place`] and [`NumericFace::locate`] took them),
    /// cut the style's underline as a shaped run's glyphs do
    /// ([`Self::decorated`]): each one's outline within the underline's
    /// band, widened by the stroke's device thickness, in device pixels
    /// from the figure's left. They are written to the start of `out`,
    /// sorted and merged, and returned; once `out` is full, the glyphs
    /// after cut nothing.
    ///
    /// Each character's extent at each x bin is the shaped cut pass's own
    /// (the same outline read, so a figure cuts where the same glyphs
    /// shaped would, to the bit), asked once per style, size, scale and
    /// line, at the first underlined figure that draws it, and kept with
    /// the style: a warm figure costs an array read a glyph, no hash
    /// lookup and no allocation, and a clear of the shared boxes and
    /// extents does not make it measure again. The engine keeps 64 such
    /// keys: a new key when all 64 are held starts the list again, so with
    /// more keys drawn than that, a key measures again after each restart.
    /// The table's characters' outlines are scaled once, when the table
    /// lands or when an underlined style that draws from it is registered
    /// or keyed to it later ([`Self::drain_numeric`]), so a character no
    /// frame drew before, measured at its first figure, does not grow the
    /// rasterizer's buffers either.
    /// A style with no landed table, no underline geometry or an unknown id
    /// cuts nothing. The table's face is open: a table lands for a style
    /// prewarm declared, which shaped its sample in that face.
    #[expect(
        clippy::too_many_arguments,
        reason = "the figure as its paint placed it: its characters, glyphs, size and line"
    )]
    pub fn numeric_underline_cuts<'o>(
        &mut self,
        id: StyleId,
        bytes: &[u8],
        placed: &[GlyphPlace],
        size: f32,
        scale: f32,
        line_y: f32,
        out: &'o mut [[f32; 2]],
    ) -> &'o [[f32; 2]] {
        self.owner.check();
        debug_assert_eq!(bytes.len(), placed.len(), "a glyph a byte");
        let Some(geometry) = self.decoration_geometry(id) else {
            return &out[..0];
        };
        let Some(table) = (self.resolved(id))
            .and_then(|resolved| resolved.numeric)
            .and_then(|key| self.numeric.get(key))
        else {
            return &out[..0];
        };
        debug_assert!(
            (self.faces)
                .binary_search_by_key(&table.face_index(), |(held, _)| *held)
                .is_ok(),
            "{id:?}'s numeric face is open"
        );
        let held = [size.to_bits(), scale.to_bits(), line_y.to_bits()];
        let at = match (self.numeric_cuts.iter())
            .position(|cuts| cuts.style == id && cuts.held == held)
        {
            Some(at) => at,
            None => new_numeric_cuts(&mut self.numeric_cuts, id, held),
        };
        let cuts = &mut self.numeric_cuts[at];
        let band = geometry.underline.band(scale);
        let pad = geometry.underline.thickness * scale;
        // The row the glyphs and the line hang from, truncated as a shaped
        // run's is ([`GlyphRun::baseline`]).
        let baseline = line_y as i32 as f32;
        let rows = [baseline + band[0], baseline + band[1]];
        let mut len = 0;
        for (&byte, glyph) in bytes.iter().zip(placed) {
            if len == out.len() {
                break;
            }
            let Some(index) = alphabet_index(byte) else {
                continue;
            };
            let (key, [x, y]) = table.locate(glyph, size, scale, line_y);
            let slot = &mut cuts.extents[index][key.x_bin() as usize];
            if matches!(*slot, HeldCut::Unasked) {
                self.bounds.hold_band_extents();
                *slot = (self.bounds.cut_extent(key, y, rows, &self.faces))
                    .map_or(HeldCut::Nothing, HeldCut::Extent);
            }
            if let HeldCut::Extent([x0, x1]) = *slot {
                let x = x as f32;
                out[len] = [x + x0 - pad, x + x1 + pad];
                len += 1;
            }
        }
        let kept = merge_cuts(&mut out[..len]);
        &out[..kept]
    }

    /// The numeric styles' underline extents kept (tests).
    #[cfg(test)]
    pub(crate) fn numeric_cuts_held(&self) -> usize {
        self.numeric_cuts.len()
    }

    /// The room for numeric styles' underline extents (tests).
    #[cfg(test)]
    pub(crate) fn numeric_cuts_room(&self) -> usize {
        self.numeric_cuts.capacity()
    }

    /// The room for the shared underline band extents (tests).
    #[cfg(test)]
    pub(crate) fn band_extents_room(&self) -> usize {
        self.bounds.bands_room()
    }

    /// The glyph boxes held, and the room of the image their colour glyphs
    /// are measured in (tests).
    #[cfg(test)]
    pub(crate) fn glyph_boxes_room(&self) -> (usize, usize) {
        (self.bounds.len(), self.bounds.image_room())
    }

    /// Whether the outlines of `id`'s numeric table were scaled for an
    /// underline ([`Self::warm_numeric_outlines`]; tests).
    #[cfg(test)]
    pub(crate) fn numeric_outlines_warm(&self, id: StyleId) -> bool {
        (self.resolved(id))
            .and_then(|resolved| resolved.numeric)
            .is_some_and(|key| self.numeric.scaled(key))
    }

    /// Outlines the warm-ups scaled, one per glyph
    /// ([`Self::warm_numeric_outlines`]; tests).
    #[cfg(test)]
    pub(crate) fn outlines_warmed(&self) -> u64 {
        self.bounds.outlines_warmed
    }

    /// [`Self::warm_numeric_outlines`], for the timed test of its cost.
    #[cfg(test)]
    pub(crate) fn warm_numeric_outlines_now(&mut self) {
        self.warm_numeric_outlines();
    }

    /// Forget that `id`'s numeric table's outlines were scaled, and with
    /// `fresh` start the glyph boxes, extents and rasterizer again (tests:
    /// what the warm-up costs).
    #[cfg(test)]
    pub(crate) fn unscale_numeric_outlines(&mut self, id: StyleId, fresh: bool) {
        if let Some(key) = self
            .styles
            .get(id.index())
            .and_then(|resolved| resolved.numeric)
        {
            self.numeric.unmark(key);
        }
        if fresh {
            self.bounds = GlyphBounds::new();
        }
    }

    /// Start the glyph boxes and band extents again, as a full map does
    /// (tests).
    #[cfg(test)]
    pub(crate) fn forget_glyph_bounds(&mut self) {
        self.bounds = GlyphBounds::new();
    }

    /// Underline piece lists made ([`Self::decorated`]): one per shape, on
    /// its first underlined call, and again after its slot took another
    /// shape.
    #[must_use]
    pub const fn cut_passes(&self) -> u64 {
        self.cut_passes
    }

    /// The underline cuts of `text` in the underlined style `id` at `scale`,
    /// per displayed run, as the cut pass makes them before it turns them
    /// into the pieces it keeps: what the cut tests read.
    #[cfg(test)]
    pub(crate) fn underline_cuts(
        &mut self,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Vec<Vec<[f32; 2]>> {
        let geometry = self.decoration_geometry(id).expect("a known style");
        let (band, pad) = (
            geometry.underline.band(scale),
            geometry.underline.thickness * scale,
        );
        let shaped = Arc::clone(
            self.shape(text, id, max_width_px, scale)
                .expect("a known style"),
        );
        let list = self.bounds.underline_cuts(&shaped, band, pad, &self.faces);
        UnderlinePieces::new(&list)
            .runs()
            .map(<[[f32; 2]]>::to_vec)
            .collect()
    }

    /// The room the geometry table keeps, in styles.
    #[cfg(test)]
    pub(crate) fn geometry_room(&self) -> usize {
        self.geometry.capacity()
    }

    /// The underline band extents measured from outlines so far.
    #[cfg(test)]
    pub(crate) const fn bands_measured(&self) -> u64 {
        self.bounds.bands_measured
    }

    /// The room the shape cache keeps for underline cuts, in slots.
    #[cfg(test)]
    pub(crate) fn cuts_room(&self) -> usize {
        self.cache.cuts_room()
    }

    /// The scratch buffer, for a shape to make in and hand back
    /// ([`Self::keep_scratch`]); an empty placeholder takes its place until
    /// then.
    fn take_scratch(&mut self) -> Buffer {
        std::mem::replace(&mut self.scratch, Buffer::new_empty(PLACEHOLDER_METRICS))
    }

    /// Keep `buffer` for the next shape when it is label-sized: room for
    /// at most [`SCRATCH_MAX_LINES`] lines and at most
    /// [`SCRATCH_MAX_TEXT`] bytes of text. A larger one is dropped, as
    /// every shape's buffer was before buffers were reused, and the next
    /// shape starts from the empty placeholder.
    fn keep_scratch(&mut self, buffer: Buffer) {
        let text: usize = buffer.lines.iter().map(|line| line.text().len()).sum();
        if buffer.lines.capacity() <= SCRATCH_MAX_LINES && text <= SCRATCH_MAX_TEXT {
            self.scratch = buffer;
        }
    }

    /// `style` at `scale` (font size and letter spacing multiplied by it),
    /// noting a font-match scan an undeclared style pays inside a frame.
    fn scaled(&mut self, style: &TextStyle, scale: f32) -> TextStyle {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        self.note_match(&scaled);
        scaled
    }

    /// Note a font-match lookup of `style`'s key in the ledger, counting
    /// and warning once of a scan an undeclared style pays inside a frame.
    fn note_match(&mut self, scaled: &TextStyle) {
        if self.ledger.observe(scaled) && self.prewarmed {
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
    }

    #[cold]
    fn shape_miss_for_id(&mut self, key: TextKey, text: &str, id: StyleId, scale: f32) -> Slot {
        let style = self.styles[id.index()].style;
        let mut ellipsis = self.styles[id.index()].ellipsis;
        let slot = self.shape_miss(key, text, &style, scale, &mut ellipsis);
        self.styles[id.index()].ellipsis = ellipsis;
        slot
    }

    #[cold]
    fn shape_miss_for_style(
        &mut self,
        key: TextKey,
        text: &str,
        style: &TextStyle,
        scale: f32,
    ) -> Slot {
        let style_key = key.ellipsis_style_key();
        let hit = self
            .style_ellipsis
            .iter()
            .flatten()
            .find_map(|&(cached_key, metrics)| (cached_key == style_key).then_some(metrics));
        let mut ellipsis = hit;
        let slot = self.shape_miss(key, text, style, scale, &mut ellipsis);
        if hit.is_none()
            && let Some(metrics) = ellipsis
        {
            let idx = usize::from(self.style_ellipsis_next);
            self.style_ellipsis[idx] = Some((style_key, metrics));
            self.style_ellipsis_next = (self.style_ellipsis_next + 1) & 3;
        }
        slot
    }

    #[cold]
    fn shape_miss(
        &mut self,
        key: TextKey,
        text: &str,
        style: &TextStyle,
        scale: f32,
        ellipsis: &mut Option<EllipsisMetrics>,
    ) -> Slot {
        let scaled = self.scaled(style, scale);
        let max_width = key.width().shaping_width();
        let hinting = crate::raster::hinting(scale, scaled.font_size);
        // A figure in a style a numeric table can serve takes the table's
        // whole-pixel pitch in the hinted regime, whether the table landed
        // or not, so it does not move when it lands.
        let pitch = scaled.shape.shaping == TextShaping::Numeric
            && scaled.shape.max_lines == 1
            && scaled.shape.letter_spacing == 0.0
            && crate::numeric::snaps_digit_pitch(scale, scaled.font_size);
        let scratch_buffer = self.take_scratch();
        let mut ctx = EllipsisContext {
            scratch: &mut self.ellipsis_scratch,
            metrics: ellipsis,
            pitch,
        };
        let buffer = TextBuffer::new_in_with_ellipsis(
            scratch_buffer,
            &mut self.fonts,
            text,
            &scaled,
            max_width,
            hinting,
            &mut ctx,
        );
        self.ellipsis_scratch.trim_to_bound(SCRATCH_MAX_TEXT);
        self.shape_invocations += 1;
        let face = self.line_face(&scaled);
        let mut shaped = ShapedText::on_face(&buffer, face);
        // An ellipsized style's shape takes the pitch only whole (a cut
        // shape is not simple) and only where the pitch keeps it inside its
        // width: there the table's figure is too wide too, and falls back
        // to this shape. The ellipsis search kept whole a figure that fits
        // on the pitch, though not on the shaper's width
        // (`EllipsisContext::pitch`), as the table draws it.
        if pitch {
            let limit = max_width.filter(|_| scaled.shape.overflow == TextOverflow::Ellipsis);
            crate::numeric::snap_shape(&mut shaped, &buffer, text, limit);
            debug_assert!(
                shaped.fit.truncated || limit.is_none_or(|limit| shaped.size.width <= limit),
                "{text:?}: a whole figure kept for the pitch took it"
            );
        }
        self.note_faces(&buffer, &mut shaped);
        shaped.ink = self.bounds.ink_of(&shaped, &self.faces);
        if let Some(family) = scaled.shape.family {
            self.note_family(family, &buffer);
        }
        self.keep_scratch(buffer.into_buffer());
        let crowded = self.cache.crowded_frames();
        let slot = self.cache.insert(key, text, &scaled, Arc::new(shaped));
        if crowded == 0 && self.cache.crowded_frames() == 1 {
            tracing::warn!(
                capacity = SHAPE_CACHE_CAPACITY.get(),
                "a frame used every shape the cache holds (less the pinned ones) and asked for \
                 another: its texts outnumber the cache, which drops shapes the frame is using \
                 (counted in crowded_frames)"
            );
        }
        slot
    }

    /// Prewarm one declared style ([`Self::prewarm`], in `prewarm.rs`,
    /// which reads the clock: this file reads none). `lap` is called before
    /// the scan and after each part (scan, face, plan). Returns the face,
    /// whether the engine scanned, and whether it met the face here first.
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
        .map(|font| FaceKey::drawn(&font, self.fonts.db(), attrs.weight));
        // A numeric style's face is proved off this thread; its styles
        // take the table once it lands.
        if spec.shaping == TextShaping::Numeric
            && let Some(face) = face
            && self.numeric.declare(&self.fonts, *spec, face)
        {
            self.numeric_declared_gen = self.numeric_declared_gen.wrapping_add(1);
            for resolved in &mut self.styles {
                resolved.numeric = self.numeric.key_for(&resolved.style);
            }
            // A style keyed here to a table that landed before (another
            // spec drawn in the same face) has no landing to scale it at.
            self.warm_numeric_outlines();
        }
        lap();
        let buffer = TextBuffer::new_in(
            self.take_scratch(),
            &mut self.fonts,
            PREWARM_SAMPLE,
            &style,
            None,
            CacheKeyFlags::empty(),
        );
        lap();
        self.shape_invocations += 1;
        let face_first_seen = face.is_some_and(|face| {
            self.table.index_of(face.id).is_none_or(|index| {
                self.faces
                    .binary_search_by_key(&index, |(held, _)| *held)
                    .is_err()
            })
        });
        // Kept here, so no shape in a frame looks the style's face up.
        let line_face = self.line_face(&style);
        let mut shaped = ShapedText::on_face(&buffer, line_face);
        self.note_faces(&buffer, &mut shaped);
        if let Some(face) = face
            && !self.primaries.iter().any(|(known, ..)| known == spec)
        {
            // The glyphs the sample drew in the face, which a feature of
            // the style (a numeric style's `tnum`) may have moved off the
            // cmap's: the template takes them too.
            let mut sample: Vec<u16> = Vec::new();
            for glyph in buffer.buffer().layout_runs().flat_map(|run| run.glyphs) {
                if glyph.font_id == face.id
                    && glyph.glyph_id != 0
                    && !sample.contains(&glyph.glyph_id)
                {
                    sample.push(glyph.glyph_id);
                }
            }
            self.primaries.push((*spec, face, sample));
        }
        if let Some(family) = spec.family {
            self.note_family(family, &buffer);
        }
        self.keep_scratch(buffer.into_buffer());
        (face, scanned, face_first_seen)
    }

    /// From now on, a scan inside a shape is an undeclared style's.
    pub(crate) fn mark_prewarmed(&mut self) {
        self.prewarmed = true;
    }

    /// Hand the engine to another thread: forget the thread that used it,
    /// so the next thread to use it owns it (debug builds; a release build
    /// keeps no owner). `&mut self` proves no other reference exists. Call
    /// it only where the calling thread will not use the engine again, as
    /// a window's engine moves from the thread that built the window to
    /// the thread that runs its frames.
    pub fn release(&mut self) {
        self.owner = DebugOwner::default();
    }

    /// The debug owner check every use of the engine makes (no-op in a
    /// release build).
    pub(crate) fn check_owner(&mut self) {
        self.owner.check();
    }

    /// Whether a thread has used the engine since it was built or last
    /// released (debug test builds only: a release build keeps no owner).
    #[cfg(all(test, debug_assertions))]
    pub(crate) const fn owned(&self) -> bool {
        self.owner.owned()
    }

    /// The declared styles [`Self::prepared`] registered: ids
    /// `0..declared`.
    pub(crate) fn declared_ids(&self) -> impl ExactSizeIterator<Item = StyleId> + use<> {
        (0..self.declared).map(|index| StyleId::at(index as u16))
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

    /// Shapes made: one per shape-cache or line-box miss and one per
    /// style prewarmed, and an ellipsis search is one.
    #[must_use]
    pub const fn shape_invocations(&self) -> u64 {
        self.shape_invocations
    }

    /// Shape plans this engine's font system built: one each time a shape
    /// used a face, script and features whose plan it did not hold. After
    /// [`Self::prewarm`], a declared style builds none.
    #[cfg(test)]
    pub(crate) const fn shape_plans_built(&self) -> u64 {
        self.fonts.shape_plans_built()
    }

    /// Shapes the cache evicted to make room for others: a label whose
    /// shape was evicted shapes again on its next measure or paint, in a
    /// frame that may change no text (a resize drag's new widths).
    #[must_use]
    pub const fn evictions(&self) -> u64 {
        self.cache.evictions()
    }

    /// Validated [`ShapeHandle`] fast-path hits served by
    /// [`Self::shape_with_handle`] with no text hashing and no hash-table
    /// probe. Available in tests and with the `counters` feature; compiled out
    /// of production release builds.
    #[cfg(any(test, feature = "counters"))]
    #[must_use]
    pub const fn handle_hits(&self) -> u64 {
        self.cache.handle_hits()
    }

    /// Hash-table probes performed by the shape cache's slow lookup path
    /// ([`Self::shape`], [`Self::shape_style`], or a [`Self::shape_with_handle`]
    /// fallback). Available in tests and with the `counters` feature; compiled
    /// out of production release builds.
    #[cfg(any(test, feature = "counters"))]
    #[must_use]
    pub fn table_probes(&self) -> u64 {
        self.cache.table_probes()
    }

    /// Start a frame for the shape cache: a full cache keeps the current and
    /// previous active frames' shapes, drops stale insert-only entries first,
    /// then oldest stale hit entries (preserving chronological order across
    /// the last 62 active frames), then previous-frame entries, and falls
    /// back to an O(1) drop if a single frame crowds every slot.
    ///
    /// Frames that performed no lookup or insert clear the crowded flag and
    /// return without advancing the clock or losing retained recency. Active
    /// frames advance the clock in O(1) without reading entries, except when
    /// the frame byte wraps past 250 (after the first 126 active frames and
    /// every 64 active frames thereafter), which runs a three-way remap over
    /// the held entries to shift the recent 62-frame window down by 128 and
    /// mark older entries stale.
    ///
    /// The window calls this at the start of each frame; an owner that never
    /// calls it treats its entire lifetime as one frame, so once full every
    /// eviction runs in crowded mode (`crowded_frames()` becomes 1 and the
    /// once-only crowding warning fires).
    #[inline]
    pub fn begin_frame(&mut self) {
        self.owner.check();
        self.cache.begin_frame();
    }

    /// Frames whose texts outnumbered the shape cache: each used every
    /// entry and still asked for another shape, so the cache dropped shapes
    /// that frame was using and they shaped again. The first is warned
    /// about. Nonzero in a steady app means its frames hold more texts
    /// than the cache's 10,000.
    #[must_use]
    pub const fn crowded_frames(&self) -> u64 {
        self.cache.crowded_frames()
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

    /// Lookups of a style id past this engine's table, which answered
    /// `None` ([`Self::shape`], [`Self::line_box`], [`Self::text_style`],
    /// [`Self::family_status`], [`Self::numeric`]). A caller that draws or
    /// measures nothing for one also asserts in debug builds.
    #[must_use]
    pub fn unknown_styles(&self) -> u32 {
        self.unknown_styles.get()
    }

    /// Numeric styles registered with `max_lines` other than 1: each gets
    /// no numeric table and is shaped; the first is warned about.
    #[must_use]
    pub const fn wrapping_numeric_styles(&self) -> u32 {
        self.wrapping_numeric_styles
    }

    /// What `style`'s ASCII template keys share at `scale`
    /// ([`Self::prewarm_glyphs`]): the face its prewarm resolved, the
    /// weight that face draws, the size a shape at `scale` gives (the same
    /// product [`Self::scaled`] takes), cosmic-text's synthesized italic
    /// rule and the hinting flag of the scale and that size
    /// ([`crate::raster::hinting`]). `None` when prewarm resolved no face
    /// for it, or the size is not a positive finite number (no key has
    /// it: [`crate::GlyphKey::from_bits`]).
    pub(crate) fn template_key(&self, style: &TextStyle, scale: f32) -> Option<TemplateKey> {
        let size = style.font_size * scale;
        if !(size.is_finite() && size > 0.0) {
            return None;
        }
        let spec = FontSpec::of(style);
        let face = self.primaries.iter().find(|(known, ..)| *known == spec)?.1;
        Some(TemplateKey {
            tag: self.tag,
            face: self.table.index_of(face.id)?,
            id: face.id,
            weight: face.weight,
            size_bits: size.to_bits(),
            flags: NumericKey::of(&self.fonts, face, spec.style).flags
                | crate::raster::hinting(scale, size),
        })
    }

    /// Fill `out` with the glyphs of the template characters in
    /// `template`'s face ([`template_glyphs_of`] over its cmap), then the
    /// glyphs the samples of `specs` drew in it that the cmap did not give
    /// (a numeric style's tabular figures), each glyph once. Opens the
    /// face if no shape had; `out` is left empty if it does not open.
    /// Returns the face's colour class.
    pub(crate) fn template_glyphs(
        &mut self,
        template: &TemplateKey,
        specs: &[FontSpec],
        out: &mut Vec<u16>,
    ) -> ColorClass {
        out.clear();
        let at = match self
            .faces
            .binary_search_by_key(&template.face, |(held, _)| *held)
        {
            Ok(at) => at,
            Err(at) => {
                let Some(font) = self.fonts.get_font(template.id, template.weight) else {
                    return ColorClass::None;
                };
                self.insert_face(at, template.face, RasterFont(font));
                at
            }
        };
        let charmap = self.faces[at].1.as_swash().charmap();
        template_glyphs_of(|c| charmap.map(c), out);
        for (_, _, sample) in self
            .primaries
            .iter()
            .filter(|(spec, face, _)| specs.contains(spec) && face.id == template.id)
        {
            for &glyph in sample {
                if !out.contains(&glyph) {
                    out.push(glyph);
                }
            }
        }
        self.face_classes[at]
    }

    /// The faces shapes have used, by face index.
    #[cfg(test)]
    pub(crate) fn held_faces(&self) -> &[(u16, RasterFont)] {
        &self.faces
    }

    /// The face `key` names, if a shape has used it.
    #[cfg(test)]
    pub(crate) fn font_of(&self, key: crate::GlyphKey) -> Option<&RasterFont> {
        self.faces
            .binary_search_by_key(&key.face_index(), |(face, _)| *face)
            .ok()
            .map(|at| &self.faces[at].1)
    }

    /// Name each of `shaped`'s glyphs' faces by its index in the face
    /// table, and its runs by the table's tag, so its keys need no lookup
    /// when it is painted; key each glyph at the weight its face draws
    /// ([`DrawnWeight`]), so a static face asked for two weights keys its
    /// glyphs once (F-712); and open the faces it drew with that the engine
    /// had not seen, for ink boxes. A shape's work, once: one table lookup
    /// and one weight rule per change of face along the glyphs; a glyph
    /// whose face draws the weight it asked for is left as cosmic-text
    /// keyed it. Each face's colour class (read from its tables when it is
    /// first held) marks the shape as one with colour faces
    /// ([`ShapedText::has_color_faces`]) when a displayed run uses the
    /// face.
    ///
    /// Two second passes, each run only for a shape that needs it, so a
    /// shape whose faces all draw the asked weight and none draws colour
    /// bitmaps pays the loop it paid before F-712: the weights
    /// ([`Self::rewrite_weights`]), when a face of the shape draws another
    /// weight, and whole pixels for a colour bitmap face's glyphs
    /// ([`Self::snap_bitmap_glyphs`]). A weight branch in this loop doubled
    /// the instructions a glyph takes in the release build (register
    /// copies around it).
    ///
    /// One shape asks one weight: kui shapes a text with one `Attrs` (the
    /// single `set_text` in `text_buffer::shape_into`, no spans), and
    /// cosmic-text gives every glyph its span's weight, a fallback face's
    /// included. So the weight is read once per shape, and the face last
    /// seen, keyed on its id and that weight, is compared by its id alone.
    fn note_faces(&mut self, buffer: &TextBuffer, shaped: &mut ShapedText) {
        let asked = buffer
            .buffer()
            .layout_runs()
            .find_map(|run| run.glyphs.first())
            .map_or(fontdb::Weight::NORMAL, |glyph| glyph.font_weight);
        // The face last seen and its index; whether a face of the shape
        // draws a weight other than the asked one, whether a displayed run
        // uses a colour face, and whether one draws colour bitmaps.
        let mut last: Option<(fontdb::ID, u16)> = None;
        let (mut rewrites, mut color_faces, mut bitmap_faces) = (false, false, false);
        let displayed = shaped.displayed as usize;
        let mut cosmic_runs = buffer.buffer().layout_runs();
        for (at, run) in shaped.glyph_runs.iter_mut().enumerate() {
            let Some(cosmic_run) = cosmic_runs.next() else {
                debug_assert!(false, "shaped runs match cosmic layout_runs");
                break;
            };
            debug_assert_eq!(run.glyphs.len(), cosmic_run.glyphs.len());
            run.tag = self.tag;
            for (glyph, cosmic) in run.glyphs.iter_mut().zip(cosmic_run.glyphs.iter()) {
                let id = cosmic.font_id;
                debug_assert_eq!(cosmic.font_weight, asked, "one shape asks one weight");
                let index = match last {
                    Some((seen, index)) if seen == id => index,
                    _ => {
                        let (index, class, rewrite) = self.note_face(id, asked);
                        rewrites |= rewrite.is_some();
                        // Only the displayed runs are drawn; they come
                        // first, so a face they use changes `last` in one.
                        color_faces |= at < displayed && class != ColorClass::None;
                        bitmap_faces |= class == ColorClass::Bitmap;
                        last = Some((id, index));
                        index
                    }
                };
                glyph.set_face(self.tag, index);
            }
        }
        #[cfg(debug_assertions)]
        assert!(
            cosmic_runs.next().is_none(),
            "shaped runs match cosmic layout_runs"
        );
        shaped.color_faces = color_faces;
        if rewrites {
            self.rewrite_weights(buffer, shaped, asked);
        }
        if bitmap_faces {
            self.snap_bitmap_glyphs(buffer, shaped);
        }
    }

    /// The second pass of [`Self::note_faces`], for a shape one of whose
    /// faces draws a weight other than the asked one, `asked`: key each
    /// glyph at the weight its face draws, worked out again at each change
    /// of face (the face is open by now, so that is the table lookup and
    /// the weight rule).
    #[cold]
    #[inline(never)]
    fn rewrite_weights(
        &mut self,
        buffer: &TextBuffer,
        shaped: &mut ShapedText,
        asked: fontdb::Weight,
    ) {
        let mut last: Option<(fontdb::ID, Option<fontdb::Weight>)> = None;
        let mut cosmic_runs = buffer.buffer().layout_runs();
        for run in &mut shaped.glyph_runs {
            let Some(cosmic_run) = cosmic_runs.next() else {
                debug_assert!(false, "shaped runs match cosmic layout_runs");
                break;
            };
            debug_assert_eq!(run.glyphs.len(), cosmic_run.glyphs.len());
            for (glyph, cosmic) in run.glyphs.iter_mut().zip(cosmic_run.glyphs.iter()) {
                let id = cosmic.font_id;
                let rewrite = match last {
                    Some((seen, rewrite)) if seen == id => rewrite,
                    _ => {
                        let (_, _, rewrite) = self.note_face(id, asked);
                        last = Some((id, rewrite));
                        rewrite
                    }
                };
                if let Some(weight) = rewrite {
                    glyph.set_weight(weight);
                }
            }
        }
        #[cfg(debug_assertions)]
        assert!(
            cosmic_runs.next().is_none(),
            "shaped runs match cosmic layout_runs"
        );
    }

    /// Face `id`, first seen along a shape's glyphs asked for `weight`: its
    /// index in the face table, or [`NO_FACE`], opened for ink boxes if the
    /// engine had not seen it; its colour class, held from its tables when
    /// it is first opened ([`ColorClass::None`] when the engine does not
    /// hold it); and the weight its glyphs key at ([`DrawnWeight::at`])
    /// when that is not `weight` (`None` when the face draws `weight`, or
    /// the engine does not hold it).
    fn note_face(
        &mut self,
        id: fontdb::ID,
        weight: fontdb::Weight,
    ) -> (u16, ColorClass, Option<fontdb::Weight>) {
        let index = self.table.index_of(id);
        debug_assert!(index.is_some(), "a face the library's table holds");
        let index = index.unwrap_or(NO_FACE);
        let at = if index == NO_FACE {
            None
        } else {
            match self.faces.binary_search_by_key(&index, |(held, _)| *held) {
                Ok(at) => Some(at),
                Err(at) => self.fonts.get_font(id, weight).map(|font| {
                    self.insert_face(at, index, RasterFont(font));
                    at
                }),
            }
        };
        let class = at.map_or(ColorClass::None, |at| self.face_classes[at]);
        let rewrite = at
            .map(|at| DrawnWeight::of(self.faces[at].1.as_swash(), id, self.fonts.db()).at(weight))
            .filter(|drawn| *drawn != weight);
        (index, class, rewrite)
    }

    /// Put each glyph of a colour bitmap face on a whole pixel
    /// ([`crate::buffer_cache::PositionedGlyph::snap_to_pixel`]): a second
    /// pass over a shape that holds one, so a shape without one pays
    /// nothing per glyph.
    #[cold]
    #[inline(never)]
    fn snap_bitmap_glyphs(&self, buffer: &TextBuffer, shaped: &mut ShapedText) {
        let mut last: Option<(u16, bool)> = None;
        let mut cosmic_runs = buffer.buffer().layout_runs();
        for run in &mut shaped.glyph_runs {
            let Some(cosmic_run) = cosmic_runs.next() else {
                debug_assert!(false, "shaped runs match cosmic layout_runs");
                break;
            };
            debug_assert_eq!(run.glyphs.len(), cosmic_run.glyphs.len());
            let (line_y, tag) = (run.line_y, run.tag);
            for (glyph, cosmic) in run.glyphs.iter_mut().zip(cosmic_run.glyphs.iter()) {
                let face = glyph.face();
                let bitmap = match last {
                    Some((seen, bitmap)) if seen == face => bitmap,
                    _ => {
                        let bitmap = self
                            .faces
                            .binary_search_by_key(&face, |(held, _)| *held)
                            .is_ok_and(|at| self.face_classes[at] == ColorClass::Bitmap);
                        last = Some((face, bitmap));
                        bitmap
                    }
                };
                if bitmap {
                    glyph.snap_to_pixel(cosmic, line_y, tag);
                }
            }
        }
        #[cfg(debug_assertions)]
        assert!(
            cosmic_runs.next().is_none(),
            "shaped runs match cosmic layout_runs"
        );
    }

    /// Hold `font`, face `index`, at `at` in [`Self::faces`], with its
    /// colour class beside it; returns the class.
    fn insert_face(&mut self, at: usize, index: u16, font: RasterFont) -> ColorClass {
        let class = ColorClass::of(&font.as_swash());
        self.faces.insert(at, (index, font));
        self.face_classes.insert(at, class);
        class
    }

    /// Report a missing `family` once per engine, naming the face its first
    /// glyph was drawn in.
    fn note_family(&mut self, family: FontFamily, buffer: &TextBuffer) {
        let index = self.family_index(family);
        let state = &mut self.families[index];
        if state.status == FamilyStatus::Installed || state.fallback.is_some() {
            return;
        }
        let Some(glyph) = buffer
            .buffer()
            .layout_runs()
            .find_map(|run| run.glyphs.first())
        else {
            return;
        };
        let face = self.fonts.db().face(glyph.font_id).map_or_else(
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
pub(crate) mod tests {
    use super::*;
    use crate::TextCounters;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled, tuffy};
    use crate::text_key::WidthKey;
    use crate::{GlyphKey, GlyphRun};
    use kui_types::Color;

    fn shapes(engine: &TextEngine) -> u64 {
        engine.shape_invocations()
    }

    /// A fresh shape of `text` in `style` at `scale` and `width` device
    /// pixels, bypassing every cache.
    pub(crate) fn fresh(
        library: &FontLibrary,
        text: &str,
        style: &TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> ShapedText {
        fresh_in(&mut library.font_system(), text, style, scale, width)
    }

    /// [`fresh`] in `fonts`, shaped as the engine shapes it: its glyphs
    /// carry the hinting flag of the scale and the size (F-305), and the
    /// weight their face draws (F-712).
    fn fresh_in(
        fonts: &mut cosmic_text::FontSystem,
        text: &str,
        style: &TextStyle,
        scale: f32,
        width: Option<f32>,
    ) -> ShapedText {
        let scaled = at_scale(style, scale);
        let hinting = crate::raster::hinting(scale, scaled.font_size);
        let buffer = TextBuffer::with_flags(fonts, text, &scaled, width, hinting);
        let face = primary_font(fonts, &scaled).and_then(|font| LineFace::of(&font));
        let mut shaped = ShapedText::on_face(&buffer, face);
        for (run, cosmic_run) in shaped
            .glyph_runs
            .iter_mut()
            .zip(buffer.buffer().layout_runs())
        {
            for (glyph, cosmic) in run.glyphs.iter_mut().zip(cosmic_run.glyphs.iter()) {
                let (id, weight) = (cosmic.font_id, cosmic.font_weight);
                let font = fonts.get_font(id, weight).expect("a face of the library");
                glyph.set_weight(DrawnWeight::of(font.as_swash(), id, fonts.db()).at(weight));
            }
        }
        shaped
    }

    /// Tag- and face-index-normalized glyph placement + compact layout fields
    /// so shapes served by an engine (`tag != 0`, `face != NO_FACE`) compare
    /// directly against [`fresh_in`] shapes (`tag == 0`, `face == NO_FACE`).
    #[derive(Debug, PartialEq, Eq)]
    struct PlacedGlyph {
        key: GlyphKey,
        pos: [i32; 2],
        x_bits: u32,
        w_bits: u32,
        start: usize,
        end: usize,
        rtl: bool,
    }

    fn placed_glyphs(shaped: &ShapedText) -> Vec<PlacedGlyph> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| {
                run.glyphs
                    .iter()
                    .zip(run.located())
                    .map(|(glyph, (key, pos))| PlacedGlyph {
                        key: key.placed(0, NO_FACE),
                        pos,
                        x_bits: glyph.x().to_bits(),
                        w_bits: glyph.w().to_bits(),
                        start: glyph.start(),
                        end: glyph.end(),
                        rtl: glyph.is_rtl(),
                    })
            })
            .collect()
    }

    fn assert_same_layout(served: &ShapedText, fresh: &ShapedText, what: &str) {
        assert_eq!(served.size, fresh.size, "{what}: size");
        assert_eq!(served.first_baseline, fresh.first_baseline, "{what}");
        assert_eq!(served.last_baseline, fresh.last_baseline, "{what}");
        assert_eq!(
            placed_glyphs(served),
            placed_glyphs(fresh),
            "{what}: glyphs"
        );
    }

    /// The cache counts the shapes it drops to make room, and a dropped
    /// shape is made again. A shape put under a key the cache holds already
    /// replaces it and is not counted
    /// (`shape_cache::tests::a_hit_compares_content`).
    #[test]
    fn evicted_shapes_are_counted_and_shaped_again() {
        let mut engine = TextEngine::new(&tuffy());
        engine.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = engine.style(&TextStyle::default());
        for text in ["one", "two", "three"] {
            engine.shape(text, style, None, 1.0).expect("a known style");
        }
        assert_eq!(engine.evictions(), 1, "\"one\" made room");
        let made = shapes(&engine);
        engine
            .shape("three", style, None, 1.0)
            .expect("a known style");
        assert_eq!((shapes(&engine), engine.evictions()), (made, 1), "a hit");
        engine
            .shape("one", style, None, 1.0)
            .expect("a known style");
        assert_eq!(
            (shapes(&engine), engine.evictions()),
            (made + 1, 2),
            "shaped again, and \"two\" out"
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

    /// A label-sized shape's buffer is kept for the next shape; a large
    /// text's is dropped, so its memory does not stay with the engine.
    #[test]
    fn a_large_text_does_not_stay_in_the_scratch_buffer() {
        let mut engine = TextEngine::new(&tuffy());
        let style = TextStyle::default();
        let kept = |engine: &TextEngine| engine.scratch.lines.capacity() > 0;
        engine.shape_style("a label", &style, None, 1.0);
        assert!(kept(&engine), "anchor: a label's buffer is kept");
        let lines = "line\n".repeat(100);
        engine.shape_style(&lines, &style, None, 1.0);
        assert!(!kept(&engine), "a 100-line text's buffer is dropped");
        engine.shape_style("a second label", &style, None, 1.0);
        assert!(kept(&engine), "anchor: kept again");
        let long = "x".repeat(SCRATCH_MAX_TEXT + 1);
        engine.shape_style(&long, &style, None, 1.0);
        assert!(!kept(&engine), "a long line's buffer is dropped");
        let at_bound = "y".repeat(SCRATCH_MAX_TEXT);
        engine.shape_style(&at_bound, &style, None, 1.0);
        assert!(kept(&engine), "a line at the bound is kept");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_second_thread_trips_the_owner_check() {
        let library = tuffy();
        let mut other = TextEngine::new(&library);
        let past = other.style(&TextStyle::default());
        // Built here and first used on another thread: that thread owns it.
        let mut engine = TextEngine::new(&library);
        let mut engine = std::thread::spawn(move || {
            let _ = engine.shape_style("first", &TextStyle::default(), None, 1.0);
            engine
        })
        .join()
        .expect("the first user may be any thread");
        let trips = |engine: &mut TextEngine, use_it: &dyn Fn(&mut TextEngine)| {
            let second = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| use_it(engine)));
            let payload = second.expect_err("a second thread asserts");
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or_default()
                .to_owned();
            assert!(message.contains("second thread"), "{message}");
        };
        trips(&mut engine, &|engine| {
            let _ = engine.shape_style("second", &TextStyle::default(), None, 1.0);
        });
        // An id past this engine's table asserts too, before it is looked up.
        trips(&mut engine, &|engine| {
            let _ = engine.shape("second", past, None, 1.0);
        });
        assert_eq!(engine.unknown_styles(), 0, "the check comes first");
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
                let _ = engine.shape(&text, style, Some(200), 1.0);
            }
            assert_eq!(
                shapes(&engine),
                500,
                "round {round}: the second is all hits"
            );
        }
        let work = TextCounters::this_thread().since(before);
        assert_eq!(work.shape_invocations, 500, "the thread counter is live");
    }

    #[test]
    fn a_served_shape_equals_a_fresh_shape_at_the_requested_width() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let text = "TEMP 187.42 and a tail that wraps";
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
                    let px = (width * scale) as u32;
                    let served = Arc::clone(engine.shape_style(text, &style, Some(px), scale));
                    let reference = fresh(&library, text, &style, scale, Some(px as f32));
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
        let first = Arc::clone(engine.shape_style("label 7", &style, Some(400), 1.0));
        for step in 0..100 {
            let served = engine.shape_style("label 7", &style, Some(401 + step), 1.0);
            assert!(Arc::ptr_eq(served, &first));
        }
        assert_eq!(shapes(&engine), 1);
        assert_eq!(engine.cache.len(), 1);
        // A hit compares the text, not only its hash.
        let other = engine.shape_style("label 8", &style, Some(400), 1.0);
        assert!(!Arc::ptr_eq(other, &first));
        assert_eq!(shapes(&engine), 2);
    }

    /// A hit marks its shape used this frame, so the frame clock passes it
    /// by: the next one out is one no lookup has used this frame, not the
    /// oldest made.
    #[test]
    fn a_hit_keeps_its_shape_in_the_cache() {
        let mut engine = TextEngine::new(&tuffy());
        engine.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let style = engine.style(&TextStyle::default());
        let mut made = Vec::new();
        for text in ["one", "two", "one", "three", "one", "two"] {
            engine.shape(text, style, None, 1.0).expect("a known style");
            made.push(shapes(&engine));
        }
        let first = made[0];
        assert_eq!(
            made,
            [first, first + 1, first + 1, first + 2, first + 2, first + 3],
            "\"one\" stays through \"three\", and \"two\" left for it"
        );
        assert_eq!(engine.evictions(), 2);
    }

    /// Every line of these fits the width and none wraps, so only the
    /// ellipsis search's own test, a positive width and at most `max_lines`
    /// lines, tells the unbounded shape from the shape at the width: the
    /// search cuts three source lines to two, and an empty line to nothing
    /// at zero width. The unbounded shape of the three lines is cut too (it
    /// keeps its two-line budget with no width), and a cut shape is never
    /// shared: the width's own search decides.
    #[test]
    fn a_multi_line_ellipsis_label_the_search_would_cut_is_not_shared() {
        let library = tuffy();
        let style = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        for (text, width, cut) in [("one\ntwo\nthree", 400, true), ("\n", 0, false)] {
            let mut engine = TextEngine::new(&library);
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            assert!(
                !unbounded.fit.wrapped
                    && unbounded.fit.truncated == cut
                    && unbounded.fit.untracked_width <= width as f32,
                "anchor: {text:?} fits {width} unwrapped: {:?}",
                unbounded.fit
            );
            let reference = fresh(&library, text, &style, 1.0, Some(width as f32));
            assert!(
                reference.fit.truncated,
                "anchor: the search cuts {text:?} at {width}"
            );
            let made = shapes(&engine);
            let served = Arc::clone(engine.shape_style(text, &style, Some(width), 1.0));
            assert_same_layout(&served, &reference, &format!("{text:?} at {width}"));
            assert_eq!(shapes(&engine), made + 1, "{text:?} at {width}");
        }
    }

    /// Right-to-left lines are anchored at the width, so a right-to-left
    /// shape is never shared with another width, even one it fits.
    #[test]
    fn right_to_left_text_is_never_shared_across_widths() {
        const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let wide = Arc::clone(engine.shape_style(HEBREW, &style, Some(400), 1.0));
        assert!(wide.fit.rtl, "anchor: the text is right-to-left");
        assert!(
            wide.fit.untracked_width <= 300.0,
            "anchor: it fits 300 too: {:?}",
            wide.fit
        );
        let served = Arc::clone(engine.shape_style(HEBREW, &style, Some(300), 1.0));
        assert_eq!(shapes(&engine), 2, "shaped again at 300");
        let reference = fresh(&library, HEBREW, &style, 1.0, Some(300.0));
        assert_same_layout(&served, &reference, "rtl at 300");
        // The glyphs are placed from the width: the shape at 400 is not
        // the shape at 300.
        assert!(!placed_glyphs(&served).is_empty(), "anchor: it has glyphs");
        assert_ne!(placed_glyphs(&wide), placed_glyphs(&served));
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
        assert_eq!(
            engine.text_style(red).map(|style| style.color),
            Some(Color::RED)
        );
        assert_eq!((id.index(), red.index()), (0, 1), "dense");
        let by_id = Arc::clone(
            engine
                .shape("TEMP", id, None, 1.0)
                .expect("a registered id"),
        );
        assert!(Arc::ptr_eq(
            engine.shape_style("TEMP", &base, None, 1.0),
            &by_id
        ));
        assert!(
            Arc::ptr_eq(
                engine.shape("TEMP", red, None, 1.0).expect("registered"),
                &by_id
            ),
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
            let (table, _) = library.face_table();
            let ids = |engine: &mut TextEngine| -> Vec<fontdb::ID> {
                [
                    TextStyle::default(),
                    TextStyle::default().font_family("IBM Plex Sans"),
                ]
                .iter()
                .flat_map(|style| {
                    let shaped = engine.shape_style("TEMP 123.45", style, None, 1.0);
                    shaped
                        .glyph_runs()
                        .iter()
                        .flat_map(GlyphRun::located)
                        .map(|(key, _)| table.id_of(key.face_index()).expect("a face in the table"))
                        .collect::<Vec<_>>()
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
        assert_eq!(engine.family_status(id), Some(FamilyStatus::Missing));
        let installed = engine.style(&TextStyle::default().font_family("Tuffy"));
        assert_eq!(
            engine.family_status(installed),
            Some(FamilyStatus::Installed)
        );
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
            let text = format!("TEMP {index}.45");
            let served = Arc::clone(engine.shape(&text, id, None, 1.0).expect("registered"));
            let reference = fresh(&library, &text, &TextStyle::default(), 1.0, None);
            assert_same_layout(&served, &reference, "the shape is the fallback's");
        }
        let _ = engine.shape("TEMP 1", installed, None, 1.0);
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
        let mut bytes = Vec::new();
        for (text, style) in [
            ("e\u{301}b caret", TextStyle::default()),
            ("ab\u{2029}cd", TextStyle::default().max_lines(1)),
            ("ab\u{2029}cd", TextStyle::default()),
            ("", TextStyle::default()),
        ] {
            let shaped = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            let before = (shapes(&engine), TextCounters::this_thread());
            shaped.caret_stops(text, &mut stops, &mut bytes);
            assert_eq!(shapes(&engine), before.0, "{text:?}");
            assert_eq!(
                TextCounters::this_thread().since(before.1),
                TextCounters::default()
            );
            assert_eq!(bytes.len(), stops.len(), "{text:?}");
            assert_eq!(bytes.first().copied(), Some(0));
            assert_eq!(bytes.last().copied(), Some(text.len() as u32));
            let buffer = TextBuffer::new(&mut fonts, text, &style, None).caret_offsets(text);
            assert_eq!(stops, buffer, "{text:?}: the buffer's own stops");
        }
        // Tracked text: a stop sits at the end of the glyph before it, so
        // stop `i` moves by the `i - 1` gaps before that glyph.
        let text = "caret 12";
        let plain = Arc::clone(engine.shape_style(text, &TextStyle::default(), None, 1.0));
        let mut untracked = Vec::new();
        plain.caret_stops(text, &mut untracked, &mut bytes);
        let tracked = TextStyle::default().letter_spacing(0.75);
        let tracked = Arc::clone(engine.shape_style(text, &tracked, None, 1.0));
        tracked.caret_stops(text, &mut stops, &mut bytes);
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
        other.caret_stops("a\u{e9}b", &mut stops, &mut bytes);
        assert_eq!(stops.len(), 4);
        assert_eq!(bytes, vec![0, 1, 3, 4]);
        assert_eq!(stops[1], stops[0], "byte 1 takes the first cluster's edge");
        assert!(stops[2] > stops[1]);
    }

    /// A shape names each glyph's face by its table index under the
    /// library's tag, whatever order the engine met the faces in (Plex,
    /// the table's second face, first), and the engine opens each face
    /// once, for ink boxes.
    #[test]
    fn a_shape_names_its_faces_by_table_index() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let (table, tag) = library.face_table();
        let mut engine = TextEngine::new(&library);
        assert!(engine.faces.is_empty());
        let plex = TextStyle::default().font_family("IBM Plex Sans");
        let _ = engine.shape_style("TEMP", &plex, None, 1.0);
        let _ = engine.shape_style("LOAD", &plex, None, 1.0);
        assert_eq!(engine.faces.len(), 1, "one face");
        let mut shapes = vec![Arc::clone(engine.shape_style("LOAD", &plex, None, 1.0))];
        shapes.push(Arc::clone(engine.shape_style(
            "TEMP",
            &TextStyle::default(),
            None,
            1.0,
        )));
        assert_eq!(engine.faces.len(), 2, "a second face");
        assert_eq!(
            shapes[0].glyph_runs()[0].glyphs[0].face(),
            1,
            "anchor: Plex is the table's second face"
        );
        let expected_families = ["IBM Plex Sans", "Tuffy"];
        let mut seen = Vec::new();
        for (shaped, expected_family) in shapes.into_iter().zip(expected_families) {
            for run in shaped.displayed_runs() {
                assert_eq!(run.tag, tag);
                for (key, _) in run.located() {
                    let id = table
                        .id_of(key.face_index())
                        .expect("face index resolves in table");
                    let face = library.db.face(id).expect("face in db");
                    assert!(
                        face.families
                            .iter()
                            .any(|(name, _)| name == expected_family),
                        "expected {expected_family}, got {:?}",
                        face.families
                    );
                    assert_eq!(key.library_tag(), library.library_tag());
                    if !seen.contains(&key.face_index()) {
                        seen.push(key.face_index());
                    }
                }
            }
        }
        assert_eq!(seen.len(), 2, "two faces, two indices");
    }

    /// Plex Sans alone: its digits share one advance, so digit words sum
    /// to whole pixels often, where cosmic-text's word sums and the glyph
    /// chain fall either side of one.
    fn plex() -> FontLibrary {
        bundled()
            .font_data(PLEX)
            .default_family("IBM Plex Sans")
            .build()
    }

    /// Strings of digit words, the kind whose two sums disagree.
    fn digit_words() -> Vec<String> {
        let mut texts = Vec::new();
        for seed in 0_u32..240 {
            let mut text = String::new();
            let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(17);
            for word in 0..(2 + seed % 3) {
                if word > 0 {
                    text.push(' ');
                }
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                for _ in 0..=((state >> 16) % 4) {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    text.push(char::from(b'0' + ((state >> 16) % 10) as u8));
                }
            }
            texts.push(text);
        }
        texts
    }

    /// Shapes whose cosmic-text line width lands past the next whole pixel
    /// of their glyph edge, found by a search over 267,720 shapes (sizes
    /// 8 to 32 px by quarters, ten scales): a width taken from the edge
    /// alone wraps each of them.
    const PAST_THE_EDGE: [(&str, f32, f32); 4] = [
        ("12.5% 100% 12.5% 100%", 8.75, 1.25),
        ("12.5% 187.42 12.5% 187.42", 20.0, 1.0),
        ("12.5% 187.42 12.5% 187.42", 14.0, 2.0),
        ("12.5% 3.14159 12.5% 3.14159", 20.0, 1.0),
    ];

    /// `style` as the engine shapes it at `scale`.
    fn at_scale(style: &TextStyle, scale: f32) -> TextStyle {
        let mut scaled = *style;
        scaled.font_size *= scale;
        scaled.shape.letter_spacing *= scale;
        scaled
    }

    /// A shape's keys carry the hinting flag of its scale and size
    /// (F-305): hinted below 1.5x up to 24 device px, unhinted from 1.5x
    /// or past 24 px; 20 px at 1.25x is 25 device px, so unhinted. One size
    /// in device pixels at two scales is two shapes: 10 px at 2x is
    /// unhinted where 20 px at 1x, shaped first, is hinted.
    #[test]
    fn a_shape_s_keys_carry_the_hinting_of_its_scale_and_size() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        let text = "Ag 187.42";
        for (size, scale, unhinted) in [
            (13.0, 1.0, false),
            (13.0, 2.0, true),
            (32.0, 1.0, true),
            (20.0, 1.0, false),
            (10.0, 2.0, true),
            (20.0, 1.25, true),
            (19.0, 1.25, false),
        ] {
            // cosmic-text's basic shaper copies the attrs' flags as its
            // advanced one does.
            let style = TextStyle::default().font_size(size);
            for style in [style, style.shaping(TextShaping::Basic)] {
                let case = format!("{size} px at {scale}x, {:?}", style.shape.shaping);
                let shaped = engine.shape_style(text, &style, None, scale);
                let mut keys = 0;
                for run in shaped.displayed_runs() {
                    for (key, _) in run.located() {
                        assert_eq!(
                            key.flags()
                                .contains(cosmic_text::CacheKeyFlags::DISABLE_HINTING),
                            unhinted,
                            "{case}: {key:?}"
                        );
                        keys += 1;
                    }
                }
                assert_eq!(keys, text.len(), "{case}: a glyph a byte");
            }
        }
    }

    #[test]
    fn a_wrapping_shape_keeps_its_lines_at_its_own_width() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        // Shapes made outside every cache, at a width, for the served
        // shapes to be compared with.
        let mut fonts = library.font_system();
        let mut fresh_at = |text: &str, style: &TextStyle, scale: f32, width: f32| {
            fresh_in(&mut fonts, text, style, scale, Some(width))
        };
        for (text, size, scale) in PAST_THE_EDGE {
            let case = format!("{text:?} at {size} px x{scale}");
            let style = TextStyle::default().font_size(size);
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, scale));
            let edge = unbounded.glyph_runs[0]
                .glyphs
                .iter()
                .map(|glyph| glyph.x() + glyph.w())
                .fold(0.0_f32, f32::max);
            assert!(
                fresh_at(text, &style, scale, edge.ceil()).glyph_runs.len() > 1,
                "{case}: no longer wraps at its glyph edge's pixel ({edge}); search for a \
                 new case"
            );
            let own = unbounded.size.width as u32;
            let at_own = Arc::clone(engine.shape_style(text, &style, Some(own), scale));
            assert_eq!(at_own.glyph_runs.len(), 1, "{case}, {own} px wide");
            assert_same_layout(
                &at_own,
                &fresh_at(text, &style, scale, own as f32),
                &format!("{case}, {own} px wide: as cosmic-text lays it out there"),
            );
            // Single-line text keeps the glyph edge: the width a numeric
            // table places (`NumericFace::place`).
            let single = engine.shape_style(text, &style.max_lines(1), None, scale);
            assert_eq!(single.size.width, edge.ceil(), "{case}: single-line");
        }
        let mut checked = 0;
        for text in digit_words() {
            for size in [9.0, 11.0, 12.5, 13.0, 17.0, 24.0] {
                for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                    for style in [
                        TextStyle::default().font_size(size),
                        TextStyle::default().font_size(size).letter_spacing(0.5),
                        TextStyle::default().font_size(size).numeric(),
                    ] {
                        let unbounded = Arc::clone(engine.shape_style(&text, &style, None, scale));
                        assert!(
                            unbounded.fit.untracked_width <= unbounded.size.width,
                            "{text:?} at {size} px x{scale}: one line, no negative tracking"
                        );
                        let own = unbounded.size.width as u32;
                        let at_own =
                            Arc::clone(engine.shape_style(&text, &style, Some(own), scale));
                        assert_same_layout(
                            &at_own,
                            &fresh_at(&text, &style, scale, own as f32),
                            &format!(
                                "{text:?} at {size} px x{scale}, {own} px wide: a parent that \
                                 commits it at its own width gets its lines"
                            ),
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 240 * 6 * 5 * 3);
    }

    #[test]
    fn a_label_as_wide_as_its_limit_is_not_cut_at_a_fractional_scale() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        // At these scales some whole widths `w` give `(w / s) * s < w` in
        // f32: the widths a round trip through logical pixels would lose a
        // pixel of. The search must meet some of them.
        let mut lossy = 0;
        for size in [11.0, 13.0, 17.0] {
            let label = TextStyle::default().font_size(size).single_line();
            for text in &digit_words() {
                for scale in [1.1_f32, 1.2, 1.4, 1.75] {
                    let before = shapes(&engine);
                    let unbounded = Arc::clone(engine.shape_style(text, &label, None, scale));
                    let own = unbounded.size.width as u32;
                    if (own as f32 / scale) * scale < own as f32 {
                        lossy += 1;
                    }
                    let at_own = engine.shape_style(text, &label, Some(own), scale);
                    assert!(
                        Arc::ptr_eq(at_own, &unbounded),
                        "{text:?} at {size} px x{scale}: the label fits its own {own} px"
                    );
                    assert!(
                        shapes(&engine) <= before + 1,
                        "{text:?} at {size} px x{scale}: one shape"
                    );
                }
            }
        }
        assert!(
            lossy > 0,
            "no width the search met is one a round trip loses"
        );
    }

    #[test]
    fn a_label_wider_than_its_limit_is_cut_once() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let label = TextStyle::default().single_line();
        let text = "TEMP 187.42 and a tail";
        let natural = engine.shape_style(text, &label, None, 1.5).size.width as u32;
        let limit = natural / 2;
        let before = shapes(&engine);
        let cut = Arc::clone(engine.shape_style(text, &label, Some(limit), 1.5));
        assert!(cut.fit.truncated, "the ellipsis search cut it");
        assert!(
            cut.size.width <= limit as f32,
            "{} > {limit}",
            cut.size.width
        );
        assert!(Arc::ptr_eq(
            engine.shape_style(text, &label, Some(limit), 1.5),
            &cut
        ));
        assert_eq!(
            shapes(&engine),
            before + 1,
            "a measure and a paint, one shape"
        );
    }

    #[test]
    fn a_wrapped_shape_is_one_key_and_no_alias() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let style = TextStyle::default();
        let text = "one two three four five six seven";
        let (limit, wrapped) = (60..200)
            .find_map(|limit| {
                let shaped = Arc::clone(engine.shape_style(text, &style, Some(limit), 1.0));
                (shaped.fit.wrapped && (shaped.size.width as u32) < limit)
                    .then_some((limit, shaped))
            })
            .expect("anchor: a width it wraps narrower than");
        let entries = engine.cache.len();
        let _ = engine.shape_style(text, &style, Some(limit), 1.0);
        assert_eq!(engine.cache.len(), entries, "a hit");
        let laid_out = wrapped.size.width as u32;
        assert_eq!(
            engine
                .cache
                .slot_of(TextKey::scaled_px(text, &style, Some(laid_out), 1.0)),
            None,
            "no laid-out alias"
        );
        let before = shapes(&engine);
        let _ = engine.shape_style(text, &style, Some(laid_out), 1.0);
        assert_eq!(
            shapes(&engine),
            before + 1,
            "the laid-out width is its own key"
        );
    }

    #[test]
    fn unbounded_ellipsis_text_keeps_its_line_budget() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let two = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        for (text, kept) in [
            ("one\ntwo\nthree", "one\ntwo..."),
            ("one\r\ntwo\r\nthree", "one\r\ntwo..."),
            ("one\rtwo\rthree", "one\rtwo..."),
            ("one\n\rtwo\n\rthree", "one\n\rtwo..."),
            ("one\u{2029}two\u{2029}three", "one\ntwo..."),
            ("one\ntwo\n", "one\ntwo..."),
            ("\n\n", "\n..."),
        ] {
            let shaped = Arc::clone(engine.shape_style(text, &two, None, 1.0));
            assert!(shaped.fit.truncated, "{text:?}");
            let what = format!("{text:?} keeps {kept:?}");
            assert_same_layout(&shaped, &fresh(&library, kept, &two, 1.0, None), &what);
            // A cut shape is never shared across widths: a width shapes it
            // again, to the same lines.
            let wide = engine.shape_style(text, &two, Some(400), 1.0);
            assert!(!Arc::ptr_eq(wide, &shaped), "{what}: not shared");
            assert!(wide.fit.truncated, "{what} at 400 px");
            assert_same_layout(wide, &shaped, &format!("{what} at 400 px"));
        }
        for text in ["one\ntwo", "one", ""] {
            let shaped = engine.shape_style(text, &two, None, 1.0);
            assert!(!shaped.fit.truncated, "{text:?} is within its budget");
        }
        // Wrapping text with no ellipsis is not cut.
        let plain = TextStyle::default()
            .max_lines(2)
            .overflow(TextOverflow::Visible);
        assert!(
            !engine
                .shape_style("one\ntwo\nthree", &plain, None, 1.0)
                .fit
                .truncated
        );
    }

    #[test]
    fn a_style_past_the_table_answers_none_and_is_counted() {
        let library = tuffy();
        let mut wide = TextEngine::new(&library);
        let _ = wide.style(&TextStyle::default());
        let past = wide.style(&TextStyle::default().bold());
        let mut engine = TextEngine::new(&library);
        let _ = engine.style(&TextStyle::default());
        assert!(engine.shape("TEMP", past, Some(40), 1.0).is_none());
        assert!(engine.text_style(past).is_none());
        assert!(engine.family_status(past).is_none());
        assert!(engine.numeric(past).is_none());
        assert!(engine.line_box(past, 1.0).is_none());
        assert_eq!(engine.unknown_styles(), 5);
        assert_eq!(shapes(&engine), 0, "nothing is shaped for it");
    }

    #[test]
    fn a_line_box_is_a_one_line_shape_of_the_style() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        for style in [
            TextStyle::default(),
            TextStyle::default().font_size(24.0).line_height(1.0),
            TextStyle::default().font_size(11.0).single_line(),
        ] {
            let id = engine.style(&style);
            for scale in [1.0, 1.5, 1.75, 2.0] {
                let line = engine.line_box(id, scale).expect("registered");
                let shaped = engine.shape_style("TEMP 187.42", &style, None, scale);
                assert_eq!(line.height, shaped.size.height, "{style:?} x{scale}");
                assert_eq!(
                    Some(line.baseline),
                    shaped.first_baseline,
                    "{style:?} x{scale}: the row a non-empty label draws on"
                );
                let before = shapes(&engine);
                assert_eq!(engine.line_box(id, scale), Some(line));
                assert_eq!(shapes(&engine), before, "kept: no shape the second time");
            }
        }
        // Kept for the last scale asked: going back to another shapes once.
        let id = engine.style(&TextStyle::default());
        let before = shapes(&engine);
        let again = engine.line_box(id, 1.0);
        assert_eq!(shapes(&engine), before + 1, "replaced by the last scale");
        assert_eq!(engine.line_box(id, 1.0), again);
        assert_eq!(shapes(&engine), before + 1, "kept again");
    }

    /// Text drawn in Plex Sans and in other faces of this Mac's: each text,
    /// and whether Plex has every character of it.
    const IN_OTHER_FACES: [(&str, bool); 8] = [
        ("Ag 09", true),
        ("\u{64a}\u{646}\u{627}\u{64a}\u{631}", false),
        ("\u{661}\u{662}\u{663}", false),
        ("\u{64a}\u{646}\u{627}\u{64a}\u{631} 2026", false),
        ("Lunch \u{1f600}", false),
        ("\u{6708}", false),
        ("\u{e21}\u{e01}\u{e23}\u{e32}\u{e04}\u{e21}", false),
        ("\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}", false),
    ];

    /// Plex Sans, the default family, over this Mac's fonts.
    fn plex_over_host() -> FontLibrary {
        FontLibrary::builder()
            .font_data(PLEX)
            .default_family("IBM Plex Sans")
            .build()
    }

    /// An engine over Plex Sans and this Mac's fonts, and Plex's place in
    /// its face table.
    fn over_this_macs_fonts(library: &FontLibrary) -> (TextEngine, u16) {
        let mut engine = TextEngine::new(library);
        let latin = engine.shape_style("Ag", &TextStyle::default(), None, 1.0);
        let plex = latin.glyph_runs[0].glyphs()[0].face();
        (engine, plex)
    }

    /// A line stands on its style's baseline whatever faces draw it: a
    /// Latin word, an Arabic or Hindi name, an emoji and a figure in one
    /// style lie on one pixel row, the row of an empty label and of the
    /// numeric table. Every text but the first is checked to be drawn in
    /// another face, with no missing glyph, so a machine without the faces
    /// fails here. A style twice the size stands elsewhere.
    #[test]
    fn a_line_stands_on_its_styles_baseline_whatever_faces_draw_it() {
        let library = plex_over_host();
        let (mut engine, plex) = over_this_macs_fonts(&library);
        let mut moved = Vec::new();
        for size in [13.0, 16.0, 48.0] {
            let style = TextStyle::default().font_size(size);
            let id = engine.style(&style);
            for scale in [1.0, 1.5, 2.0] {
                let line = engine.line_box(id, scale).expect("registered");
                for (text, latin) in IN_OTHER_FACES {
                    let what = format!("{text:?} at {size} pt, {scale}x");
                    let shaped = engine.shape_style(text, &style, None, scale);
                    let glyphs = shaped.glyph_runs[0].glyphs();
                    assert!(
                        glyphs.iter().all(|glyph| glyph.place().0.glyph_id() != 0),
                        "{what}: a missing glyph"
                    );
                    let others = glyphs.iter().any(|glyph| glyph.face() != plex);
                    assert_eq!(others, !latin, "{what}: drawn in another face");
                    assert_eq!(shaped.size.height, line.height, "{what}: its height");
                    if shaped.first_baseline != Some(line.baseline) {
                        moved.push(format!(
                            "{what}: {:?}, not {}",
                            shaped.first_baseline, line.baseline
                        ));
                    }
                }
                let twice = style.font_size(2.0 * size);
                let shaped = engine.shape_style("Ag 09", &twice, None, scale);
                assert_ne!(shaped.first_baseline, Some(line.baseline), "the control");
            }
        }
        assert!(moved.is_empty(), "off the style's baseline: {moved:#?}");
    }

    /// Every line of a text stands one line height under the one before,
    /// whatever faces each is drawn in, and the last baseline is the last
    /// shown line's.
    #[test]
    fn lines_in_other_faces_stand_a_line_height_apart() {
        let library = plex_over_host();
        let (mut engine, _) = over_this_macs_fonts(&library);
        let text = IN_OTHER_FACES.map(|(text, _)| text).join("\n");
        let style = TextStyle::default().font_size(13.0);
        let id = engine.style(&style);
        for scale in [1.0, 1.5, 2.0] {
            let first = engine.line_box(id, scale).expect("registered").baseline;
            let height = 13.0 * scale * style.shape.line_height;
            let shaped = engine.shape_style(&text, &style, None, scale);
            assert_eq!(shaped.glyph_runs.len(), IN_OTHER_FACES.len());
            for (at, run) in shaped.glyph_runs.iter().enumerate() {
                let want = (at as f32).mul_add(height, first);
                let off = (run.line_y() - want).abs();
                assert!(off < 0.01, "line {at} at {scale}x: {off} px off");
            }
            let last = shaped.glyph_runs.last().map(GlyphRun::line_y);
            assert_eq!(shaped.last_baseline(), last);
            let capped = engine.shape_style(&text, &style.max_lines(3), None, scale);
            assert_eq!(
                capped.last_baseline(),
                Some(capped.glyph_runs[2].line_y()),
                "the last shown line's"
            );
        }
    }

    #[test]
    fn a_numeric_style_that_can_wrap_gets_no_table() {
        let library = plex();
        let mut engine = TextEngine::new(&library);
        let single = TextStyle::default().font_size(13.0).numeric().max_lines(1);
        engine.prewarm(&[crate::FontSpec::of(&single)]);
        let wraps = engine.style(&single.max_lines(0));
        let id = engine.style(&single);
        assert_eq!(engine.wrapping_numeric_styles(), 1);
        // The load-proof wait (F-419, F-510): no wall-clock bound.
        crate::numeric::table::wait_for_worker(
            &library,
            || {
                engine.drain_numeric();
                engine.numeric(id).map(|_| ())
            },
            "no numeric table landed",
        );
        assert!(
            engine.numeric(wraps).is_none(),
            "a style that can wrap is shaped"
        );
        let _ = engine.style(&single.max_lines(3));
        let _ = engine.style(&single.max_lines(0));
        assert_eq!(
            engine.wrapping_numeric_styles(),
            2,
            "an equal style is not counted again"
        );
    }

    #[test]
    fn widths_past_the_exact_range_are_unbounded() {
        let style = TextStyle::default();
        let label = TextStyle::default().single_line();
        let key = |style: &TextStyle, px| TextKey::scaled_px("x", style, px, 1.0).width();
        assert_eq!(key(&style, Some(80)), WidthKey::Px(80));
        assert_eq!(
            key(&label, Some(80)),
            WidthKey::Px(80),
            "ellipsis keys on its width"
        );
        let visible = TextStyle::default()
            .max_lines(1)
            .overflow(TextOverflow::Visible);
        assert_eq!(
            key(&visible, Some(80)),
            WidthKey::Unbounded,
            "single-line visible text"
        );
        let max = crate::text_key::MAX_EXACT_PX;
        assert_eq!(key(&style, Some(max)), WidthKey::Px(max));
        assert_eq!(key(&style, Some(max + 1)), WidthKey::Unbounded);
        assert_eq!(key(&style, None), WidthKey::Unbounded);
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let text = "TEMP 187.42";
        for style in [style, label] {
            let unbounded = Arc::clone(engine.shape_style(text, &style, None, 1.0));
            let before = shapes(&engine);
            let past = engine.shape_style(text, &style, Some(max + 1), 1.0);
            assert!(Arc::ptr_eq(past, &unbounded), "{style:?}: no width");
            assert_eq!(shapes(&engine), before, "{style:?}: no shape");
            let zero = engine.shape_style(text, &style, Some(0), 1.0);
            assert!(
                !Arc::ptr_eq(zero, &unbounded),
                "{style:?}: nothing fits 0 px"
            );
            assert_same_layout(zero, &fresh(&library, text, &style, 1.0, Some(0.0)), "0 px");
        }
    }

    /// F-321's scene: a terminal's four faces (here Tuffy, Tuffy with
    /// numeric shaping, Plex and Plex italic), each drawing letters and
    /// figures, need eight shape plans.
    fn four_faces() -> (FontLibrary, [FontSpec; 4]) {
        use crate::style::{FontStyle, FontWeight};
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .default_family("Tuffy")
            .build();
        let plex = Some(FontFamily::intern("IBM Plex Sans"));
        let tuffy = FontSpec::new(None, FontWeight::Normal);
        let specs = [
            tuffy,
            FontSpec {
                shaping: TextShaping::Numeric,
                ..tuffy
            },
            FontSpec::new(plex, FontWeight::Normal),
            FontSpec {
                style: FontStyle::Italic,
                ..FontSpec::new(plex, FontWeight::Normal)
            },
        ];
        (library, specs)
    }

    /// One frame of a scene: a new line in each style, so each shape misses
    /// the shape cache. Returns the plans the frame built.
    fn scene_frame(engine: &mut TextEngine, specs: &[FontSpec], frame: usize) -> u64 {
        let before = engine.shape_plans_built();
        for (index, spec) in specs.iter().enumerate() {
            let line = format!("TEMP {}.{index:02} +1.{}%", 180 + frame, frame % 10);
            let _ = engine.shape_style(&line, &spec.text_style(), None, 2.0);
        }
        engine.shape_plans_built() - before
    }

    /// After its prewarm, an engine builds no shape plan inside a frame of
    /// four faces. A font system keeping cosmic-text's 6 plans rebuilds
    /// them every frame: the eight plans cycle through six slots first in,
    /// first out, so each is gone by its next use. A cache shrunk to 6 drops
    /// its earliest plans.
    #[test]
    fn a_four_face_frame_builds_no_shape_plan() {
        let (library, specs) = four_faces();
        let mut engine = TextEngine::new(&library);
        let report = engine.prewarm(&specs);
        assert_eq!(report.shape_plans(), 8, "four faces, letters and figures");
        let built: Vec<u64> = (0..4)
            .map(|frame| scene_frame(&mut engine, &specs, frame))
            .collect();
        assert_eq!(built, [0; 4], "an engine keeps all eight plans");
        assert_eq!(shapes(&engine), 4 + 16, "every line missed the cache");
        // Shrunk to 6, the cache drops its two earliest plans (the first
        // style's), so the next frame rebuilds those and then the rotation
        // rebuilds the rest: 8. Dropping the two latest would rebuild 2.
        engine.fonts.set_shape_plan_limit(6);
        assert_eq!(
            scene_frame(&mut engine, &specs, 4),
            8,
            "shrunk from the front"
        );

        let mut six = TextEngine::new(&library);
        six.fonts.set_shape_plan_limit(6);
        let _ = six.prewarm(&specs);
        let built: Vec<u64> = (0..4)
            .map(|frame| scene_frame(&mut six, &specs, frame))
            .collect();
        assert_eq!(built, [8; 4], "six plans: each frame rebuilds all eight");
    }

    /// An engine keeps exactly its limit of plans; a font system nobody
    /// sized keeps cosmic-text's 6; and a limit of 0 keeps the latest plan.
    #[test]
    fn the_plan_limit_is_kept_exactly() {
        const LIMIT: usize = crate::SHAPE_PLAN_CACHE_LIMIT;
        let (library, specs) = four_faces();
        // Full, with the scene's 8 plans first: a frame builds none. Two
        // plans more drop the two earliest (the first style's), and the
        // rotation then rebuilds all 8.
        let mut engine = TextEngine::new(&library);
        let _ = engine.prewarm(&specs);
        fill_plans(&mut engine, 0, LIMIT - 8);
        assert_eq!(scene_frame(&mut engine, &specs, 0), 0, "64 plans kept");
        fill_plans(&mut engine, LIMIT, 2);
        assert_eq!(
            scene_frame(&mut engine, &specs, 1),
            8,
            "two more drop the earliest"
        );

        // Unsized (`None`): the 6 plans of three styles fit, the 8 of four
        // do not.
        let mut unsized_engine = TextEngine::new(&library);
        unsized_engine.fonts =
            CosmicFontSystem::new_with_locale_and_db("en-US".into(), library.db.clone());
        let _ = unsized_engine.prewarm(&specs[..3]);
        assert_eq!(
            scene_frame(&mut unsized_engine, &specs[..3], 0),
            0,
            "six plans fit"
        );
        let _ = unsized_engine.prewarm(&specs);
        assert_eq!(
            scene_frame(&mut unsized_engine, &specs, 1),
            8,
            "eight do not"
        );

        // A limit of 0 is 1: the latest plan stays, the earlier goes. A line
        // of figures takes one plan, as cosmic-text's ellipsis (shaped
        // with every line) has no script either.
        let mut one = TextEngine::new(&library);
        assert_eq!(shape_raw(&mut one, "Tuffy", None, "187.42"), 1);
        assert_eq!(shape_raw(&mut one, "IBM Plex Sans", None, "187.42"), 1);
        one.fonts.set_shape_plan_limit(0);
        assert_eq!(
            shape_raw(&mut one, "IBM Plex Sans", None, "187.42"),
            0,
            "the latest plan kept"
        );
        assert_eq!(
            shape_raw(&mut one, "Tuffy", None, "187.42"),
            1,
            "the earlier dropped"
        );
    }

    /// Scenes in host fonts: the default family (a variable `.SF NS` on the
    /// owner's Mac, whose weights shared their plans when measured) and
    /// Menlo, each at normal and bold, which fit cosmic-text's 6 plans;
    /// then the same with the default family's tabular figures (numeric
    /// shaping) added, which need 8.
    #[cfg(target_os = "macos")]
    fn host_scenes() -> [(&'static str, FontLibrary, Vec<FontSpec>); 2] {
        use crate::style::FontWeight;
        let menlo = Some(FontFamily::intern("Menlo"));
        let four = vec![
            FontSpec::new(None, FontWeight::Normal),
            FontSpec::new(None, FontWeight::Bold),
            FontSpec::new(menlo, FontWeight::Normal),
            FontSpec::new(menlo, FontWeight::Bold),
        ];
        let mut five = four.clone();
        five.push(FontSpec {
            shaping: TextShaping::Numeric,
            ..FontSpec::new(None, FontWeight::Normal)
        });
        [
            ("host, 4 styles", FontLibrary::builder().build(), four),
            ("host, 5 styles", FontLibrary::builder().build(), five),
        ]
    }

    /// The scenes' text cost per frame, in alternating rounds: the fewest
    /// instructions the frame loop's thread retired (macOS) and the fastest
    /// wall time of any round. Each scene runs with cosmic-text's 6 plans
    /// and with an engine's limit; the bundled one also with the cache full,
    /// its own plans behind 56 others, so each lookup scans them first.
    /// Timing, so ignored: run it in release with `--ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release with --ignored --nocapture"]
    fn scene_frame_costs() {
        const LIMIT: usize = crate::SHAPE_PLAN_CACHE_LIMIT;
        let (library, specs) = four_faces();
        scene_frame_costs_of(
            "bundled, 4 styles",
            &library,
            &specs,
            &[(6, 0), (LIMIT, 0), (LIMIT, LIMIT - 8)],
        );
        #[cfg(target_os = "macos")]
        for (name, library, specs) in host_scenes() {
            scene_frame_costs_of(name, &library, &specs, &[(6, 0), (LIMIT, 0)]);
        }
    }

    /// The instructions the calling thread retires running `work` (macOS;
    /// 0 elsewhere). The readings' process-wide calls fall outside it.
    fn thread_instructions_over(work: impl FnOnce()) -> u64 {
        #[cfg(target_os = "macos")]
        {
            use kui_counters::cpu::CpuReading;
            let start = CpuReading::start();
            work();
            CpuReading::end().since(start).thread_instructions
        }
        #[cfg(not(target_os = "macos"))]
        {
            work();
            0
        }
    }

    /// Shape `text` in `family` with `features` on `engine`'s font system
    /// directly, past the engine's cache. Returns the plans it built.
    fn shape_raw(
        engine: &mut TextEngine,
        family: &str,
        features: Option<cosmic_text::FontFeatures>,
        text: &str,
    ) -> u64 {
        use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping};
        let before = engine.shape_plans_built();
        let mut attrs = Attrs::new().family(Family::Name(family));
        if let Some(features) = features {
            attrs = attrs.font_features(features);
        }
        let mut buffer = Buffer::new_empty(Metrics::new(26.0, 32.0));
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut engine.fonts, false);
        engine.shape_plans_built() - before
    }

    /// Build `count` (even) shape plans no scene uses in `engine`: a line of
    /// letters and figures in Tuffy and Plex by turns, each with its own
    /// feature tag (numbered from `first`), so each line takes two plans of
    /// its own. They share faces with the scenes' styles, so a lookup past
    /// them compares keys.
    fn fill_plans(engine: &mut TextEngine, first: usize, count: usize) {
        use cosmic_text::{Feature, FeatureTag, FontFeatures};
        for index in first..first + count / 2 {
            let tag = format!("s{index:03}");
            let tag: [u8; 4] = tag.as_bytes().try_into().expect("a four-letter tag");
            let features = FontFeatures {
                features: vec![Feature {
                    tag: FeatureTag::new(&tag),
                    value: 1,
                }],
            };
            let family = if index % 2 == 0 {
                "Tuffy"
            } else {
                "IBM Plex Sans"
            };
            assert_eq!(
                shape_raw(engine, family, Some(features), "TEMP 187.42"),
                2,
                "two plans a line"
            );
        }
    }

    /// `scene_frame_costs` for one scene: each arm is a plan limit and how
    /// many plans no scene uses are built before the prewarm.
    fn scene_frame_costs_of(
        name: &str,
        library: &FontLibrary,
        specs: &[FontSpec],
        arms: &[(usize, usize)],
    ) {
        use std::time::{Duration, Instant};
        const FRAMES: usize = 2_000;
        const ROUNDS: usize = 7;
        let mut fastest = vec![Duration::MAX; arms.len()];
        let mut fewest = vec![u64::MAX; arms.len()];
        let mut built = vec![0; arms.len()];
        let mut planned = vec![0; arms.len()];
        for _ in 0..ROUNDS {
            for (index, &(limit, fill)) in arms.iter().enumerate() {
                let mut engine = TextEngine::new(library);
                engine.fonts.set_shape_plan_limit(limit);
                fill_plans(&mut engine, 0, fill);
                let _ = engine.prewarm(specs);
                planned[index] = engine.shape_plans_built() - fill as u64;
                let before = engine.shape_plans_built();
                let started = Instant::now();
                let instructions = thread_instructions_over(|| {
                    for frame in 0..FRAMES {
                        let _ = scene_frame(&mut engine, specs, frame);
                    }
                });
                let elapsed = started.elapsed();
                fewest[index] = fewest[index].min(instructions / FRAMES as u64);
                fastest[index] = fastest[index].min(elapsed / FRAMES as u32);
                built[index] = engine.shape_plans_built() - before;
            }
        }
        for (index, &(limit, fill)) in arms.iter().enumerate() {
            println!(
                "{name} ({} plans), limit {limit:>2}, {fill:>2} other plans ahead: {:.1} plans \
                 built, {} instructions, {:?} per frame",
                planned[index],
                built[index] as f64 / FRAMES as f64,
                fewest[index],
                fastest[index],
            );
        }
    }

    /// F-355 P1 + P2 + P3 parity and shape-count test:
    /// - Across 4 font sizes × multiple cut widths × hinted (`1.0x`) and
    ///   unhinted (`1.5x`, `2.0x`), cached ellipsis metrics and reused
    ///   scratch buffers match `fresh()` width, baselines, glyphs, and
    ///   hinting flags bit-for-bit on both `shape(id)` and `shape_style()`.
    /// - Fitting labels never populate the ellipsis cache and shape once.
    /// - Warm single-line LTR cut misses shape 3 times instead of 4 (skipping
    ///   `"..."` re-shaping) on both `shape(id)` and `shape_style()`.
    /// - Scale changes on a `StyleId` invalidate its cached ellipsis metrics
    ///   and precomputed key prefix cleanly.
    /// - Multi-line (`max_lines(2)`) and RTL (`searched_cut`) ellipsis cuts
    ///   reuse scratch buffers and skip redundant `"..."` shapes with exact
    ///   layout parity.
    #[test]
    fn ellipsis_cache_matches_fresh_across_sizes_widths_and_hinting() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();

        // Single-line LTR across 4 font sizes × multiple cut widths × hinted & unhinted.
        let mut checked_cuts = 0_u32;
        for size in [9.0_f32, 14.0, 20.0, 31.0] {
            let label = TextStyle::default().font_size(size).single_line();
            let id = engine.style(&label);
            // Fitting label first: must NOT eagerly populate `resolved.ellipsis`.
            let fit_before = TextCounters::this_thread();
            let fit = Arc::clone(
                engine
                    .shape("short", id, Some(400), 1.0)
                    .expect("registered"),
            );
            assert!(!fit.fit.truncated);
            assert_eq!(
                TextCounters::this_thread().since(fit_before).texts_shaped,
                1,
                "{size} px: fitting label shapes once"
            );
            assert!(
                engine.styles[id.index()].ellipsis.is_none(),
                "{size} px: fitting label must not populate ellipsis cache"
            );

            for scale in [1.0_f32, 1.5, 2.0] {
                let expected_unhinted = !crate::raster::hinting(scale, size * scale).is_empty();
                let sample = "TEMP 187.42 +1.3% extended value";
                let natural = fresh_in(&mut fonts, sample, &label, scale, None).size.width;
                let cut_widths = [
                    1_u32,
                    (natural * 0.25).floor().max(2.0) as u32,
                    (natural * 0.5).floor().max(3.0) as u32,
                    (natural * 0.75).floor().max(4.0) as u32,
                ];
                for (idx, &width) in cut_widths.iter().enumerate() {
                    let text_id = format!("TEMP {size:.0}.{idx}0 +1.3% extended value");
                    let before = TextCounters::this_thread();
                    let served_id = Arc::clone(
                        engine
                            .shape(&text_id, id, Some(width), scale)
                            .expect("registered"),
                    );
                    let work = TextCounters::this_thread().since(before);
                    let reference =
                        fresh_in(&mut fonts, &text_id, &label, scale, Some(width as f32));
                    let case = format!("shape(id) {size} px x{scale} w={width}");
                    assert_same_layout(&served_id, &reference, &case);
                    assert_eq!(served_id.fit.truncated, reference.fit.truncated, "{case}");
                    for run in served_id.displayed_runs() {
                        for (key, _) in run.located() {
                            assert_eq!(
                                key.flags().contains(CacheKeyFlags::DISABLE_HINTING),
                                expected_unhinted,
                                "{case}: hinting flag"
                            );
                        }
                    }
                    // Warm cut (idx >= 2 guarantees ellipsis was cached on idx 0/1
                    // and width fits the ellipsis itself) skips `"..."` shaping: 3 shapes!
                    if idx >= 2 && work.cut_searches == 0 {
                        assert_eq!(
                            work.texts_shaped, 3,
                            "{case}: warm shape(id) cut skips ellipsis shape"
                        );
                    }
                    // Sharing check: `shape_style` hits the exact Arc `shape(id)` cached!
                    let hit_shapes = engine.shape_invocations();
                    let via_style = engine.shape_style(&text_id, &label, Some(width), scale);
                    assert!(
                        Arc::ptr_eq(via_style, &served_id),
                        "{case}: shape(id) and shape_style share cache entry"
                    );
                    assert_eq!(engine.shape_invocations(), hit_shapes);

                    // Distinct text via `shape_style` directly (exercises `style_ellipsis` cache).
                    let text_style = format!("LOAD {size:.0}.{idx}5 +2.4% extended value");
                    let before_s = TextCounters::this_thread();
                    let served_s =
                        Arc::clone(engine.shape_style(&text_style, &label, Some(width), scale));
                    let work_s = TextCounters::this_thread().since(before_s);
                    let ref_s =
                        fresh_in(&mut fonts, &text_style, &label, scale, Some(width as f32));
                    let case_s = format!("shape_style {size} px x{scale} w={width}");
                    assert_same_layout(&served_s, &ref_s, &case_s);
                    if idx >= 2 && work_s.cut_searches == 0 {
                        assert_eq!(
                            work_s.texts_shaped, 3,
                            "{case_s}: warm shape_style cut skips ellipsis shape"
                        );
                    }
                    checked_cuts += u32::from(served_id.fit.truncated);
                }
            }
        }
        assert!(checked_cuts >= 40, "anchor: checked {checked_cuts} cuts");
    }

    /// F-355 P1 + P2 for F-305 hinting boundary (`20 px @ 1x` vs `10 px @ 2x`),
    /// multi-line (`max_lines(2)`), and RTL (`searched_cut`) ellipsis cuts:
    /// warm cuts match `fresh()` bit-for-bit and skip the redundant `"..."`
    /// probe shape.
    #[test]
    fn ellipsis_cache_covers_hinting_boundary_multiline_and_rtl_cuts() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();

        // F-305 boundary: 20 px @ 1x (hinted) vs 10 px @ 2x (unhinted) on `shape_style`.
        let hinted_style = TextStyle::default().font_size(20.0).single_line();
        let unhinted_style = TextStyle::default().font_size(10.0).single_line();
        let hinted_cut = Arc::clone(engine.shape_style(
            "Boundary Hinted Label 187.42",
            &hinted_style,
            Some(90),
            1.0,
        ));
        let unhinted_cut = Arc::clone(engine.shape_style(
            "Boundary Hinted Label 187.42",
            &unhinted_style,
            Some(90),
            2.0,
        ));
        assert!(!Arc::ptr_eq(&hinted_cut, &unhinted_cut));
        assert_same_layout(
            &hinted_cut,
            &fresh_in(
                &mut fonts,
                "Boundary Hinted Label 187.42",
                &hinted_style,
                1.0,
                Some(90.0),
            ),
            "20 px @ 1x hinted",
        );
        assert_same_layout(
            &unhinted_cut,
            &fresh_in(
                &mut fonts,
                "Boundary Hinted Label 187.42",
                &unhinted_style,
                2.0,
                Some(90.0),
            ),
            "10 px @ 2x unhinted",
        );

        // Multi-line (`max_lines(2)`) ellipsis: warm cuts match `fresh()` and skip `"..."` shape.
        let multi = TextStyle::default()
            .font_size(13.0)
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let multi_id = engine.style(&multi);
        let multi_texts = [
            "City Environmental Study in Parks and Wetlands summary report",
            "Central Library Seasonal Garden Committee quarterly summary report",
        ];
        let mut multi_shapes = Vec::new();
        for text in multi_texts {
            let before = TextCounters::this_thread();
            let served = Arc::clone(engine.shape(text, multi_id, Some(90), 1.0).expect("id"));
            multi_shapes.push(TextCounters::this_thread().since(before).texts_shaped);
            let reference = fresh_in(&mut fonts, text, &multi, 1.0, Some(90.0));
            assert!(served.fit.truncated);
            assert_same_layout(&served, &reference, "multi-line ellipsis");
        }
        assert!(
            engine.styles[multi_id.index()].ellipsis.is_some(),
            "multi-line cut populated ellipsis cache"
        );
        // Verify second multi-line cut shaped 1 fewer time than uncached fresh!
        let uncached_before = TextCounters::this_thread();
        let _ = fresh_in(&mut fonts, multi_texts[1], &multi, 1.0, Some(90.0));
        let uncached_shapes = TextCounters::this_thread()
            .since(uncached_before)
            .texts_shaped;
        assert_eq!(
            multi_shapes[1],
            uncached_shapes - 1,
            "warm multi-line cut skips the ellipsis probe shape"
        );

        // RTL (`searched_cut`): exact parity and skips `"..."` shape once cached.
        let rtl_style = TextStyle::default().font_size(14.0).single_line();
        let rtl_id = engine.style(&rtl_style);
        let hebrew1 = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e8}\u{5d1}";
        let hebrew2 = "\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5e2}\u{5d5}\u{5dc}\u{5dd} \u{5d8}\u{5d5}\u{5d1} \u{5de}\u{5d0}\u{5d5}\u{5d3}";
        let _ = engine.shape(hebrew1, rtl_id, Some(50), 1.0);
        let warm_before = TextCounters::this_thread();
        let rtl_served = Arc::clone(engine.shape(hebrew2, rtl_id, Some(50), 1.0).expect("id"));
        let warm_rtl = TextCounters::this_thread().since(warm_before);
        let cold_before = TextCounters::this_thread();
        let rtl_fresh = fresh_in(&mut fonts, hebrew2, &rtl_style, 1.0, Some(50.0));
        let cold_rtl = TextCounters::this_thread().since(cold_before);
        assert!(rtl_served.fit.truncated);
        assert_same_layout(&rtl_served, &rtl_fresh, "RTL searched_cut");
        assert_eq!(warm_rtl.cut_searches, 1);
        assert_eq!(
            warm_rtl.texts_shaped,
            cold_rtl.texts_shaped - 1,
            "warm RTL searched_cut skips ellipsis shape"
        );
    }

    /// F-355 P1 + P3: scaling down (`2.0x -> 1.0x`) on a `StyleId` invalidates
    /// cached ellipsis metrics so widths between the `1.0x` and `2.0x` ellipsis
    /// widths are not wrongly rejected as empty.
    #[test]
    fn ellipsis_cache_invalidates_on_scale_down() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let scale_style = TextStyle::default().font_size(14.0).single_line();
        let scale_id = engine.style(&scale_style);
        let _ = engine.shape("TEMP 187.42 +1.3% long", scale_id, Some(60), 2.0);
        let w2 = engine.styles[scale_id.index()]
            .ellipsis
            .expect("2x ellipsis cached")
            .width;
        let w1 = fresh_in(&mut fonts, "...", &scale_style, 1.0, None)
            .size
            .width;
        assert!(w1 + 2.0 < w2, "anchor: 2x ellipsis ({w2}) > 1x ({w1})");
        let mid_w = ((w1 + w2) * 0.5).ceil() as u32;
        let down = Arc::clone(
            engine
                .shape("TEMP 187.42 +1.3% long", scale_id, Some(mid_w), 1.0)
                .expect("id"),
        );
        let down_ref = fresh_in(
            &mut fonts,
            "TEMP 187.42 +1.3% long",
            &scale_style,
            1.0,
            Some(mid_w as f32),
        );
        assert!(
            down.size.width > 0.0,
            "1x ellipsis fits mid_w={mid_w} (w1={w1}, w2={w2})"
        );
        assert_same_layout(&down, &down_ref, "scale down 2x->1x invalidates ellipsis");
    }

    /// F-355 P2: ellipsis scratch vectors and candidate string are reused across
    /// label-sized cuts and dropped when a single oversized cut exceeds
    /// `SCRATCH_MAX_TEXT`.
    #[test]
    fn ellipsis_scratch_is_reused_and_drops_oversized_buffers() {
        let mut engine = TextEngine::new(&tuffy());
        let label = engine.style(&TextStyle::default().single_line());
        let multi = engine.style(
            &TextStyle::default()
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
        );

        // Cold engine starts with empty scratch.
        assert_eq!(engine.ellipsis_scratch.capacities(), (0, 0, 0));

        // Label-sized single-line cut populates `boundaries` and `cut`.
        let _ = engine.shape("TEMP 187.42 +1.3% long label", label, Some(60), 1.0);
        let (b1, e1, c1) = engine.ellipsis_scratch.capacities();
        assert!(
            b1 > 0 && c1 > 0 && e1 == 0,
            "caps after LTR cut: {:?}",
            (b1, e1, c1)
        );

        // Second same-sized cut reuses the exact same capacities.
        let _ = engine.shape("LOAD 411.20 -0.4% long label", label, Some(60), 1.0);
        assert_eq!(
            engine.ellipsis_scratch.capacities(),
            (b1, e1, c1),
            "warm single-line cut reuses scratch without growing or dropping"
        );

        // Oversized single-line cut drops oversized `boundaries`.
        let huge = "A".repeat(SCRATCH_MAX_TEXT + 64);
        let _ = engine.shape(&huge, label, Some(60), 1.0);
        let (b_huge, _, _) = engine.ellipsis_scratch.capacities();
        assert_eq!(b_huge, 0, "oversized boundaries buffer must be dropped");

        // Label-sized multi-line cut populates `ends` and `cut`, reused on next cut.
        let _ = engine.shape(
            "City Environmental Study in Parks and Wetlands summary report",
            multi,
            Some(90),
            1.0,
        );
        let (_, e_m1, c_m1) = engine.ellipsis_scratch.capacities();
        assert!(e_m1 > 0 && c_m1 > 0, "multi-line cut populates ends & cut");
        let _ = engine.shape(
            "Central Library Garden Committee quarterly meeting brief note",
            multi,
            Some(90),
            1.0,
        );
        let (_, e_m2, c_m2) = engine.ellipsis_scratch.capacities();
        assert_eq!(
            (e_m2, c_m2),
            (e_m1, c_m1),
            "warm multi-line cut reuses scratch"
        );

        // Oversized multi-line cut drops oversized `ends` and `cut`.
        let huge_multi = "word ".repeat(SCRATCH_MAX_TEXT / 2);
        let _ = engine.shape(&huge_multi, multi, Some(90), 1.0);
        let (_, e_drop, c_drop) = engine.ellipsis_scratch.capacities();
        assert_eq!(
            (e_drop, c_drop),
            (0, 0),
            "oversized multi-line ends and cut buffers must be dropped"
        );

        // Normal label cut afterwards re-populates and keeps small scratch again.
        let _ = engine.shape("RATE 912.30 +4.1% long label", label, Some(60), 1.0);
        let (b_after, _, c_after) = engine.ellipsis_scratch.capacities();
        assert!(b_after > 0 && c_after > 0);
    }

    /// Pin `size_of::<ResolvedStyle>()` (before vs after F-355) so any future
    /// layout growth is noticed.
    #[test]
    fn resolved_style_size_is_pinned() {
        #[expect(dead_code, reason = "layout mirror of pre-F-355 ResolvedStyle")]
        struct PreF355ResolvedStyle {
            style: TextStyle,
            status: FamilyStatus,
            numeric: Option<NumericKey>,
            line_box: Option<(u32, LineBox)>,
        }
        assert_eq!(std::mem::size_of::<PreF355ResolvedStyle>(), 68);
        assert_eq!(std::mem::size_of::<StyleKeyPrefix>(), 40);
        assert_eq!(std::mem::size_of::<EllipsisMetrics>(), 12);
        assert_eq!(std::mem::size_of::<ResolvedStyle>(), 128);
    }

    /// F-355 R1: `ResolvedStyle::key_for` rescales its cached `key_prefix`
    /// and clears cached `ellipsis` metrics across `A -> B -> C -> A` scale
    /// round trips, staying bit-identical to fresh `TextKey::scaled_px`.
    #[test]
    fn resolved_style_key_for_rescales_across_scale_round_trips() {
        let base = TextStyle::default();
        let styles = [
            base.font_size(14.0),
            base.font_size(10.0).letter_spacing(0.5).single_line(),
            base.font_size(20.0).single_line(),
            base.font_size(13.0)
                .max_lines(2)
                .overflow(TextOverflow::Ellipsis),
            base.font_size(16.0)
                .bold()
                .italic()
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        ];
        let scales = [1.0_f32, 2.0, 1.25, 0.5, 2.0, 1.0];
        let widths = [None, Some(40), Some(200), Some(crate::MAX_EXACT_PX + 1)];
        let texts = ["", "TEMP 187.42", "longer headline with ellipsis"];
        let dummy_ellipsis = EllipsisMetrics {
            width: 12.0,
            reach: 11.5,
            clusters: 3,
        };
        for style in &styles {
            let mut resolved = ResolvedStyle::new(*style, FamilyStatus::Installed, None);
            let mut prev_scale_bits = 1.0_f32.to_bits();
            for &scale in &scales {
                resolved.ellipsis = Some(dummy_ellipsis);
                for &width in &widths {
                    for &text in &texts {
                        let got = resolved.key_for(text, width, scale);
                        let want = TextKey::scaled_px(text, style, width, scale);
                        assert_eq!(got, want, "{text:?} {style:?} x{scale} w={width:?}");
                        assert_eq!(
                            got.lane_hash(),
                            want.lane_hash(),
                            "lane_hash parity: {text:?} {style:?} x{scale} w={width:?}"
                        );
                    }
                }
                if scale.to_bits() != prev_scale_bits {
                    assert!(
                        resolved.ellipsis.is_none(),
                        "scale change must clear cached ellipsis metrics"
                    );
                    prev_scale_bits = scale.to_bits();
                } else {
                    assert_eq!(
                        resolved.ellipsis,
                        Some(dummy_ellipsis),
                        "same scale must preserve cached ellipsis metrics"
                    );
                }
            }
        }
    }

    /// F-381: `shape_with_handle` matches `shape(id)` and `fresh()` across
    /// unbounded, fitting resizes (reusing the same handle), wrapping,
    /// ellipsis cuts, scale switches (`1x <-> 2x`), F-305 hinting boundaries,
    /// RTL text, multi-line ellipsis, paint-only style aliases, unknown
    /// `StyleId`s, and handles from another engine.
    #[test]
    fn shape_with_handle_matches_shape_across_scales_widths_and_hinting() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();

        let plain = TextStyle::default().font_size(14.0);
        let plain_red = plain.color(Color::RED);
        let label = TextStyle::default().font_size(14.0).single_line();

        let plain_id = engine.style(&plain);
        let red_id = engine.style(&plain_red);
        let label_id = engine.style(&label);

        let text = "TEMP 187.42 +1.3% extended";

        // 1. Initial `None` handle -> shapes once, returns `(handle, &Arc<ShapedText>)`;
        //    steady & fitting resizes reuse the exact handle and Arc.
        let (h_fit, shaped) = engine
            .shape_with_handle(text, label_id, Some(400), 1.0, None)
            .expect("known id");
        let kept_arc = Arc::clone(shaped);
        let ref_fit = fresh_in(&mut fonts, text, &label, 1.0, Some(400.0));
        assert_same_layout(&kept_arc, &ref_fit, "initial fit");
        let made = shapes(&engine);
        for w in [400, 350, 260, ref_fit.size.width as u32] {
            let (h_next, s_next) = engine
                .shape_with_handle(text, label_id, Some(w), 1.0, Some(h_fit))
                .expect("known id");
            assert_eq!(h_next, h_fit, "fitting width {w} reuses unbounded handle");
            assert!(
                Arc::ptr_eq(s_next, &kept_arc),
                "handle hit returns the same Arc<ShapedText>"
            );
            assert_same_layout(s_next, &ref_fit, &format!("fit resize {w}"));
        }
        assert_eq!(shapes(&engine), made, "no reshapes across fitting resizes");

        // 2. Shrink below fit -> falls back, cuts, and returns a distinct handle.
        let (h_cut, cut_shaped) = engine
            .shape_with_handle(text, label_id, Some(60), 1.0, Some(h_fit))
            .expect("known id");
        assert_ne!(h_cut, h_fit, "cut at 60 px gets its own bounded handle");
        let ref_cut = fresh_in(&mut fonts, text, &label, 1.0, Some(60.0));
        assert_same_layout(cut_shaped, &ref_cut, "cut at 60 px");
        assert!(cut_shaped.fit.truncated);
        // Repeat at 60 px hits the cut handle with zero extra shapes.
        let made = shapes(&engine);
        let (h_cut2, cut_shaped2) = engine
            .shape_with_handle(text, label_id, Some(60), 1.0, Some(h_cut))
            .expect("known id");
        assert_eq!(h_cut2, h_cut);
        assert_same_layout(cut_shaped2, &ref_cut, "repeat cut hit");
        assert_eq!(shapes(&engine), made);
        // Widen back from cut handle (60 px -> 400 px): falls back to `h_fit`!
        let (h_back, back_shaped) = engine
            .shape_with_handle(text, label_id, Some(400), 1.0, Some(h_cut))
            .expect("known id");
        assert_eq!(h_back, h_fit, "widening recovers the live unbounded handle");
        assert_same_layout(back_shaped, &ref_fit, "widen back to 400 px");
        assert_eq!(
            shapes(&engine),
            made,
            "reused existing unbounded cache slot"
        );

        // 3. Scale switch `1x <-> 2x`.
        let (h_2x, shaped_2x) = engine
            .shape_with_handle(text, label_id, Some(400), 2.0, Some(h_fit))
            .expect("known id");
        assert_ne!(h_2x, h_fit, "2x scale cannot reuse 1x handle");
        assert_same_layout(
            shaped_2x,
            &fresh_in(&mut fonts, text, &label, 2.0, Some(400.0)),
            "2x scale",
        );

        // 4. Paint-only style alias shares handle; unknown `StyleId` & foreign handle fall back.
        let (h_plain, _) = engine
            .shape_with_handle("PaintAlias", plain_id, None, 1.0, None)
            .expect("known");
        let made = shapes(&engine);
        let (h_red, _) = engine
            .shape_with_handle("PaintAlias", red_id, None, 1.0, Some(h_plain))
            .expect("known");
        assert_eq!(h_red, h_plain, "paint-only color change reuses handle");
        assert_eq!(shapes(&engine), made);

        // Foreign handle from another engine (even with identical slot 0 / gen 1 / text)
        // is rejected by engine_tag in both `resolve_handle` and `shape_with_handle`.
        let mut other = TextEngine::new(&library);
        let other_label = other.style(&label);
        let (foreign_h, _) = other
            .shape_with_handle("FOREIGN TEXT", other_label, None, 1.0, None)
            .expect("known");
        assert!(
            engine.resolve_handle(foreign_h).is_none(),
            "cross-engine handle rejected by engine_tag in resolve_handle"
        );
        let (safe_h, safe_s) = engine
            .shape_with_handle(text, label_id, Some(400), 1.0, Some(foreign_h))
            .expect("known");
        assert_same_layout(safe_s, &ref_fit, "foreign handle falls back safely");
        assert_eq!(safe_h, h_fit);
        assert_ne!(safe_h, foreign_h);

        // Identical text at identical slot 0 / gen 1 in a fresh engine still gets a distinct tag!
        let mut twin = TextEngine::new(&library);
        let twin_label = twin.style(&label);
        let (twin_h, _) = twin
            .shape_with_handle(text, twin_label, Some(400), 1.0, None)
            .expect("known");
        assert_ne!(twin_h, h_fit, "distinct engines issue distinct engine_tag");
        assert!(
            engine.resolve_handle(twin_h).is_none(),
            "twin engine handle rejected by engine_tag"
        );
        let (local_h, _) = engine
            .shape_with_handle(text, label_id, Some(400), 1.0, Some(twin_h))
            .expect("known");
        assert_eq!(
            local_h, h_fit,
            "foreign twin handle refreshes to local handle"
        );

        assert!(
            engine
                .shape_with_handle(text, StyleId::at(99), None, 1.0, Some(h_fit))
                .is_none()
        );
        assert_eq!(engine.unknown_styles(), 1);
    }

    /// F-381: `shape_with_handle` preserves F-305 hinting boundaries
    /// (`20 px @ 1x` vs `10 px @ 2x`), never shares RTL or truncated
    /// multi-line entries across widths.
    #[test]
    fn shape_with_handle_enforces_hinting_rtl_and_multiline_bounds() {
        let library = bundled()
            .font_data(TUFFY)
            .font_data(PLEX)
            .default_family("Tuffy")
            .build();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();

        let plain = TextStyle::default().font_size(14.0);
        let multi = TextStyle::default()
            .font_size(13.0)
            .max_lines(2)
            .overflow(TextOverflow::Ellipsis);
        let hinted20 = TextStyle::default().font_size(20.0).single_line();
        let unhinted10 = TextStyle::default().font_size(10.0).single_line();
        let plain_id = engine.style(&plain);
        let multi_id = engine.style(&multi);
        let hinted_id = engine.style(&hinted20);
        let unhinted_id = engine.style(&unhinted10);

        let (h_hint, s_hint) = engine
            .shape_with_handle("Hinting 187.42", hinted_id, Some(120), 1.0, None)
            .expect("known");
        assert!(
            s_hint
                .displayed_runs()
                .iter()
                .flat_map(|r| r.located())
                .all(|(k, _)| !k.flags().contains(CacheKeyFlags::DISABLE_HINTING))
        );
        let (h_unhint, s_unhint) = engine
            .shape_with_handle("Hinting 187.42", unhinted_id, Some(120), 2.0, Some(h_hint))
            .expect("known");
        assert_ne!(
            h_hint, h_unhint,
            "F-305 hinted vs unhinted separate handles"
        );
        assert!(
            s_unhint
                .displayed_runs()
                .iter()
                .flat_map(|r| r.located())
                .all(|(k, _)| k.flags().contains(CacheKeyFlags::DISABLE_HINTING))
        );

        let hebrew = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";
        let (h_rtl_unb, _) = engine
            .shape_with_handle(hebrew, plain_id, None, 1.0, None)
            .expect("known");
        let (h_rtl_300, rtl_300) = engine
            .shape_with_handle(hebrew, plain_id, Some(300), 1.0, Some(h_rtl_unb))
            .expect("known");
        assert_ne!(h_rtl_300, h_rtl_unb, "RTL is never shared across widths");
        assert_same_layout(
            rtl_300,
            &fresh_in(&mut fonts, hebrew, &plain, 1.0, Some(300.0)),
            "RTL at 300 px",
        );

        let three = "one\ntwo\nthree";
        let (h_m_unb, _) = engine
            .shape_with_handle(three, multi_id, None, 1.0, None)
            .expect("known");
        let (h_m_400, m_400) = engine
            .shape_with_handle(three, multi_id, Some(400), 1.0, Some(h_m_unb))
            .expect("known");
        assert_ne!(
            h_m_400, h_m_unb,
            "truncated multi-line never shared across widths"
        );
        assert_same_layout(
            m_400,
            &fresh_in(&mut fonts, three, &multi, 1.0, Some(400.0)),
            "multi-line at 400 px",
        );
    }

    /// F-381: text mutation while holding an old handle never returns stale
    /// glyphs; cache eviction invalidates old handles cleanly; and both
    /// `shape_with_handle` and `resolve_handle` mark slots hit in the 5-tier
    /// clock so active handle-read entries are never evicted as cold.
    #[test]
    fn shape_with_handle_rejects_text_mutation_eviction_and_touches_clock() {
        let library = tuffy();
        let mut engine = TextEngine::new(&library);
        let mut fonts = library.font_system();
        let style = TextStyle::default().font_size(14.0);
        let id = engine.style(&style);

        // 1. Text mutation while holding an old handle (same length AND different length).
        let (h_a, _) = engine
            .shape_with_handle("TEMP 187.42", id, None, 1.0, None)
            .expect("known");
        let (h_same_len, s_same_len) = engine
            .shape_with_handle("TEMP 187.43", id, None, 1.0, Some(h_a))
            .expect("known");
        assert_ne!(
            h_same_len, h_a,
            "same-length text mutation must miss handle"
        );
        assert_same_layout(
            s_same_len,
            &fresh_in(&mut fonts, "TEMP 187.43", &style, 1.0, None),
            "same-length mutation",
        );
        let (h_diff_len, s_diff_len) = engine
            .shape_with_handle("LOAD 411.20 +1%", id, None, 1.0, Some(h_a))
            .expect("known");
        assert_ne!(
            h_diff_len, h_a,
            "different-length mutation must miss handle"
        );
        assert_same_layout(
            s_diff_len,
            &fresh_in(&mut fonts, "LOAD 411.20 +1%", &style, 1.0, None),
            "different-length mutation",
        );

        // 2. Small-cap eviction (`cap = 2`) + 5-tier clock touch via `shape_with_handle`.
        let mut small = TextEngine::new(&library);
        small.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let sid = small.style(&style);
        let (h1, _) = small
            .shape_with_handle("keep-me", sid, None, 1.0, None)
            .expect("known");
        let (h2, _) = small
            .shape_with_handle("evict-me", sid, None, 1.0, None)
            .expect("known");
        small.begin_frame();
        // Touch `h1` via `shape_with_handle` so it is stamped hit in the current frame.
        let (h1_hit, _) = small
            .shape_with_handle("keep-me", sid, None, 1.0, Some(h1))
            .expect("known");
        assert_eq!(h1_hit, h1);
        // Inserting a 3rd text must evict cold `h2`, keeping handle-touched `h1` alive!
        let (h3, _) = small
            .shape_with_handle("third", sid, None, 1.0, None)
            .expect("known");
        assert_eq!(small.evictions(), 1);
        assert!(
            small.resolve_handle(h1).is_some(),
            "handle-touched h1 survived"
        );
        assert!(small.resolve_handle(h2).is_none(), "evicted h2 is stale");
        assert!(small.resolve_handle(h3).is_some());

        // Passing stale `h2` into `shape_with_handle` falls back, re-shapes, and refreshes handle.
        let before_shapes = shapes(&small);
        let (h2_new, s2_new) = small
            .shape_with_handle("evict-me", sid, None, 1.0, Some(h2))
            .expect("known");
        assert_ne!(h2_new, h2, "refreshed handle has new generation/slot");
        assert_same_layout(
            s2_new,
            &fresh_in(&mut fonts, "evict-me", &style, 1.0, None),
            "refreshed after eviction",
        );
        assert_eq!(shapes(&small), before_shapes + 1, "stale handle re-shaped");

        // 3. `resolve_handle` also marks the slot hit in the frame clock.
        let mut small2 = TextEngine::new(&library);
        small2.cache = ShapeCache::new(NonZeroU16::new(2).expect("nonzero"));
        let sid2 = small2.style(&style);
        let (r1, _) = small2
            .shape_with_handle("alpha", sid2, None, 1.0, None)
            .expect("known");
        let (r2, _) = small2
            .shape_with_handle("beta", sid2, None, 1.0, None)
            .expect("known");
        small2.begin_frame();
        assert!(
            small2.resolve_handle(r1).is_some(),
            "touch r1 via resolve_handle"
        );
        let _ = small2.shape_with_handle("gamma", sid2, None, 1.0, None);
        assert!(
            small2.resolve_handle(r1).is_some(),
            "resolve_handle kept r1 alive"
        );
        assert!(small2.resolve_handle(r2).is_none(), "cold r2 was evicted");
    }
}
